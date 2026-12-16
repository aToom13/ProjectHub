//! CLI entrypoint, command dispatch, formatting helpers and tests.

mod args;
mod dispatch;
mod maintenance;

use std::{
    env,
    ffi::OsString,
    io::{self, IsTerminal},
    process::ExitCode,
};

use anyhow::Result;
use clap::Parser;
use projecthub_core::error::CoreError;

pub(crate) use self::args::{Cli, HostEditor, Target};
use crate::{DASHBOARD_SHELL, terminal_session::LAUNCHER_TOKEN_ENV};

/// Run ProjectHub, defaulting to the MCP server for a standalone installation.
pub fn entry(standalone_mcp: bool) -> ExitCode {
    match run(standalone_mcp) {
        Ok(code) => ExitCode::from(u8::try_from(code).unwrap_or(1)),
        Err(err) => {
            if env::args_os()
                .nth(1)
                .is_some_and(|arg| arg == DASHBOARD_SHELL)
                && let Ok(token) = env::var(LAUNCHER_TOKEN_ENV)
                && !token.is_empty()
            {
                if env::var_os("PROJECTHUB_TMUX").as_deref() == Some(std::ffi::OsStr::new("1")) {
                    eprint!("\x1bPtmux;\x1b\x1b]777;projecthub;{token};launcher-error\x07\x1b\\");
                } else {
                    eprint!("\x1b]777;projecthub;{token};launcher-error\x07");
                }
            }
            // Downstream consumers can close a pipeline early (for example, head).
            if err
                .downcast_ref::<io::Error>()
                .is_some_and(|err| err.kind() == io::ErrorKind::BrokenPipe)
            {
                return ExitCode::SUCCESS;
            }
            if let Some(core) = err.downcast_ref::<CoreError>() {
                eprintln!("Error: {core}");
            } else {
                eprintln!("Error: {err:#}");
            }
            ExitCode::FAILURE
        }
    }
}

fn normalize_argv(standalone_mcp: bool, mut argv: Vec<OsString>) -> Vec<OsString> {
    if argv.len() == 1 {
        argv.push(if standalone_mcp {
            "mcp".into()
        } else if io::stdin().is_terminal() && io::stdout().is_terminal() {
            "tui".into()
        } else {
            "--help".into()
        });
    } else if standalone_mcp
        && argv.get(1).and_then(|arg| arg.to_str()).is_some_and(|arg| {
            arg == "--help"
                || arg == "-h"
                || arg == "--profile"
                || arg.starts_with("--profile=")
                || arg == "--tools"
                || arg.starts_with("--tools=")
                || arg == "--allow-security-escalation"
        })
    {
        argv.insert(1, "mcp".into());
    }
    argv
}

fn run(standalone_mcp: bool) -> Result<i32> {
    let argv = normalize_argv(standalone_mcp, env::args_os().collect());
    let sep_word_index = run_separator_index(&argv);
    let cli = Cli::parse_from(argv);
    dispatch::dispatch(standalone_mcp, sep_word_index, cli)
}

fn run_separator_index(argv: &[OsString]) -> Option<usize> {
    let mut iter = argv.iter().skip(1);
    let sub = iter.next()?;
    if sub != "run" {
        return None;
    }
    let mut word_index = 0usize;
    for arg in iter {
        if arg == "--" {
            return Some(word_index);
        }
        if arg == "--root" && word_index == 0 {
            continue;
        }
        word_index += 1;
    }
    None
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use clap::{CommandFactory, Parser};
    use projecthub_core::lifecycle::ProjectSummary;

    use super::{
        args::{Cli, Command, DeviceCommand, TaskCommand, Trigger},
        dispatch::{build_task, print_list, run_target},
        maintenance::maintenance,
        normalize_argv, run_separator_index,
    };

    #[test]
    fn clap_command_tree_has_no_conflicting_arguments() {
        Cli::command().debug_assert();
    }

    #[test]
    fn list_switches_to_labels_when_the_home_column_would_overflow() {
        let record = || ProjectSummary {
            id: "11111111".into(),
            name: "robot".into(),
            template: None,
            image: Some("ubuntu".into()),
            config_error: None,
            setup_pending: false,
            state: "running".into(),
            services: Default::default(),
            activity: None,
            home_bytes: Some(u64::MAX),
        };
        let mut wide = Vec::new();
        print_list(&mut wide, vec![record()], None).unwrap();
        let wide = String::from_utf8(wide).unwrap();
        assert!(wide.starts_with("NAME") && wide.contains("STATE"));
        let width = wide.lines().map(|line| line.chars().count()).max().unwrap();
        let mut narrow = Vec::new();
        print_list(&mut narrow, vec![record()], Some(width - 1)).unwrap();
        let narrow = String::from_utf8(narrow).unwrap();
        assert!(narrow.starts_with("robot\n  State  running\n"));
        assert!(narrow.contains("  Image  ubuntu\n"));
    }

    #[test]
    fn list_aligns_unicode_display_width() {
        let first = ProjectSummary {
            id: "11111111".into(),
            name: "çalışma".into(),
            template: None,
            image: Some("ubuntu".into()),
            config_error: None,
            setup_pending: false,
            state: "stopped".into(),
            services: Default::default(),
            activity: None,
            home_bytes: None,
        };
        let second = ProjectSummary {
            id: "22222222".into(),
            name: "alpha".into(),
            template: None,
            image: Some("ubuntu".into()),
            config_error: None,
            setup_pending: false,
            state: "stopped".into(),
            services: Default::default(),
            activity: None,
            home_bytes: None,
        };
        let mut out = Vec::new();
        print_list(&mut out, vec![first, second], None).unwrap();
        let table = String::from_utf8(out).unwrap();
        let lines: Vec<_> = table.lines().collect();
        let col = |line: &str, marker: char| line.chars().position(|ch| ch == marker).unwrap();
        assert_eq!(
            lines[0]
                .find("HOME")
                .map(|idx| lines[0][..idx].chars().count()),
            Some(col(lines[1], '—'))
        );
        assert_eq!(col(lines[1], '—'), col(lines[2], '—'));
    }

    #[test]
    fn parses_device_and_launcher_targets_with_or_without_project_names() {
        for command in ["attach", "detach"] {
            for project in [None, Some("robot")] {
                let cli = Cli::try_parse_from(
                    ["phub", "devices", command]
                        .into_iter()
                        .chain(project)
                        .chain(["/dev/video0"]),
                )
                .unwrap();
                let target = match cli.command {
                    Command::Devices {
                        command: DeviceCommand::Attach(target) | DeviceCommand::Detach(target),
                    } => target,
                    _ => panic!("expected device edit"),
                };
                assert_eq!(target.target(), (project, Path::new("/dev/video0")));
            }
        }
        for (words, expected_first, expected_app) in [
            (vec!["phub", "unexport-app", "demo"], "demo", None),
            (
                vec!["phub", "unexport-app", "robot", "demo"],
                "robot",
                Some("demo"),
            ),
        ] {
            let command = Cli::try_parse_from(words).unwrap().command;
            assert!(
                matches!(command, Command::UnexportApp { first, app } if first == expected_first && app.as_deref() == expected_app)
            );
        }
    }

    #[test]
    fn forwards_flags_and_preserves_explicit_project_selection() {
        for (input, expected_name, expected_args, expected_root) in [
            (
                vec!["run", "echo", "-n", "hello"],
                None,
                vec!["echo", "-n", "hello"],
                false,
            ),
            (
                vec!["run", "grep", "--", "-n", "needle"],
                None,
                vec!["grep", "--", "-n", "needle"],
                false,
            ),
            (
                vec!["run", "demo", "--", "--root"],
                Some("demo"),
                vec!["--root"],
                false,
            ),
            (
                vec!["run", "demo", "--root", "--", "id", "-u"],
                Some("demo"),
                vec!["id", "-u"],
                true,
            ),
            (
                vec!["run", "--root", "--", "demo", "--"],
                None,
                vec!["demo", "--"],
                true,
            ),
            (vec!["run", "demo", "cat"], Some("demo"), vec!["cat"], false),
        ] {
            let argv: Vec<_> = std::iter::once("phub")
                .chain(input)
                .map(std::ffi::OsString::from)
                .collect();
            let sep = run_separator_index(&argv);
            let cli = Cli::try_parse_from(&argv).unwrap();
            let Command::Run { root, words } = cli.command else {
                panic!("expected run");
            };
            let (project, root, args) =
                run_target(sep, root, &words, |name| Ok(name == "demo")).unwrap();
            assert_eq!(
                (project, args, root),
                (
                    expected_name,
                    expected_args
                        .iter()
                        .map(|arg| (*arg).to_owned())
                        .collect::<Vec<_>>()
                        .as_slice(),
                    expected_root
                )
            );
        }

        let argv: Vec<_> = ["phub", "run", "demo", "--"]
            .into_iter()
            .map(std::ffi::OsString::from)
            .collect();
        let sep = run_separator_index(&argv);
        let Command::Run { root, words } = Cli::try_parse_from(&argv).unwrap().command else {
            panic!("expected run");
        };
        assert!(run_target(sep, root, &words, |name| Ok(name == "demo")).is_err());
    }

    #[test]
    fn standalone_mcp_rejects_update_and_remove() {
        for flag in ["--update", "--remove"] {
            let err = maintenance(true, flag, true).unwrap_err();
            assert!(err.to_string().contains("phub-mcp cannot run"));
        }
    }

    #[test]
    fn init_and_gui_subcommands_parse_new_flags() {
        let cli = Cli::try_parse_from(["phub", "init", "--refresh-identity", "--yes"]).unwrap();
        assert!(matches!(
            cli.command,
            Command::Init {
                refresh_identity: true,
                yes: true,
                ..
            }
        ));
        assert!(Cli::try_parse_from(["phub", "init", "--yes"]).is_err());
        assert!(Cli::try_parse_from(["phub", "gui", "press-key", "demo", "Return"]).is_ok());
        assert!(Cli::try_parse_from(["phub", "gui", "focus-window", "demo", "42"]).is_ok());
    }

    #[test]
    fn task_set_rejects_irrelevant_time_and_timezone_flags() {
        assert!(build_task(Trigger::Start, "echo hi".into(), Some("5m".into()), None).is_err());
        assert!(build_task(Trigger::Start, "echo hi".into(), None, Some("UTC".into())).is_err());
        assert!(
            build_task(
                Trigger::Every,
                "echo hi".into(),
                Some("5m".into()),
                Some("UTC".into())
            )
            .is_err()
        );
        assert!(
            build_task(
                Trigger::Stop,
                "echo hi".into(),
                Some("10".into()),
                Some("UTC".into())
            )
            .is_err()
        );
        assert!(build_task(Trigger::Daily, "echo hi".into(), Some("08:00".into()), None).is_ok());
    }

    #[test]
    fn parses_task_set_without_default_timezone_when_omitted() {
        let cli = Cli::try_parse_from([
            "phub",
            "task",
            "set",
            "demo",
            "boot",
            "--trigger",
            "start",
            "--command",
            "true",
        ])
        .unwrap();
        let Command::Task {
            command: TaskCommand::Set { timezone, .. },
        } = cli.command
        else {
            panic!("expected task set");
        };
        assert_eq!(timezone, None);
    }

    #[test]
    fn parses_security_import_and_mcp_profile_commands() {
        let sec = Cli::try_parse_from([
            "phub",
            "security",
            "demo",
            "--network",
            "host",
            "--gpu",
            "--no-gui",
            "--json",
        ])
        .unwrap();
        assert!(matches!(sec.command, Command::Security { json: true, .. }));
        assert!(Cli::try_parse_from(["phub", "security", "--gpu", "--no-gpu"]).is_err());

        let compose = Cli::try_parse_from([
            "phub",
            "init",
            "--from-compose",
            "docker-compose.yml",
            "--service",
            "api",
        ])
        .unwrap();
        assert!(matches!(
            compose.command,
            Command::Init {
                from_compose: Some(_),
                service: Some(_),
                ..
            }
        ));
        assert!(
            Cli::try_parse_from(["phub", "init", "--from-compose", "--from-devcontainer"]).is_err()
        );
        assert!(Cli::try_parse_from(["phub", "init", "--service", "api"]).is_err());

        let mcp = Cli::try_parse_from([
            "phub",
            "mcp",
            "--profile",
            "core",
            "--tools",
            "list_projects,run_command",
        ])
        .unwrap();
        assert!(matches!(
            mcp.command,
            Command::Mcp {
                profile: Some(crate::mcp::McpProfile::Core),
                tools: Some(_),
                allow_security_escalation: false,
            }
        ));

        let normalized = normalize_argv(
            true,
            vec!["phub-mcp".into(), "--profile".into(), "agent".into()],
        );
        let standalone = Cli::try_parse_from(normalized).unwrap();
        assert!(matches!(
            standalone.command,
            Command::Mcp {
                profile: Some(crate::mcp::McpProfile::Agent),
                allow_security_escalation: false,
                ..
            }
        ));

        assert_eq!(
            normalize_argv(true, vec!["phub-mcp".into(), "--help".into()]),
            vec![
                std::ffi::OsString::from("phub-mcp"),
                std::ffi::OsString::from("mcp"),
                std::ffi::OsString::from("--help"),
            ]
        );
        assert!(
            Cli::try_parse_from(normalize_argv(
                true,
                vec!["phub-mcp".into(), "--allow-security-escalation".into()],
            ))
            .is_ok()
        );
    }
}
