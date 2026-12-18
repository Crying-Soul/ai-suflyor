//! Local Claude Code (`claude -p` in stream-json mode) as the backend: uses the user's
//! `claude login` session instead of an API key. One persistent process per tier;
//! the process keeps the conversation, so each turn sends only the new transcript.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use protocol::ErrorKind;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tracing::{info, warn};

use super::{Chunk, StreamEvent, Turn, Usage};

/// The lines of `claude -p --output-format stream-json` that matter here.
#[derive(serde::Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Message {
    StreamEvent {
        event: StreamEvent,
    },
    System {
        #[serde(default)]
        subtype: String,
        #[serde(default)]
        model: Value,
        #[serde(default)]
        tools: Value,
        // `api_retry`: a failed API request that Claude Code retries.
        #[serde(default)]
        attempt: u32,
        #[serde(default)]
        max_retries: u32,
        #[serde(default)]
        retry_delay_ms: u64,
        #[serde(default)]
        error_status: Value,
        #[serde(default)]
        error: Value,
    },
    Result {
        #[serde(default)]
        usage: Usage,
        #[serde(default)]
        is_error: bool,
        #[serde(default)]
        result: Option<String>,
        #[serde(default)]
        subtype: String,
    },
    #[serde(other)]
    Other,
}

/// The last lines Claude Code wrote to stderr: the reason it exited, if any.
const STDERR_TAIL: usize = 5;

/// Claude Code retries a failed API request up to 10 times with a growing backoff (minutes in all)
/// and waits up to 10 min for a reply: in a live call an error must surface in seconds.
/// The user's own environment wins. Not passed through `wsl.exe` (that needs WSLENV).
const ENV: [(&str, &str); 2] = [("CLAUDE_CODE_MAX_RETRIES", "2"), ("API_TIMEOUT_MS", "30000")];

struct Proc {
    _child: Child,
    stderr: Arc<Mutex<VecDeque<String>>>,
    /// Reads stderr into `stderr`; awaited at exit, so the reason is in before it is read.
    stderr_task: tokio::task::JoinHandle<()>,
    stdin: ChildStdin,
    lines: Lines<BufReader<ChildStdout>>,
    model: String,
}

pub struct CodeSession {
    /// argv prefix, e.g. ["claude"] or ["wsl.exe", "-e", "/path/to/claude"].
    command: Vec<String>,
    system: String,
    effort: String,
    /// Empty working directory: no project files, CLAUDE.md or settings get picked up.
    dir: PathBuf,
    proc: Option<Proc>,
    fresh: bool,
    next_request: u64,
    /// A warm-up candidate borrows its owner's dir and must not remove it on drop.
    owns_dir: bool,
}

/// Removes temp dirs of sessions a crashed core left behind: `Drop` cleanup does not run on
/// the exit-101 panic path, so a `%TEMP%/suflyor-core-claude-*` survives it.
pub fn sweep_temp_dirs() {
    let Ok(entries) = std::fs::read_dir(std::env::temp_dir()) else { return };
    // The pid is in the name: a second core running next to this one keeps its live session dirs.
    let pid = std::process::id().to_string();
    for e in entries.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if !name.starts_with("suflyor-core-claude-") {
            continue;
        }
        let mine = name.rsplit('-').nth(1) == Some(pid.as_str());
        let stale = e.metadata().and_then(|m| m.modified()).is_ok_and(|t| t.elapsed().map_or(true, |d| d.as_secs() > 24 * 3600));
        if mine || stale {
            let _ = std::fs::remove_dir_all(e.path());
        }
    }
}

impl CodeSession {
    pub fn new(command: Vec<String>, system: String, effort: String, tier: &str) -> CodeSession {
        // One directory per session: two sessions of one tier (notes and call summary) or two cores
        // must not overwrite each other's system.txt.
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("suflyor-core-claude-{tier}-{}-{n}", std::process::id()));
        CodeSession { command, system, effort, dir, proc: None, fresh: true, next_request: 1, owns_dir: true }
    }

    fn spawn(&mut self, model: &str) -> Result<()> {
        self.proc = None; // kill_on_drop ends the old process
        let (exe, prefix) = self.command.split_first().context("claudeCode.command is empty")?;
        std::fs::create_dir_all(&self.dir)?;
        // A file avoids quoting a multi-line prompt through wsl.exe; the path is relative to cwd.
        std::fs::write(self.dir.join("system.txt"), &self.system)?;
        let mut cmd = Command::new(exe);
        cmd.args(prefix)
            .args(["-p", "--input-format", "stream-json", "--output-format", "stream-json", "--include-partial-messages", "--verbose"])
            .args(["--model", model, "--effort", &self.effort, "--system-prompt-file", "system.txt"])
            .args(["--tools", "", "--no-session-persistence", "--setting-sources", "", "--strict-mcp-config"])
            .current_dir(&self.dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        for (k, v) in ENV {
            if std::env::var_os(k).is_none() {
                cmd.env(k, v);
            }
        }
        #[cfg(windows)]
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        let mut child = cmd.spawn().with_context(|| format!("start {}", self.command.join(" ")))?;
        let stdin = child.stdin.take().unwrap();
        let lines = BufReader::new(child.stdout.take().unwrap()).lines();
        let mut err_lines = BufReader::new(child.stderr.take().unwrap()).lines();
        let stderr = Arc::new(Mutex::new(VecDeque::new()));
        let tail = stderr.clone();
        let stderr_task = tokio::spawn(async move {
            while let Ok(Some(l)) = err_lines.next_line().await {
                warn!("claude: {l}");
                let mut t = tail.lock().unwrap();
                if t.len() == STDERR_TAIL {
                    t.pop_front();
                }
                t.push_back(l);
            }
        });
        info!("claude code started: {} (model {model}, pid {:?})", self.command.join(" "), child.id());
        self.proc = Some(Proc { _child: child, stderr, stderr_task, stdin, lines, model: model.to_string() });
        self.fresh = true;
        Ok(())
    }

    /// Starts the process if needed (or restarts it for another model). True if its history is empty.
    pub fn prepare(&mut self, model: &str) -> Result<bool> {
        if self.proc.as_ref().is_none_or(|p| p.model != model) {
            self.spawn(model)?;
        }
        Ok(std::mem::take(&mut self.fresh))
    }

    /// The first turn of a fresh process takes several seconds (sign-in check); pay it up front.
    /// Runs on a candidate process: a warm-up cut short by a question is dropped without an
    /// interrupt drain, leaving this session clean for the real turn.
    pub async fn warm(&mut self, model: &str, out: &mut (dyn FnMut(Chunk) + Send)) -> Result<()> {
        if self.proc.as_ref().is_some_and(|p| p.model == model) {
            return Ok(());
        }
        self.proc = None;
        let mut cand = CodeSession {
            command: self.command.clone(),
            system: self.system.clone(),
            effort: self.effort.clone(),
            dir: self.dir.clone(),
            proc: None,
            fresh: true,
            next_request: 1,
            owns_dir: false,
        };
        cand.prepare(model)?;
        let t = Instant::now();
        cand.ask(&Turn::text("Reply with OK."), &mut |c| {
            if !matches!(c, Chunk::Text(_)) {
                out(c);
            }
        })
        .await?;
        info!("claude code warm in {} ms", t.elapsed().as_millis());
        self.proc = cand.proc.take();
        // The caller's conversation is still empty (the warm "OK" turn is protocol noise).
        self.fresh = true;
        self.next_request = cand.next_request;
        Ok(())
    }

    async fn send(&mut self, v: Value) -> Result<()> {
        let res = async {
            let p = self.proc.as_mut().context("claude code is not running")?;
            let mut line = serde_json::to_vec(&v)?;
            line.push(b'\n');
            p.stdin.write_all(&line).await?;
            p.stdin.flush().await?;
            anyhow::Ok(())
        }
        .await;
        if res.is_err() {
            // A dead child cannot accept the next turn: let prepare() spawn a fresh process.
            self.proc = None;
            self.fresh = true;
        }
        res
    }

    async fn next(&mut self) -> Result<Value> {
        let p = self.proc.as_mut().context("claude code is not running")?;
        loop {
            match p.lines.next_line().await {
                Ok(Some(l)) => match serde_json::from_str::<Value>(&l) {
                    Ok(v) => return Ok(v),
                    Err(_) => warn!("claude: non-JSON output: {l}"),
                },
                Ok(None) | Err(_) => {
                    let mut tail = String::new();
                    if let Some(mut p) = self.proc.take() {
                        let _ = tokio::time::timeout(Duration::from_millis(500), &mut p.stderr_task).await;
                        tail = p.stderr.lock().unwrap().iter().cloned().collect::<Vec<_>>().join(" | ");
                    }
                    warn!("claude code exited; stderr: {tail}");
                    // No reason given: most likely the login (or a wrong claudeCode.command).
                    let kind = match super::kind_of_text(&tail) {
                        ErrorKind::Other => ErrorKind::Auth,
                        k => k,
                    };
                    let why = if tail.is_empty() { "check `claude login` and claudeCode.command".to_string() } else { tail };
                    return Err(super::fail(kind, format!("claude code exited: {why}")));
                }
            }
        }
    }

    pub async fn ask(&mut self, turn: &Turn, out: &mut (dyn FnMut(Chunk) + Send)) -> Result<()> {
        self.send(json!({"type": "user", "message": {"role": "user", "content": turn.content()}})).await?;
        // Where a turn spends its time: before the first line (process or network), before the
        // first text (the model), then streaming.
        let t = Instant::now();
        let (mut first_line, mut first_text, mut retries) = (None, None, 0);
        loop {
            let v = self.next().await?;
            first_line.get_or_insert_with(|| t.elapsed().as_millis());
            let Ok(msg) = serde_json::from_value::<Message>(v) else { continue };
            match msg {
                Message::StreamEvent { event: StreamEvent::ContentBlockDelta { delta } } => {
                    if let Some(text) = delta.text() {
                        first_text.get_or_insert_with(|| t.elapsed().as_millis());
                        out(Chunk::Text(text.to_string()));
                    }
                }
                Message::System { subtype, model, tools, .. } if subtype == "init" => {
                    info!("claude code session: model {model}, tools {tools}");
                }
                Message::System { subtype, attempt, max_retries, retry_delay_ms, error_status, error, .. } if subtype == "api_retry" => {
                    retries += 1;
                    let error = error.as_str().map_or_else(|| error.to_string(), str::to_string);
                    warn!("claude code: API request failed ({error}, status {error_status}), retry {attempt}/{max_retries} in {retry_delay_ms} ms");
                    out(Chunk::Retry { attempt, max: max_retries, error });
                }
                Message::System { subtype, .. } => tracing::debug!("claude code: system {subtype}"),
                Message::Result { usage, is_error, result, subtype } => {
                    info!(
                        "claude code turn: first line {first_line:?} ms, first text {first_text:?} ms, total {} ms, retries {retries}",
                        t.elapsed().as_millis()
                    );
                    out(usage.chunk());
                    if is_error {
                        let text = result.unwrap_or(subtype);
                        return Err(super::fail(super::kind_of_text(&text), format!("claude code: {text}")));
                    }
                    return Ok(());
                }
                _ => {}
            }
        }
    }

    /// Stops the turn in progress and waits for its `result`, so the next turn starts clean.
    pub async fn interrupt(&mut self) {
        if self.proc.is_none() {
            return;
        }
        let id = format!("interrupt-{}", self.next_request);
        self.next_request += 1;
        let req = json!({"type": "control_request", "request_id": id, "request": {"subtype": "interrupt"}});
        let drained = async {
            self.send(req).await?;
            while self.next().await?["type"] != "result" {}
            anyhow::Ok(())
        };
        if !matches!(tokio::time::timeout(Duration::from_secs(3), drained).await, Ok(Ok(()))) {
            warn!("claude code did not stop in time, restarting it");
            self.proc = None;
        }
    }

    /// Takes effect at the next spawn: the prompt file is written then.
    pub fn set_system(&mut self, system: String) {
        self.system = system;
    }

    pub fn reset(&mut self) {
        self.proc = None;
        self.fresh = true;
    }
}

impl Drop for CodeSession {
    fn drop(&mut self) {
        self.proc = None; // kill_on_drop: the process lets go of its working directory
        if self.owns_dir {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A stand-in for `claude -p` in stream-json mode. It echoes "<model>|<system.txt>|<text>" as two
    /// deltas; "fail" ends the turn with an error result, "exit" quits, "hang" never answers.
    const FAKE: &str = r#"
const fs = require("fs");
const out = (v) => process.stdout.write(JSON.stringify(v) + "\n");
const model = process.argv[process.argv.indexOf("--model") + 1];
out({ type: "system", subtype: "init", model, tools: [] });
require("readline").createInterface({ input: process.stdin }).on("line", (l) => {
  const m = JSON.parse(l);
  if (m.type === "control_request") return out({ type: "result", subtype: "error_during_execution", is_error: true, usage: {} });
  const text = m.message.content.map((b) => b.text || "").join("");
  if (text === "Reply with OK." && model.startsWith("hang")) return;
  if (text === "exit") process.exit(0);
  if (text === "hang") return;
  if (text === "retry") out({ type: "system", subtype: "api_retry", attempt: 1, max_retries: 2, retry_delay_ms: 500, error_status: null, error: "Can't reach the API server (EAI_AGAIN)" });
  if (text === "region") return out({ type: "result", subtype: "error", is_error: true, result: "API Error: Request blocked (HTTP 403) · the network this request came from isn't allowed", usage: {} });
  if (text === "die") { console.error("fatal: getaddrinfo EAI_AGAIN api.anthropic.com"); process.exit(1); }
  if (text === "fail") return out({ type: "result", subtype: "error", is_error: true, result: "boom", usage: {} });
  console.log("not json");
  const delta = (t) => out({ type: "stream_event", event: { type: "content_block_delta", delta: { type: "text_delta", text: t } } });
  delta(model + "|");
  delta(fs.readFileSync("system.txt", "utf8") + "|" + text);
  out({ type: "result", subtype: "success", is_error: false, usage: { input_tokens: 3, output_tokens: 2 } });
});
"#;

    /// None when node is not installed: the test is skipped.
    fn fake() -> Option<CodeSession> {
        if std::process::Command::new("node").arg("--version").output().is_err() {
            eprintln!("node not found: skipped");
            return None;
        }
        // `--` keeps the session's own flags (-p, --model...) away from node.
        let command = ["node", "-e", FAKE, "--"].map(String::from).to_vec();
        Some(CodeSession::new(command, "SYS".into(), "low".into(), "test"))
    }

    async fn ask(s: &mut CodeSession, text: &str) -> Result<(String, Vec<u64>)> {
        let (mut answer, mut usage) = (String::new(), vec![]);
        s.ask(&Turn::text(text), &mut |c| match c {
            Chunk::Text(t) => answer.push_str(&t),
            Chunk::Usage { input, output, .. } => usage.extend([input, output]),
            Chunk::Retry { attempt, .. } => answer.push_str(&format!("[retry {attempt}]")),
        })
        .await?;
        Ok((answer, usage))
    }

    #[tokio::test]
    async fn streams_the_answer_and_restarts_for_another_model() {
        let Some(mut s) = fake() else { return };
        assert!(s.prepare("m1").unwrap(), "a new process has no history");
        assert_eq!(ask(&mut s, "hi").await.unwrap(), ("m1|SYS|hi".to_string(), vec![3, 2]));
        assert!(!s.prepare("m1").unwrap(), "the same process keeps the conversation");
        s.set_system("NEW".into());
        assert!(s.prepare("m2").unwrap(), "another model: a new process");
        assert_eq!(ask(&mut s, "hi").await.unwrap().0, "m2|NEW|hi", "the new system prompt is written for it");
    }

    #[tokio::test]
    async fn an_error_result_fails_the_turn_and_an_exit_restarts_the_process() {
        let Some(mut s) = fake() else { return };
        s.prepare("m").unwrap();
        let e = ask(&mut s, "fail").await.unwrap_err();
        assert!(e.to_string().contains("boom"), "{e}");
        assert_eq!(ask(&mut s, "again").await.unwrap().0, "m|SYS|again", "the process is still usable");
        let e = ask(&mut s, "region").await.unwrap_err();
        assert_eq!(super::super::error_kind(&e), ErrorKind::Region, "an API error is worded by its text");
        let (answer, _) = ask(&mut s, "retry").await.unwrap();
        assert!(answer.starts_with("[retry 1]m|SYS|retry"), "a retry is reported and the turn goes on: {answer}");
        let e = ask(&mut s, "exit").await.unwrap_err();
        assert_eq!(super::super::error_kind(&e), ErrorKind::Auth, "an exit without a reason points at the login");
        assert!(s.prepare("m").unwrap(), "the next turn starts a new process");
        assert_eq!(ask(&mut s, "back").await.unwrap().0, "m|SYS|back");
        let e = ask(&mut s, "die").await.unwrap_err();
        assert_eq!(super::super::error_kind(&e), ErrorKind::Network, "the reason on stderr decides the kind");
        assert!(e.to_string().contains("EAI_AGAIN"), "{e}");
    }

    #[tokio::test]
    async fn warm_installs_a_ready_process_and_a_cut_warm_leaves_the_session_clean() {
        let Some(mut s) = fake() else { return };
        s.warm("m", &mut |_| {}).await.unwrap();
        assert!(s.prepare("m").unwrap(), "the caller still sends its whole transcript after warm");
        assert_eq!(ask(&mut s, "hi").await.unwrap().0, "m|SYS|hi");
        assert!(!s.prepare("m").unwrap(), "the process keeps the conversation after the first turn");

        let cut = tokio::time::timeout(Duration::from_millis(300), s.warm("hangm", &mut |_| {})).await;
        assert!(cut.is_err(), "the warm turn hangs on the fake");
        assert!(s.prepare("m").unwrap(), "a cut warm-up leaves no history in the session");
        assert_eq!(ask(&mut s, "again").await.unwrap().0, "m|SYS|again");
    }

    #[tokio::test]
    async fn interrupt_drains_the_cancelled_turn() {
        let Some(mut s) = fake() else { return };
        s.prepare("m").unwrap();
        // A finished turn first: node's cold start on a busy CI runner must not eat the interrupt's 3 s.
        ask(&mut s, "up").await.unwrap();
        assert!(tokio::time::timeout(Duration::from_millis(300), ask(&mut s, "hang")).await.is_err());
        s.interrupt().await;
        assert!(!s.prepare("m").unwrap(), "interrupted in time: the process stays");
        assert_eq!(ask(&mut s, "next").await.unwrap().0, "m|SYS|next", "no leftovers of the cancelled turn");
    }
}
