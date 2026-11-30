//! Runs whisper.cpp's `whisper-cli.exe` on one WAV and reads its JSON output.
//!
//! whisper-cli decodes any WAV rate itself (miniaudio), and with `--vad` it
//! maps segment times back onto the original timeline, so offsets line up
//! across the PC and microphone tracks.

use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Command, Stdio};

use anyhow::{bail, Context as _};
use serde::Deserialize;

use crate::config::Config;

#[derive(Clone, Debug)]
pub struct RawSegment {
    pub start_ms: i64,
    pub end_ms: i64,
    pub text: String,
}

#[derive(Deserialize)]
struct WhisperJson {
    transcription: Vec<WhisperSegment>,
}

#[derive(Deserialize)]
struct WhisperSegment {
    offsets: WhisperOffsets,
    text: String,
}

#[derive(Deserialize)]
struct WhisperOffsets {
    from: i64,
    to: i64,
}

/// Checks the configured tool paths before any work starts.
pub fn check_tools(config: &Config) -> anyhow::Result<()> {
    if !config.whisper_cli.is_file() {
        bail!("whisper-cli.exe がありません: {}", config.whisper_cli.display());
    }
    if !config.model.is_file() {
        bail!("Whisper モデルがありません: {}", config.model.display());
    }
    Ok(())
}

/// Transcribes `wav`, reporting whisper's own percentage through `progress`.
/// `out_base` gets `.json` appended by whisper-cli.
pub fn run(
    config: &Config,
    wav: &Path,
    out_base: &Path,
    progress: &dyn Fn(u32),
) -> anyhow::Result<Vec<RawSegment>> {
    check_tools(config)?;
    let mut command = Command::new(&config.whisper_cli);
    command
        .arg("-m")
        .arg(&config.model)
        .arg("-l")
        .arg(&config.language)
        .arg("-t")
        .arg(config.threads.max(1).to_string())
        .arg("-pp")
        .arg("-oj")
        .arg("-of")
        .arg(out_base);
    if !config.vad_model.as_os_str().is_empty() && config.vad_model.is_file() {
        command.arg("--vad").arg("-vm").arg(&config.vad_model);
    }
    if !config.prompt.trim().is_empty() {
        command.arg("--prompt").arg(&config.prompt);
    }
    command
        .arg("-f")
        .arg(wav)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    // The CUDA DLLs sit beside whisper-cli.exe; run from there.
    if let Some(dir) = config.whisper_cli.parent() {
        command.current_dir(dir);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }

    let mut child = command
        .spawn()
        .with_context(|| format!("whisper-cli を起動できません: {}", config.whisper_cli.display()))?;
    let mut tail: Vec<String> = Vec::new();
    if let Some(stderr) = child.stderr.take() {
        for line in BufReader::new(stderr).split(b'\n') {
            let Ok(line) = line else { break };
            let line = String::from_utf8_lossy(&line).trim().to_string();
            if let Some(percent) = parse_progress(&line) {
                progress(percent);
            }
            if !line.is_empty() {
                tail.push(line);
                if tail.len() > 12 {
                    tail.remove(0);
                }
            }
        }
    }
    let status = child.wait()?;
    if !status.success() {
        bail!("whisper-cli が失敗しました（{status}）:\n{}", tail.join("\n"));
    }

    let json_path = out_base.with_extension("json");
    let bytes = std::fs::read(&json_path)
        .with_context(|| format!("whisper の出力がありません: {}", json_path.display()))?;
    // whisper can split a multi-byte character across tokens; stay lenient.
    let text = String::from_utf8_lossy(&bytes);
    let parsed: WhisperJson = serde_json::from_str(&text).context("whisper の JSON を読めません")?;
    let dropped: Vec<String> = config.drop_phrases.iter().map(|p| normalize(p)).collect();
    Ok(parsed
        .transcription
        .into_iter()
        .map(|s| RawSegment {
            start_ms: s.offsets.from,
            end_ms: s.offsets.to,
            text: collapse_repeats(s.text.trim()),
        })
        .filter(|s| {
            let key = normalize(&s.text);
            !key.is_empty() && !dropped.contains(&key)
        })
        .collect())
}

/// Text without spaces, punctuation and brackets, for phrase matching.
fn normalize(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_whitespace() && !c.is_ascii_punctuation())
        .filter(|c| !"。、．，・！？「」『』（）［］【】〈〉《》♪〜…".contains(*c))
        .collect()
}

/// Whisper sometimes loops on music, silence or the wrong language:
/// "一つの話を聞いてみましょう。" fifteen times, or "そろそろそろ…" for a
/// whole line. Keeps one copy of a sentence repeated back to back, and at
/// most two of a short run (1–8 characters) repeated four or more times.
pub fn collapse_repeats(text: &str) -> String {
    // Sentences, each keeping its closing mark.
    let mut sentences: Vec<String> = Vec::new();
    let mut current = String::new();
    for ch in text.chars() {
        current.push(ch);
        if "。！？!?".contains(ch) || (ch == '.' && !current.ends_with("..")) {
            sentences.push(std::mem::take(&mut current));
        }
    }
    if !current.trim().is_empty() {
        sentences.push(current);
    }
    let mut kept: Vec<String> = Vec::new();
    for sentence in sentences {
        let same = kept.last().is_some_and(|last| last.trim() == sentence.trim());
        if !same {
            kept.push(sentence);
        }
    }
    let text: Vec<char> = kept.concat().chars().collect();

    let mut out: Vec<char> = Vec::with_capacity(text.len());
    let mut i = 0;
    'scan: while i < text.len() {
        for unit in 1..=8 {
            if i + unit * 4 > text.len() {
                break;
            }
            let pattern = &text[i..i + unit];
            let mut repeats = 1;
            while i + (repeats + 1) * unit <= text.len() && &text[i + repeats * unit..i + (repeats + 1) * unit] == pattern {
                repeats += 1;
            }
            if repeats >= 4 && !pattern.iter().all(|c| c.is_ascii_digit()) {
                out.extend_from_slice(pattern);
                out.extend_from_slice(pattern);
                i += repeats * unit;
                continue 'scan;
            }
        }
        out.push(text[i]);
        i += 1;
    }
    out.into_iter().collect::<String>().trim().to_string()
}

/// `whisper_print_progress_callback: progress =  42%` -> 42
fn parse_progress(line: &str) -> Option<u32> {
    let rest = line.split("progress =").nth(1)?;
    rest.trim().trim_end_matches('%').trim().parse().ok()
}

#[cfg(test)]
mod tests {
    use super::{collapse_repeats, normalize, parse_progress};

    #[test]
    fn collapses_whisper_loops() {
        assert_eq!(
            collapse_repeats("一つの話を聞いてみましょう。一つの話を聞いてみましょう。一つの話を聞いてみましょう。"),
            "一つの話を聞いてみましょう。"
        );
        assert_eq!(collapse_repeats("そろそろそろそろそろそろそろそろ"), "そろそろ");
        assert_eq!(collapse_repeats("1週間の1週間の1週間の1週間の1週間で"), "1週間の1週間の1週間で");
        // Ordinary text and short repeats stay as they are.
        assert_eq!(collapse_repeats("はいはいはい、了解です。"), "はいはいはい、了解です。");
        assert_eq!(collapse_repeats("Thanks. Thanks for joining."), "Thanks. Thanks for joining.");
        assert_eq!(collapse_repeats("2026年11月30日"), "2026年11月30日");
    }

    #[test]
    fn normalizes_phrases_for_matching() {
        assert_eq!(normalize(" ご視聴ありがとうございました。"), "ご視聴ありがとうございました");
        assert_eq!(normalize("(音楽)"), "音楽");
        assert_eq!(normalize("♪〜"), "");
        assert_eq!(normalize("ミーティング"), "ミーティング");
    }

    #[test]
    fn reads_progress_lines() {
        assert_eq!(parse_progress("whisper_print_progress_callback: progress =  42%"), Some(42));
        assert_eq!(parse_progress("whisper_print_progress_callback: progress = 100%"), Some(100));
        assert_eq!(parse_progress("main: processing"), None);
    }
}
