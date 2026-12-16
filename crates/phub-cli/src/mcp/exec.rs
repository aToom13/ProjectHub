//! Non-interactive guest command execution with isolated startup and timeout cleanup.

use std::{
    collections::VecDeque,
    env,
    future::Future,
    io,
    path::Path,
    process::Stdio,
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};

use anyhow::{Context, Result};
use projecthub_core::{config::validate_name, lifecycle::Hub};
use rmcp::{ErrorData, model::CallToolResult};
use rustix::process::{Pid, Signal, getegid, geteuid, kill_process_group};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncRead, AsyncReadExt},
    process::{Child, Command},
};

use super::{OUTPUT_LIMIT, params::RunParams};

const DEFAULT_TIMEOUT: u64 = 180;
const MAX_TIMEOUT: u64 = 600;
const GUEST_KILL_TIMEOUT: Duration = Duration::from_secs(5);
static RUN_SEQ: AtomicU64 = AtomicU64::new(1);

// Put the command in its own guest session/process group and record its PGID
// so host timeout expiration can explicitly terminate the guest tree inside the container.
const GUEST_COMMAND: &str = r#"
run_id=$1
shift
pidfile="/tmp/.phub-mcp-$run_id.pgid"
rm -f -- "$pidfile"
cleanup() {
    rm -f -- "$pidfile"
}
trap cleanup EXIT
setsid -- /bin/sh -c '
    pf=$1
    shift
    umask 077
    printf "%s\n" "$$" > "$pf"
    exec "$@"
' phub-mcp-inner "$pidfile" "$@" &
pid=$!
wait "$pid"
"#;

const GUEST_KILL_COMMAND: &str = r#"
pf=$1
if [ -r "$pf" ] && read -r pgid < "$pf" 2>/dev/null; then
    case "$pgid" in
        ''|*[!0-9]*) ;;
        *)
            kill -s TERM -- "-$pgid" 2>/dev/null || :
            sleep 0.2
            kill -s KILL -- "-$pgid" 2>/dev/null || :
            ;;
    esac
fi
rm -f -- "$pf"
"#;

pub(super) async fn run_command_tool(args: RunParams) -> Result<CallToolResult, ErrorData> {
    let seconds = validate_run_params(&args)?;
    match run_command(&args.project, &args.argv, seconds, args.root).await {
        Ok(value) if value["exit_code"] == 0 => Ok(CallToolResult::structured(value)),
        Ok(value) => Ok(CallToolResult::structured_error(value)),
        Err(err) => Ok(CallToolResult::structured_error(
            json!({"error": format!("{err:#}")}),
        )),
    }
}

fn validate_run_params(args: &RunParams) -> Result<u64, ErrorData> {
    validate_name(&args.project)
        .map_err(|err| ErrorData::invalid_params(format!("{err:#}"), None))?;
    if args
        .argv
        .first()
        .is_none_or(|program| program.is_empty() || program.starts_with('-'))
        || args.argv.iter().any(|word| word.contains('\0'))
    {
        return Err(ErrorData::invalid_params(
            "argv must start with an executable and contain no NUL bytes",
            None,
        ));
    }
    let seconds = args.timeout_seconds.unwrap_or(DEFAULT_TIMEOUT);
    if !(1..=MAX_TIMEOUT).contains(&seconds) {
        return Err(ErrorData::invalid_params(
            format!("timeout_seconds must be between 1 and {MAX_TIMEOUT}"),
            None,
        ));
    }
    Ok(seconds)
}

async fn ensure_project_started(project: &str) -> Result<Option<String>> {
    let project = project.to_owned();
    tokio::task::spawn_blocking(move || -> Result<Option<String>> {
        let hub = Hub::open()?;
        let entry = hub.resolve(Some(&project), Path::new(""))?;
        hub.start(&entry, |_| {})?;
        Ok(hub.status(&entry)?.container_id)
    })
    .await
    .context("ProjectHub startup worker")?
}

async fn run_command(project: &str, argv: &[String], seconds: u64, root: bool) -> Result<Value> {
    // Separate container startup/setup from the guest command's execution deadline.
    let container_id = ensure_project_started(project).await?;
    let exe = env::current_exe().context("Find phub executable")?;
    let seq = RUN_SEQ.fetch_add(1, Ordering::Relaxed);
    let run_id = format!("{}-{seq}", std::process::id());

    let mut command = Command::new(exe);
    command.arg("run");
    if root {
        command.arg("--root");
    }
    let child = command
        .args([
            project,
            "--",
            "/bin/sh",
            "-c",
            GUEST_COMMAND,
            "phub-mcp",
            &run_id,
        ])
        .args(argv)
        .process_group(0)
        .kill_on_drop(true)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("Start ProjectHub command")?;

    let outcome = execute_with_deadline(child, Duration::from_secs(seconds), || async {
        if let Some(id) = container_id.as_deref() {
            terminate_guest_process_group(id, &run_id, root).await;
        }
    })
    .await?;

    let stdout_truncated = outcome.stdout.truncated;
    let stderr_truncated = outcome.stderr.truncated;
    Ok(json!({
        "project": project,
        "exit_code": outcome.exit_code,
        "timed_out": outcome.timed_out,
        "stdout": outcome.stdout.into_lossy_string(),
        "stderr": outcome.stderr.into_lossy_string(),
        "stdout_truncated": stdout_truncated,
        "stderr_truncated": stderr_truncated,
    }))
}

struct ExecutionOutcome {
    exit_code: Option<i32>,
    timed_out: bool,
    stdout: Capture,
    stderr: Capture,
}

async fn execute_with_deadline<F, Fut>(
    mut child: Child,
    deadline: Duration,
    on_timeout: F,
) -> Result<ExecutionOutcome>
where
    F: FnOnce() -> Fut,
    Fut: Future<Output = ()>,
{
    let mut group = CommandGroup(
        child
            .id()
            .and_then(|id| i32::try_from(id).ok())
            .and_then(Pid::from_raw),
    );
    let stdout_pipe = child.stdout.take().context("Open command stdout")?;
    let stderr_pipe = child.stderr.take().context("Open command stderr")?;
    let mut stdout = Capture::default();
    let mut stderr = Capture::default();

    let result = tokio::time::timeout(deadline, async {
        let (status, (), ()) = tokio::try_join!(
            child.wait(),
            stdout.read(stdout_pipe),
            stderr.read(stderr_pipe),
        )?;
        Ok::<_, io::Error>(status)
    })
    .await;

    let (exit_code, timed_out) = match result {
        Ok(status) => {
            use std::os::unix::process::ExitStatusExt;
            let status = status.context("Read ProjectHub command result")?;
            group.0 = None;
            let code = status
                .code()
                .unwrap_or_else(|| 128 + status.signal().unwrap_or(1));
            // Only our expired deadline classifies a command as timed_out.
            (Some(code), false)
        }
        Err(_) => {
            on_timeout().await;
            drop(group);
            child
                .wait()
                .await
                .context("Reap timed-out ProjectHub command")?;
            (None, true)
        }
    };

    Ok(ExecutionOutcome {
        exit_code,
        timed_out,
        stdout,
        stderr,
    })
}

async fn terminate_guest_process_group(container_id: &str, run_id: &str, root: bool) {
    let user = if root {
        "0:0".to_owned()
    } else {
        format!("{}:{}", geteuid().as_raw(), getegid().as_raw())
    };
    let pidfile = format!("/tmp/.phub-mcp-{run_id}.pgid");
    let mut cmd = Command::new("podman");
    cmd.args([
        "--remote=false",
        "exec",
        "--user",
        &user,
        container_id,
        "/bin/sh",
        "-c",
        GUEST_KILL_COMMAND,
        "phub-mcp-kill",
        &pidfile,
    ])
    .kill_on_drop(true)
    .stdin(Stdio::null())
    .stdout(Stdio::null())
    .stderr(Stdio::null());

    if let Ok(mut child) = cmd.spawn() {
        let _ = tokio::time::timeout(GUEST_KILL_TIMEOUT, child.wait()).await;
    }
}

struct CommandGroup(Option<Pid>);

impl Drop for CommandGroup {
    fn drop(&mut self) {
        if let Some(pid) = self.0 {
            let _ = kill_process_group(pid, Signal::KILL);
        }
    }
}

const HEAD_LIMIT: usize = 16 * 1024;
const TRUNCATION_MARKER: &[u8] = b"\n...[output truncated]...\n";
const TAIL_LIMIT: usize = OUTPUT_LIMIT - HEAD_LIMIT - TRUNCATION_MARKER.len();

#[derive(Default)]
struct Capture {
    head: Vec<u8>,
    tail: VecDeque<u8>,
    truncated: bool,
}

impl Capture {
    fn push(&mut self, chunk: &[u8]) {
        let mut rest = chunk;
        if self.head.len() < HEAD_LIMIT {
            let take = rest.len().min(HEAD_LIMIT - self.head.len());
            self.head.extend_from_slice(&rest[..take]);
            rest = &rest[take..];
        }
        if rest.is_empty() {
            return;
        }
        let max_tail = if self.truncated {
            TAIL_LIMIT
        } else {
            OUTPUT_LIMIT - HEAD_LIMIT
        };
        if !self.truncated && self.tail.len() + rest.len() > OUTPUT_LIMIT - HEAD_LIMIT {
            self.truncated = true;
            while self.tail.len() > TAIL_LIMIT {
                self.tail.pop_front();
            }
            let excess = (self.tail.len() + rest.len()).saturating_sub(TAIL_LIMIT);
            for _ in 0..excess.min(self.tail.len()) {
                self.tail.pop_front();
            }
            if rest.len() > TAIL_LIMIT {
                rest = &rest[rest.len() - TAIL_LIMIT..];
            }
            self.tail.extend(rest.iter().copied());
            return;
        }
        if rest.len() >= max_tail {
            self.tail.clear();
            self.tail.extend(&rest[rest.len() - max_tail..]);
        } else {
            let overflow = (self.tail.len() + rest.len()).saturating_sub(max_tail);
            for _ in 0..overflow {
                self.tail.pop_front();
            }
            self.tail.extend(rest.iter().copied());
        }
    }

    async fn read(&mut self, mut pipe: impl AsyncRead + Unpin) -> io::Result<()> {
        let mut buffer = [0_u8; 8192];
        loop {
            let count = pipe.read(&mut buffer).await?;
            if count == 0 {
                return Ok(());
            }
            self.push(&buffer[..count]);
        }
    }

    fn into_lossy_string(mut self) -> String {
        let mut out = self.head;
        if self.truncated {
            out.extend_from_slice(TRUNCATION_MARKER);
        }
        out.extend(self.tail.drain(..));
        String::from_utf8_lossy(&out).into_owned()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    use super::*;

    fn spawn_sh(script: &str) -> Child {
        Command::new("/bin/sh")
            .args(["-c", script])
            .process_group(0)
            .kill_on_drop(true)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn /bin/sh")
    }

    #[tokio::test]
    async fn sigkill_and_sigterm_are_not_misclassified_as_timeout() {
        for (script, expected_code) in [
            ("sleep 0.05; kill -KILL $$", 137),
            ("sleep 0.05; kill -TERM $$", 143),
            ("sleep 0.05; exit 124", 124),
        ] {
            let called = Arc::new(AtomicBool::new(false));
            let called_cb = Arc::clone(&called);
            let outcome = execute_with_deadline(
                spawn_sh(script),
                Duration::from_millis(500),
                move || async move {
                    called_cb.store(true, Ordering::SeqCst);
                },
            )
            .await
            .expect("execute command");
            assert_eq!(outcome.exit_code, Some(expected_code));
            assert!(!outcome.timed_out);
            assert!(!called.load(Ordering::SeqCst));
        }
    }

    #[tokio::test]
    async fn expired_deadline_sets_timed_out_and_invokes_cleanup() {
        let called = Arc::new(AtomicBool::new(false));
        let called_cb = Arc::clone(&called);
        let outcome = execute_with_deadline(
            spawn_sh("sleep 10 & wait"),
            Duration::from_millis(80),
            move || async move {
                called_cb.store(true, Ordering::SeqCst);
            },
        )
        .await
        .expect("execute timed out command");
        assert_eq!(outcome.exit_code, None);
        assert!(outcome.timed_out);
        assert!(called.load(Ordering::SeqCst));
    }

    #[test]
    fn capture_retains_head_and_tail_errors_within_output_limit() {
        let mut cap = Capture::default();
        let header = b"HEADER: starting compiler build\n";
        let middle = vec![b'x'; 100 * 1024];
        let trailer = b"\nerror[E0308]: mismatched types on final line\n";
        cap.push(header);
        cap.push(&middle);
        cap.push(trailer);
        assert!(cap.truncated);
        let text = cap.into_lossy_string();
        assert!(text.len() <= OUTPUT_LIMIT, "len={}", text.len());
        assert!(text.starts_with("HEADER: starting compiler build\n"));
        assert!(text.contains("...[output truncated]..."));
        assert!(text.ends_with("error[E0308]: mismatched types on final line\n"));

        let mut small = Capture::default();
        small.push(b"short output");
        assert!(!small.truncated);
        assert_eq!(small.into_lossy_string(), "short output");
    }
}
