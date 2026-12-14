//! Explicit, bounded native fork requests. Never starts a model turn.

use std::process::Stdio;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{ChildStdin, Command};

use super::super::{NativeResumeCommand, read_json_file, validate_storage_identifier};

pub(super) fn codex(id: &str, point: &str) -> Result<NativeResumeCommand> {
    validate_storage_identifier(id, "session ID")?;
    validate_storage_identifier(point, "turn ID")?;
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async {
            tokio::time::timeout(Duration::from_secs(15), codex_async(id, point))
                .await
                .context("native fork timed out; reopen the session list before retrying")?
        })
}

async fn codex_async(id: &str, point: &str) -> Result<NativeResumeCommand> {
    let dir = tempfile::tempdir()?;
    let status = Command::new("codex")
        .args(["app-server", "generate-json-schema", "--out"])
        .arg(dir.path())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .status()
        .await
        .context("failed to check Codex fork support")?;
    let schema = read_json_file(&dir.path().join("v2/ThreadForkParams.json"))?;
    if !status.success()
        || schema
            .as_ref()
            .and_then(|v| v.pointer("/properties/lastTurnId"))
            .is_none()
    {
        bail!("installed Codex cannot fork at a selected turn; use Shift+F for a context fork");
    }
    let mut child = Command::new("codex")
        .arg("app-server")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .context("failed to start Codex fork service")?;
    let result = async {
        let (mut input, mut output) = (
            child.stdin.take().context("missing Codex stdin")?,
            BufReader::new(child.stdout.take().context("missing Codex stdout")?),
        );
        send(&mut input, json!({"id": 1, "method": "initialize", "params": {"clientInfo": {"name": "mena", "version": env!("CARGO_PKG_VERSION")}}})).await?;
        reply(&mut output, 1).await?;
        send(&mut input, json!({"method": "initialized"})).await?;
        send(&mut input, json!({"id": 2, "method": "thread/fork", "params": {"threadId": id, "lastTurnId": point, "excludeTurns": true}})).await?;
        let fork = reply(&mut output, 2).await?.pointer("/thread/id").and_then(Value::as_str).map(str::to_owned).context("Codex fork response has no thread ID")?;
        validate_storage_identifier(&fork, "fork ID")?;
        if fork == id { bail!("Codex did not create an independent fork"); }
        Ok(NativeResumeCommand { program: "codex".to_owned(), args: vec!["resume".to_owned(), fork] })
    }.await;
    let _ = child.kill().await;
    result
}

async fn send(input: &mut ChildStdin, value: Value) -> Result<()> {
    let mut bytes = serde_json::to_vec(&value)?;
    bytes.push(b'\n');
    input.write_all(&bytes).await?;
    Ok(input.flush().await?)
}

async fn reply<R: tokio::io::AsyncBufRead + Unpin>(output: &mut R, id: u64) -> Result<Value> {
    const MAX_BYTES: usize = 4 * 1024 * 1024;
    let mut bytes = 0;
    for _ in 0..512 {
        let mut line = String::new();
        (&mut *output)
            .take((MAX_BYTES + 1) as u64)
            .read_line(&mut line)
            .await?;
        bytes += line.len();
        if line.is_empty() || bytes > MAX_BYTES {
            bail!("Codex fork response ended or exceeded the read limit");
        }
        let value: Value = serde_json::from_str(&line).context("invalid Codex fork response")?;
        if value.get("id").and_then(Value::as_u64) != Some(id) {
            continue;
        }
        if value.get("error").is_some() {
            bail!("Codex rejected the native fork; use Shift+F for a context fork");
        }
        return value
            .get("result")
            .cloned()
            .context("missing Codex fork result");
    }
    bail!("Codex fork exceeded the response limit")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn native_reply_is_correlated_and_bounded() {
        tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime").block_on(async {
            let mut r = BufReader::new(&b"{\"method\":\"notice\"}\n{\"id\":1,\"result\":{}}\n{\"id\":2,\"result\":{\"thread\":{\"id\":\"child\"}}}\n"[..]);
            assert_eq!(reply(&mut r, 2).await.expect("ok")["thread"]["id"], "child");
            let big = vec![b'x'; 4 * 1024 * 1024 + 2];
            assert!(reply(&mut BufReader::new(big.as_slice()), 2).await.is_err());
            let err = reply(&mut BufReader::new(&b"{\"id\":2,\"error\":{\"message\":\"secret\"}}\n"[..]), 2).await.expect_err("err").to_string();
            assert!(!err.contains("secret"));
        });
    }
}
