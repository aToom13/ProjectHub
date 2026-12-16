//! Translate workspace paths in standard LSP stdio messages.
use std::{
    env,
    io::{self, BufRead, BufReader, Read, Write},
    os::unix::process::ExitStatusExt,
    path::{Component, Path},
    process::{Command, Stdio},
    thread,
};

use anyhow::{Context, Result, ensure};
use percent_encoding::{NON_ALPHANUMERIC, percent_decode_str, utf8_percent_encode};
use projecthub_core::{config::ProjectConfig, registry::ProjectEntry};
use serde_json::Value;

const URI_PATH: &percent_encoding::AsciiSet = &NON_ALPHANUMERIC
    .remove(b'/')
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'~')
    .remove(b'+')
    .remove(b'@')
    .remove(b':')
    .remove(b'=')
    .remove(b'$')
    .remove(b',')
    .remove(b';')
    .remove(b'&');

pub(crate) fn run(entry: &ProjectEntry, argv: &[String]) -> Result<i32> {
    let config = ProjectConfig::load(&entry.workspace_path)?;
    let host = entry
        .workspace_path
        .to_str()
        .context("Workspace path is not UTF-8")?
        .to_owned();
    let guest = config
        .workspace
        .container_path
        .to_str()
        .context("Guest path is not UTF-8")?
        .to_owned();
    let mut child = Command::new(env::current_exe()?)
        .args(["run", &entry.name, "--"])
        .args(argv)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .context("Start the project language server")?;
    let input = child
        .stdin
        .take()
        .context("Open guest language server stdin")?;
    let output = child
        .stdout
        .take()
        .context("Open guest language server stdout")?;
    let (source, destination) = (host.clone(), guest.clone());
    thread::spawn(move || {
        if let Err(err) = relay(io::stdin().lock(), input, &source, &destination)
            && !err
                .downcast_ref::<io::Error>()
                .is_some_and(|err| err.kind() == io::ErrorKind::BrokenPipe)
        {
            eprintln!("ProjectHub LSP input: {err:#}");
        }
    });
    let result = relay(BufReader::new(output), io::stdout().lock(), &guest, &host);
    if result.is_err() {
        let _ = child.kill();
    }
    let status = child.wait()?;
    result?;
    Ok(status
        .code()
        .unwrap_or_else(|| 128 + status.signal().unwrap_or(1)))
}

fn relay(
    mut source: impl BufRead,
    mut destination: impl Write,
    root: &str,
    target: &str,
) -> Result<()> {
    loop {
        let mut length = None;
        let mut header = String::new();
        loop {
            header.clear();
            let size = (&mut source).take(8193).read_line(&mut header)?;
            if size == 0 && length.is_none() {
                return Ok(());
            }
            ensure!(
                size <= 8192 && header.ends_with("\r\n"),
                "Invalid LSP header"
            );
            if header == "\r\n" {
                break;
            }
            if let Some((name, value)) = header.split_once(':')
                && name.eq_ignore_ascii_case("Content-Length")
            {
                ensure!(length.is_none(), "Duplicate LSP Content-Length");
                length = Some(
                    value
                        .trim()
                        .parse::<usize>()
                        .context("Invalid LSP Content-Length")?,
                );
            }
        }

        let length = length.context("Missing LSP Content-Length")?;
        ensure!(length <= 64 * 1024 * 1024, "LSP message exceeds 64 MiB");
        let mut body = vec![0; length];
        source.read_exact(&mut body)?;
        let mut message: Value = serde_json::from_slice(&body)?;
        rewrite(&mut message, "", root, target);
        let body = serde_json::to_vec(&message)?;
        write!(destination, "Content-Length: {}\r\n\r\n", body.len())?;
        destination.write_all(&body)?;
        destination.flush()?;
    }
}

fn rewrite(message: &mut Value, field: &str, root: &str, target: &str) {
    match message {
        Value::Object(fields) => {
            if field == "changes" {
                *fields = std::mem::take(fields)
                    .into_iter()
                    .map(|(key, mut value)| {
                        rewrite(&mut value, &key, root, target);
                        let key = map_uri(&key, root, target).unwrap_or(key);
                        (key, value)
                    })
                    .collect();
            } else {
                for (key, value) in fields.iter_mut() {
                    rewrite(value, key, root, target);
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                rewrite(item, field, root, target);
            }
        }
        Value::String(text) if field == "rootPath" => {
            if let Some(path) = remap(text, root, target) {
                *text = path;
            }
        }
        Value::String(text)
            if field == "uri"
                || field == "target"
                || field.ends_with("Uri")
                || field.ends_with("Uris") =>
        {
            if let Some(uri) = map_uri(text, root, target) {
                *text = uri;
            }
        }
        _ => {}
    }
}

fn map_uri(uri: &str, root: &str, target: &str) -> Option<String> {
    let rest = uri.strip_prefix("file://")?;
    let rest = rest.strip_prefix("localhost").unwrap_or(rest);
    let (without_fragment, fragment) = match rest.split_once('#') {
        Some((before, frag)) => (before, Some(frag)),
        None => (rest, None),
    };
    let (path, query) = match without_fragment.split_once('?') {
        Some((p, q)) => (p, Some(q)),
        None => (without_fragment, None),
    };
    if !path.starts_with('/') {
        return None;
    }
    let decoded = percent_decode_str(path).decode_utf8().ok()?;
    let mapped = remap(&decoded, root, target)?;
    let mut out = format!("file://{}", utf8_percent_encode(&mapped, URI_PATH));
    if let Some(query) = query {
        out.push('?');
        out.push_str(query);
    }
    if let Some(fragment) = fragment {
        out.push('#');
        out.push_str(fragment);
    }
    Some(out)
}

fn remap(path: &str, root: &str, target: &str) -> Option<String> {
    let suffix = Path::new(path).strip_prefix(root).ok()?;
    if suffix.components().any(|part| part == Component::ParentDir) {
        return None;
    }
    if suffix.as_os_str().is_empty() {
        return Some(target.to_owned());
    }
    Path::new(target)
        .join(suffix)
        .into_os_string()
        .into_string()
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn maps_file_uris_and_edit_keys_without_rewriting_document_text() {
        let old = "file:///home/user/my%20app/src.ts";
        let new = "file:///workspace/src.ts";
        let mut message = json!({
            "uri": old, "text": old, "oldUri": "file:///home/user/my%20app2/untouched",
            "changes": { old: [] }
        });
        rewrite(&mut message, "", "/home/user/my app", "/workspace");
        assert_eq!(message["uri"], new);
        assert_eq!(message["text"], old);
        assert_eq!(message["oldUri"], "file:///home/user/my%20app2/untouched");
        assert!(message["changes"].get(new).is_some());
        assert_eq!(
            map_uri(new, "/workspace", "/home/user/my app").as_deref(),
            Some(old)
        );
        let complex = "file:///home/user/my%20app/a+b@v1:2=3.ts?line=10#L10C2";
        assert_eq!(
            map_uri(complex, "/home/user/my app", "/workspace").as_deref(),
            Some("file:///workspace/a+b@v1:2=3.ts?line=10#L10C2")
        );
    }
}
