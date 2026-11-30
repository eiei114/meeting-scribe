//! Settings in `%LOCALAPPDATA%\meeting-scribe\config.toml`.
//!
//! The file is written with defaults on first launch and re-read at every
//! recording start, so edits apply without restarting the app.

use std::path::PathBuf;

use anyhow::Context as _;
use serde::{Deserialize, Serialize};

use crate::agent::Agent;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Folder that receives the Markdown notes.
    pub output_dir: PathBuf,
    /// whisper.cpp `whisper-cli.exe`.
    pub whisper_cli: PathBuf,
    /// ggml Whisper model.
    pub model: PathBuf,
    /// Silero VAD model. Skips silence and cuts hallucinations. Empty disables VAD.
    pub vad_model: PathBuf,
    /// Spoken language passed to whisper (`ja`, `en`, `auto`).
    pub language: String,
    /// Optional initial prompt. Empty by default: a Japanese prompt made
    /// whisper drop punctuation in testing.
    pub prompt: String,
    /// CPU threads for whisper-cli. The GPU does most of the work.
    pub threads: u32,
    /// Speaker label for the PC audio track (the other participants).
    pub system_label: String,
    /// Speaker label for the microphone track (you).
    pub mic_label: String,
    /// Keep the WAV files after a successful transcription.
    pub keep_audio: bool,
    /// While recording, transcribe and append to the note about this often
    /// (seconds, 10 or more). Cuts land on the quietest moment near the mark.
    pub live_interval_secs: u32,
    /// While recording, screenshot the app that is playing sound this often
    /// (seconds) into the recordings folder and link it from the note. A shot
    /// that looks like the previous one is skipped. 0 turns it off.
    pub screenshot_interval_secs: u32,
    /// Lines dropped when a whole segment is one of these (ignoring spaces and
    /// punctuation): Whisper's stock hallucinations on music or silence.
    pub drop_phrases: Vec<String>,
    /// Claude Code CLI for 要約. Empty: `claude` found on PATH.
    pub claude_cli: PathBuf,
    /// pi CLI for 要約. Empty: `pi` found on PATH.
    pub pi_cli: PathBuf,
    /// Codex CLI for 要約. Empty: `codex` found on PATH.
    pub codex_cli: PathBuf,
    /// Instructions sent ahead of the note when you press 要約.
    pub summary_prompt: String,
    /// Who translates English lines into Japanese while recording (日本語訳).
    /// It runs once per chunk, so keep it fast: `claude` or `pi`.
    pub translate_agent: Agent,
    /// `--model` for the translator. Empty: the agent's default.
    pub translate_model: String,
    /// `--effort` (Claude Code) or `--thinking` (pi). Empty: the agent's default.
    pub translate_effort: String,
}

pub const DEFAULT_SUMMARY_PROMPT: &str = "\
次は会議の Markdown メモです。「## メモ」は本人が手で書いたメモ、「## 文字起こし」は音声認識の書き起こしです。話者の「相手」は PC から聞こえた他の参加者（複数人のことがある）、「自分」はメモを書いた本人です。

ここまでの会話を、あとで読み返す人向けに日本語で要約してください。

- 音声認識なので聞き違いや誤字がある。文脈から読み替えてよいが、書かれていない事実は足さない
- 動画・BGM・会議後の雑談など、会議と関係のない音声は無視する
- 本人のメモに書かれたことは重視する
- 出力は Markdown のみ。前置きや締めの言葉は書かない

構成:

## 概要
2〜3文。

## 話題ごとの要点
話題ごとに「### 話題名」と箇条書き。発言者の名前が分かれば添える。

## 決まったこと

## ToDo
「- 担当: 内容（期限）」。担当や期限が分からなければ省く。

## 未決・確認事項

当てはまる内容がない見出しには「なし」と書く。";

pub fn data_dir() -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
        .join("meeting-scribe")
}

pub fn config_path() -> PathBuf {
    data_dir().join("config.toml")
}

/// `Documents\meeting-scribe`. Point it at a notes vault (e.g. an Obsidian
/// inbox) in 設定 to have the notes land there.
fn default_output_dir() -> PathBuf {
    std::env::var_os("USERPROFILE")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
        .join(r"Documents\meeting-scribe")
}

impl Default for Config {
    fn default() -> Self {
        let data = data_dir();
        Self {
            output_dir: default_output_dir(),
            whisper_cli: data.join(r"whisper\Release\whisper-cli.exe"),
            model: data.join(r"models\ggml-large-v3-turbo-q8_0.bin"),
            vad_model: data.join(r"models\ggml-silero-v6.2.0.bin"),
            language: "ja".into(),
            prompt: String::new(),
            threads: 4,
            system_label: "相手".into(),
            mic_label: "自分".into(),
            keep_audio: true,
            live_interval_secs: 30,
            screenshot_interval_secs: 60,
            drop_phrases: [
                "ご視聴ありがとうございました",
                "ご視聴ありがとうございます",
                "最後までご視聴いただきありがとうございました",
                "チャンネル登録よろしくお願いします",
                "チャンネル登録お願いします",
                "字幕視聴ありがとうございました",
                "音楽",
                "拍手",
            ]
            .into_iter()
            .map(String::from)
            .collect(),
            claude_cli: PathBuf::new(),
            pi_cli: PathBuf::new(),
            codex_cli: PathBuf::new(),
            summary_prompt: DEFAULT_SUMMARY_PROMPT.into(),
            translate_agent: Agent::Claude,
            translate_model: "haiku".into(),
            translate_effort: "low".into(),
        }
    }
}

const HEADER: &str = "\
# meeting-scribe settings. Saved changes apply from the next recording.
# Paths use single quotes so backslashes stay literal.
";

/// Reads the config, writing the defaults first if the file does not exist.
pub fn load_or_create() -> anyhow::Result<Config> {
    let path = config_path();
    match std::fs::read_to_string(&path) {
        Ok(text) => toml::from_str(&text)
            .with_context(|| format!("設定ファイルを読めません: {}", path.display())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let config = Config::default();
            save(&config)?;
            Ok(config)
        }
        Err(error) => Err(error).with_context(|| format!("{}", path.display())),
    }
}

/// Writes the whole config (設定's 保存). Comments other than the header
/// are not kept.
pub fn save(config: &Config) -> anyhow::Result<()> {
    let path = config_path();
    std::fs::create_dir_all(data_dir())?;
    let body = toml::to_string_pretty(config)?;
    std::fs::write(&path, format!("{HEADER}\n{body}"))
        .with_context(|| format!("設定ファイルに書き込めません: {}", path.display()))
}
