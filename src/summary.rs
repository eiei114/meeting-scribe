//! On-demand summary of the meeting so far, written by a coding agent CLI you
//! are already signed in to: Claude Code (`claude`) or pi (`pi`).
//!
//! Pressing 要約 sends the note (your typed メモ plus the appended transcript)
//! to the agent on stdin, with tools, MCP servers and sessions turned off. The
//! agent streams JSON; text deltas land in [`Progress`] as they arrive so the
//! window can show the summary growing. Nothing leaves the machine until you
//! press the button, and then only to the agent you picked.

use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context as _};
use serde_json::Value;

use crate::agent::{self, Agent, Choice};
use crate::config::{self, Config};
use crate::note;
use crate::pipeline::TranscriptLine;

/// What the agent has produced so far. Written by the reader thread, copied
/// by the window on every tick.
#[derive(Clone, Debug, Default)]
pub struct Progress {
    pub text: String,
    /// The model is reasoning and has not written text yet.
    pub thinking: bool,
    pub done: bool,
    pub stopped: bool,
    pub error: Option<String>,
    pub finished_at: Option<Instant>,
}

pub type SharedProgress = Arc<Mutex<Progress>>;

pub struct Job {
    pub agent: Agent,
    pub choice: Choice,
    pub progress: SharedProgress,
    pub started: Instant,
    pid: u32,
}

impl Job {
    pub fn is_running(&self) -> bool {
        self.progress.lock().map(|p| !p.done).unwrap_or(false)
    }

    /// Stops the agent and everything it started (pi runs under cmd.exe and
    /// node, so killing only the direct child would leave node writing).
    pub fn stop(&self) {
        if !self.is_running() {
            return;
        }
        kill_tree(self.pid);
        if let Ok(mut progress) = self.progress.lock() {
            progress.stopped = true;
            progress.thinking = false;
            progress.done = true;
            progress.finished_at.get_or_insert_with(Instant::now);
        }
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        self.stop();
    }
}

fn kill_tree(pid: u32) {
    let mut command = Command::new("taskkill");
    command.args(["/PID", &pid.to_string(), "/T", "/F"]).stdout(Stdio::null()).stderr(Stdio::null());
    agent::no_window(&mut command);
    let _ = command.status();
}

/// One line, so it survives being passed through `pi.cmd`.
const SYSTEM_PROMPT: &str =
    "あなたは会議の議事録係です。渡された会議メモを、指示に従って日本語の Markdown で要約します。";

/// Starts the agent on `note_text` (the note as it is now, or the transcript
/// lines when there is no note).
pub fn start(agent: Agent, choice: &Choice, config: &Config, note_text: &str) -> anyhow::Result<Job> {
    let input = format!("{}\n\n---\n\n{}", config.summary_prompt.trim(), note_text);
    start_with(agent, choice, config, SYSTEM_PROMPT, input)
}

/// Runs the agent to the end and returns what it wrote (used for translation).
pub fn run_blocking(
    agent: Agent,
    choice: &Choice,
    config: &Config,
    system_prompt: &str,
    input: String,
    timeout: Duration,
) -> anyhow::Result<String> {
    let job = start_with(agent, choice, config, system_prompt, input)?;
    let deadline = Instant::now() + timeout;
    loop {
        std::thread::sleep(Duration::from_millis(100));
        let p = job.progress.lock().map(|p| p.clone()).unwrap_or_default();
        if p.done {
            return match p.error {
                Some(error) => Err(anyhow!(error)),
                None => Ok(p.text),
            };
        }
        if Instant::now() > deadline {
            job.stop();
            bail!("{} が {} 秒以内に終わりませんでした", agent.label(), timeout.as_secs());
        }
    }
}

/// Starts the agent with `system_prompt` (one line: it passes through
/// `pi.cmd`) and `input` on stdin.
pub fn start_with(
    agent: Agent,
    choice: &Choice,
    config: &Config,
    system_prompt: &str,
    input: String,
) -> anyhow::Result<Job> {
    let program = agent::program(agent, config)?;

    let mut command = Command::new(&program);
    match agent {
        Agent::Claude => command.args([
            "-p",
            "--output-format",
            "stream-json",
            "--verbose",
            "--include-partial-messages",
            "--tools",
            "",
            "--strict-mcp-config",
            "--no-session-persistence",
            "--system-prompt",
            system_prompt,
        ]),
        Agent::Pi => command.args([
            "-p",
            "--mode",
            "json",
            "--no-session",
            "--no-tools",
            "--no-context-files",
            "--no-skills",
            "--no-prompt-templates",
            "--no-mcp",
            "--system-prompt",
            system_prompt,
        ]),
        // Read-only sandbox and no saved session; the prompt comes on stdin.
        Agent::Codex => command.args(["exec", "--json", "--skip-git-repo-check", "--ephemeral", "-s", "read-only"]),
    };
    let model = choice.model.trim();
    if !model.is_empty() {
        command.args(["--model", model]);
    }
    let effort = choice.effort.trim();
    if !effort.is_empty() {
        match agent {
            Agent::Claude => command.args(["--effort", effort]),
            Agent::Pi => command.args(["--thinking", effort]),
            Agent::Codex => command.args(["-c", &format!("model_reasoning_effort={effort}")]),
        };
    }
    // Codex takes no system prompt flag; it leads the input instead.
    let input = match agent {
        Agent::Codex => format!("{system_prompt}\n\n{input}"),
        _ => input,
    };
    // A neutral folder, so no project instructions (CLAUDE.md, AGENTS.md) ride along.
    let cwd = config::data_dir();
    std::fs::create_dir_all(&cwd).ok();
    command
        .current_dir(&cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    agent::no_window(&mut command);

    let mut child = command
        .spawn()
        .with_context(|| format!("{} を起動できません: {}", agent.label(), program.display()))?;
    let pid = child.id();
    let stdin = child.stdin.take();
    let stdout = child.stdout.take().ok_or_else(|| anyhow!("stdout を開けません"))?;
    let stderr = child.stderr.take();

    // Feed stdin on its own thread: a long note can fill the pipe before the
    // agent starts reading, and stdout must keep draining meanwhile.
    if let Some(mut stdin) = stdin {
        std::thread::spawn(move || {
            let _ = stdin.write_all(input.as_bytes());
        });
    }
    let stderr_tail = std::thread::spawn(move || {
        let mut text = String::new();
        if let Some(mut stderr) = stderr {
            let _ = stderr.read_to_string(&mut text);
        }
        text
    });

    let progress = SharedProgress::default();
    let shared = progress.clone();
    std::thread::spawn(move || read_output(agent, child, stdout, stderr_tail, shared));

    Ok(Job { agent, choice: choice.clone(), progress, started: Instant::now(), pid })
}

fn read_output(
    agent: Agent,
    mut child: Child,
    stdout: std::process::ChildStdout,
    stderr_tail: std::thread::JoinHandle<String>,
    progress: SharedProgress,
) {
    for line in BufReader::new(stdout).lines() {
        let Ok(line) = line else { break };
        let events = match agent {
            Agent::Claude => parse_claude(&line),
            Agent::Pi => parse_pi(&line),
            Agent::Codex => parse_codex(&line),
        };
        if events.is_empty() {
            continue;
        }
        let Ok(mut p) = progress.lock() else { return };
        if p.stopped {
            return;
        }
        for event in events {
            apply(&mut p, event);
        }
    }
    let status = child.wait();
    let stderr = stderr_tail.join().unwrap_or_default();

    let Ok(mut p) = progress.lock() else { return };
    if p.stopped {
        return;
    }
    if p.error.is_none() && p.text.trim().is_empty() {
        let last = stderr
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with("[opendesign-bridge]"))
            .last()
            .unwrap_or("");
        p.error = Some(match status {
            Ok(status) if !status.success() => {
                format!("{} が異常終了しました（{status}）。{last}", agent.label())
            }
            _ if !last.is_empty() => last.to_string(),
            _ => format!("{} から応答がありませんでした。", agent.label()),
        });
    }
    if let Some(error) = p.error.take() {
        p.error = Some(with_hint(agent, error));
    }
    p.thinking = false;
    p.done = true;
    p.finished_at = Some(Instant::now());
}

fn with_hint(agent: Agent, error: String) -> String {
    let lower = error.to_lowercase();
    let auth = ["auth", "token", "login", "log in", "credential", "invalid_grant", "401"]
        .iter()
        .any(|word| lower.contains(word));
    match (agent, auth) {
        (Agent::Pi, true) => format!(
            "{error}\npi のログインが切れているようです。別のモデルを選ぶか、ターミナルで `pi auth login <provider>` を実行してください。"
        ),
        (Agent::Claude, true) => format!("{error}\nターミナルで `claude` を起動して /login してください。"),
        _ => error,
    }
}

#[derive(Debug, PartialEq)]
enum Event {
    Text(String),
    Thinking,
    /// The whole answer at once, used only if no deltas arrived.
    Final(String),
    /// A complete message that supersedes the previous one (Codex sends
    /// whole messages, and the last is the answer).
    Replace(String),
    Error(String),
}

fn apply(p: &mut Progress, event: Event) {
    match event {
        Event::Text(text) => {
            p.thinking = false;
            p.text.push_str(&text);
        }
        Event::Replace(text) => {
            p.thinking = false;
            p.text = text;
        }
        Event::Thinking => p.thinking = p.text.is_empty(),
        Event::Final(text) => {
            if p.text.trim().is_empty() {
                p.text = text;
            }
        }
        Event::Error(error) => {
            p.error.get_or_insert(error);
        }
    }
}

/// `claude -p --output-format stream-json --include-partial-messages`.
fn parse_claude(line: &str) -> Vec<Event> {
    let Ok(v) = serde_json::from_str::<Value>(line) else { return Vec::new() };
    match v["type"].as_str() {
        Some("stream_event") => {
            let event = &v["event"];
            if event["type"] != "content_block_delta" {
                return Vec::new();
            }
            match event["delta"]["type"].as_str() {
                Some("text_delta") => event["delta"]["text"]
                    .as_str()
                    .map(|t| vec![Event::Text(t.to_string())])
                    .unwrap_or_default(),
                Some("thinking_delta") => vec![Event::Thinking],
                _ => Vec::new(),
            }
        }
        Some("result") => {
            let result = v["result"].as_str().unwrap_or("").to_string();
            let failed = v["is_error"].as_bool() == Some(true)
                || v["subtype"].as_str().is_some_and(|s| s != "success");
            if failed {
                let message = if result.is_empty() {
                    v["subtype"].as_str().unwrap_or("error").to_string()
                } else {
                    result
                };
                vec![Event::Error(message)]
            } else {
                vec![Event::Final(result)]
            }
        }
        _ => Vec::new(),
    }
}

/// `codex exec --json`: whole messages, no token deltas.
fn parse_codex(line: &str) -> Vec<Event> {
    let Ok(v) = serde_json::from_str::<Value>(line) else { return Vec::new() };
    let item = &v["item"];
    match v["type"].as_str() {
        Some("item.completed") if item["type"] == "agent_message" => item["text"]
            .as_str()
            .map(|t| vec![Event::Replace(t.to_string())])
            .unwrap_or_default(),
        Some("item.started" | "item.completed") if item["type"] == "reasoning" => vec![Event::Thinking],
        Some("turn.started") => vec![Event::Thinking],
        Some("turn.failed") => vec![Event::Error(
            v["error"]["message"].as_str().unwrap_or("Codex がエラーで終了しました。").to_string(),
        )],
        Some("error") => vec![Event::Error(v["message"].as_str().unwrap_or("Codex のエラー").to_string())],
        _ => Vec::new(),
    }
}

/// `pi -p --mode json`.
fn parse_pi(line: &str) -> Vec<Event> {
    let Ok(v) = serde_json::from_str::<Value>(line) else { return Vec::new() };
    match v["type"].as_str() {
        Some("message_update") => {
            let event = &v["assistantMessageEvent"];
            match event["type"].as_str() {
                Some("text_delta") => event["delta"]
                    .as_str()
                    .map(|t| vec![Event::Text(t.to_string())])
                    .unwrap_or_default(),
                Some("thinking_start" | "thinking_delta") => vec![Event::Thinking],
                _ => Vec::new(),
            }
        }
        Some("message_end") => {
            let message = &v["message"];
            if message["role"] != "assistant" {
                return Vec::new();
            }
            if matches!(message["stopReason"].as_str(), Some("error" | "aborted")) {
                let error = message["errorMessage"]
                    .as_str()
                    .map(str::to_string)
                    .or_else(|| {
                        message["diagnostics"]
                            .as_array()
                            .and_then(|d| d.iter().find_map(|d| d["error"]["message"].as_str()))
                            .map(str::to_string)
                    })
                    .unwrap_or_else(|| "pi がエラーで終了しました。".to_string());
                return vec![Event::Error(error)];
            }
            let text: String = message["content"]
                .as_array()
                .map(|parts| {
                    parts
                        .iter()
                        .filter(|p| p["type"] == "text")
                        .filter_map(|p| p["text"].as_str())
                        .collect()
                })
                .unwrap_or_default();
            if text.is_empty() {
                Vec::new()
            } else {
                vec![Event::Final(text)]
            }
        }
        _ => Vec::new(),
    }
}

/// Transcript lines in the note's own format, for when there is no note file.
pub fn lines_as_text(lines: &[TranscriptLine]) -> String {
    let mut out = String::from("## 文字起こし\n\n");
    for line in lines {
        out.push_str(&format!("**[{}] {}**: {}\n\n", note::clock(line.start_ms), line.speaker, line.text));
    }
    out
}

/// `--summarize <note.md> [claude|pi] [model] [effort]`: streams the summary
/// to stdout. Without an agent, uses the window's last picks.
pub fn cli(args: &[String]) -> i32 {
    let Some(path) = args.first() else {
        eprintln!("usage: meeting-scribe --summarize <note.md> [claude|pi] [model] [effort]");
        return 2;
    };
    let state = agent::load_state();
    let agent = match args.get(1) {
        Some(name) => match Agent::parse(name) {
            Some(agent) => agent,
            None => {
                eprintln!("unknown agent: {name}");
                return 2;
            }
        },
        None => state.summary_agent,
    };
    let mut choice = state.choice(agent).clone();
    if let Some(model) = args.get(2) {
        choice.model = if model == "-" { String::new() } else { model.clone() };
    }
    if let Some(effort) = args.get(3) {
        choice.effort = if effort == "-" { String::new() } else { effort.clone() };
    }
    let config = config::load_or_create().unwrap_or_default();
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) => {
            eprintln!("{path}: {error}");
            return 1;
        }
    };
    let job = match start(agent, &choice, &config, &text) {
        Ok(job) => job,
        Err(error) => {
            eprintln!("{error:#}");
            return 1;
        }
    };
    let mut shown = 0;
    let mut first_text = None;
    loop {
        std::thread::sleep(std::time::Duration::from_millis(100));
        let p = job.progress.lock().map(|p| p.clone()).unwrap_or_default();
        if p.text.len() > shown {
            first_text.get_or_insert_with(|| job.started.elapsed());
            print!("{}", &p.text[shown..]);
            let _ = std::io::stdout().flush();
            shown = p.text.len();
        }
        if p.done {
            println!();
            let secs = p.finished_at.map(|t| (t - job.started).as_secs_f32()).unwrap_or_default();
            eprintln!(
                "[{} model={:?} effort={:?} first_text={:.1}s total={:.1}s]",
                agent.label(),
                choice.model,
                choice.effort,
                first_text.map(|d| d.as_secs_f32()).unwrap_or(-1.0),
                secs
            );
            if let Some(error) = p.error {
                eprintln!("error: {error}");
                return 1;
            }
            return 0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claude_stream_yields_deltas_and_errors() {
        let delta = r#"{"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"来週の"}}}"#;
        assert_eq!(parse_claude(delta), vec![Event::Text("来週の".into())]);
        let ok = r#"{"type":"result","subtype":"success","is_error":false,"result":"全文"}"#;
        assert_eq!(parse_claude(ok), vec![Event::Final("全文".into())]);
        let err = r#"{"type":"result","subtype":"success","is_error":true,"result":"Not logged in"}"#;
        assert_eq!(parse_claude(err), vec![Event::Error("Not logged in".into())]);
        assert!(parse_claude(r#"{"type":"system","subtype":"init"}"#).is_empty());
    }

    #[test]
    fn pi_stream_yields_deltas_and_errors() {
        let delta = r#"{"type":"message_update","assistantMessageEvent":{"type":"text_delta","contentIndex":1,"delta":"定例"}}"#;
        assert_eq!(parse_pi(delta), vec![Event::Text("定例".into())]);
        let thinking = r#"{"type":"message_update","assistantMessageEvent":{"type":"thinking_delta","delta":"…"}}"#;
        assert_eq!(parse_pi(thinking), vec![Event::Thinking]);
        let err = r#"{"type":"message_end","message":{"role":"assistant","content":[],"stopReason":"error","diagnostics":[{"type":"provider_stream_failure","error":{"name":"CodexApiError","message":"Your authentication token has expired."}}]}}"#;
        assert_eq!(parse_pi(err), vec![Event::Error("Your authentication token has expired.".into())]);
        let user = r#"{"type":"message_end","message":{"role":"user","content":[{"type":"text","text":"x"}]}}"#;
        assert!(parse_pi(user).is_empty());
    }

    #[test]
    fn final_text_only_fills_an_empty_summary() {
        let mut p = Progress::default();
        apply(&mut p, Event::Thinking);
        assert!(p.thinking);
        apply(&mut p, Event::Text("要約".into()));
        apply(&mut p, Event::Final("別の全文".into()));
        assert_eq!(p.text, "要約");
        assert!(!p.thinking);
    }
}
