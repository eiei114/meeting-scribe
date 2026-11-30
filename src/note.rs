//! The Markdown note, written append-only.
//!
//! The app never rewrites the note: it creates it with a header, then only
//! appends transcript blocks and, at the end, a recording footer. Anything you
//! type into the note (in Obsidian or any editor) while it grows is kept.

use std::io::Write as _;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Local};

use crate::recorder::TrackKind;

#[derive(Clone, Debug)]
pub struct Segment {
    pub start_ms: i64,
    pub end_ms: i64,
    pub kind: TrackKind,
    pub speaker: String,
    pub text: String,
    /// 日本語訳 of an English paragraph, written under it as `> 訳: …`.
    pub translation: Option<String>,
}

/// Same speaker, gap under this, and the paragraph stays one block.
const MERGE_GAP_MS: i64 = 2_000;
const MERGE_MAX_CHARS: usize = 400;

/// Sorts by start time and joins consecutive lines from the same speaker.
pub fn merge(mut segments: Vec<Segment>) -> Vec<Segment> {
    segments.sort_by_key(|s| (s.start_ms, s.end_ms));
    let mut merged: Vec<Segment> = Vec::new();
    for segment in segments {
        if let Some(last) = merged.last_mut() {
            if last.kind == segment.kind
                && last.speaker == segment.speaker
                && segment.start_ms - last.end_ms <= MERGE_GAP_MS
                && last.text.chars().count() + segment.text.chars().count() <= MERGE_MAX_CHARS
            {
                if needs_space(&last.text, &segment.text) {
                    last.text.push(' ');
                }
                last.text.push_str(&segment.text);
                last.end_ms = last.end_ms.max(segment.end_ms);
                continue;
            }
        }
        merged.push(segment);
    }
    merged
}

/// Japanese runs together; Latin words need a space between them.
fn needs_space(left: &str, right: &str) -> bool {
    let l = left.chars().last();
    let r = right.chars().next();
    matches!((l, r), (Some(a), Some(b)) if a.is_ascii_alphanumeric() && b.is_ascii_alphanumeric())
        || matches!(l, Some('.' | ',' | '?' | '!'))
}

pub fn clock(ms: i64) -> String {
    let total = ms.max(0) / 1000;
    format!("{:02}:{:02}:{:02}", total / 3600, total / 60 % 60, total % 60)
}

fn human_duration(seconds: u64) -> String {
    let (h, m, s) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    if h > 0 {
        format!("{h}時間{m}分{s}秒")
    } else {
        format!("{m}分{s}秒")
    }
}

fn file_url(path: &Path) -> String {
    format!("file:///{}", path.display().to_string().replace('\\', "/").replace(' ', "%20"))
}

fn title(started_at: DateTime<Local>) -> String {
    format!("会議メモ {}", started_at.format("%Y-%m-%d %H:%M"))
}

/// Front matter, a free-form メモ section for you, and the transcript heading
/// the app appends under.
pub fn header(started_at: DateTime<Local>) -> String {
    let title = title(started_at);
    format!(
        "---\n\
         title: {title}\n\
         created: {created}\n\
         tags:\n  - type/transcript\n\
         source: meeting-scribe\n\
         ---\n\n\
         # {title}\n\n\
         ## メモ\n\n\
         \n\n\
         ## 文字起こし\n\n",
        created = started_at.format("%Y-%m-%dT%H:%M:%S%:z"),
    )
}

/// Marks a translation line under its paragraph.
const TRANSLATION_MARK: &str = "> 訳: ";

/// One chunk's (already merged) segments as paragraphs, each followed by its
/// translation when there is one.
pub fn transcript_block(segments: &[Segment]) -> String {
    let mut out = String::new();
    for segment in segments {
        out.push_str(&format!("**[{}] {}**: {}\n", clock(segment.start_ms), segment.speaker, segment.text));
        if let Some(translation) = &segment.translation {
            out.push_str(&format!("{TRANSLATION_MARK}{}\n", translation.replace('\n', " ")));
        }
        out.push('\n');
    }
    out
}

/// A memo typed into the window, as its own paragraph.
pub fn memo_block(at_ms: i64, text: &str) -> String {
    format!("**[{}] {MEMO}**: {}\n\n", clock(at_ms), text.replace('\n', " "))
}

/// A screenshot of the app playing sound: a label paragraph and the image,
/// linked from the recordings folder (kept outside the vault).
pub fn screen_block(at_ms: i64, label: &str, image: &Path) -> String {
    format!("**[{}] {SCREEN}**: {}\n![]({})\n\n", clock(at_ms), label.replace('\n', " "), file_url(image))
}

pub const MEMO: &str = "メモ";
pub const SCREEN: &str = "画面";

/// `file:///C:/a%20b/c.jpg` back to a path.
fn path_from_url(url: &str) -> Option<PathBuf> {
    let rest = url.strip_prefix("file:///")?;
    Some(PathBuf::from(rest.replace("%20", " ").replace('/', "\\")))
}

/// A paragraph read back from a note on disk.
#[derive(Clone, Debug, PartialEq)]
pub struct ParsedLine {
    pub start_ms: i64,
    pub speaker: String,
    pub text: String,
    pub translation: Option<String>,
    /// The screenshot under a 画面 paragraph.
    pub image: Option<PathBuf>,
}

/// Reads back the `**[HH:MM:SS] speaker**: text` lines (and the `> 訳: …` or
/// `![](file:///…)` line right under them) that this module writes, for a
/// note opened from disk.
pub fn parse_transcript(text: &str) -> Vec<ParsedLine> {
    let mut out: Vec<ParsedLine> = Vec::new();
    let mut after_paragraph = false;
    for line in text.lines() {
        if let Some(translation) = line.strip_prefix(TRANSLATION_MARK) {
            if let (true, Some(last)) = (after_paragraph, out.last_mut()) {
                last.translation = Some(translation.to_string());
            }
            after_paragraph = false;
            continue;
        }
        if let Some(url) = line.strip_prefix("![](").and_then(|rest| rest.strip_suffix(')')) {
            if let (true, Some(last)) = (after_paragraph, out.last_mut()) {
                last.image = path_from_url(url);
            }
            after_paragraph = false;
            continue;
        }
        after_paragraph = false;
        let Some(rest) = line.strip_prefix("**[") else { continue };
        let Some((time, rest)) = rest.split_once("] ") else { continue };
        let Some((speaker, body)) = rest.split_once("**: ") else { continue };
        let parts: Vec<Option<i64>> = time.split(':').map(|p| p.parse().ok()).collect();
        let [Some(h), Some(m), Some(s)] = parts[..] else { continue };
        out.push(ParsedLine {
            start_ms: (h * 3600 + m * 60 + s) * 1000,
            speaker: speaker.to_string(),
            text: body.to_string(),
            translation: None,
            image: None,
        });
        after_paragraph = true;
    }
    out
}

pub fn failure_block(name: &str, from_ms: i64, to_ms: i64, error: &str) -> String {
    let first_line = error.lines().next().unwrap_or(error);
    format!(
        "> [!warning] {name} {}〜{} の文字起こしに失敗しました\n> {first_line}\n\n",
        clock(from_ms),
        clock(to_ms)
    )
}

pub struct TrackLine {
    pub kind: TrackKind,
    pub device: String,
    pub path: PathBuf,
    pub seconds: f64,
}

pub fn footer(
    started_at: DateTime<Local>,
    ended_at: DateTime<Local>,
    tracks: &[TrackLine],
    keep_audio: bool,
    warnings: &[String],
    transcribed_anything: bool,
) -> String {
    let seconds = (ended_at - started_at).num_seconds().max(0) as u64;
    let mut out = String::new();
    if !transcribed_anything {
        out.push_str("（発話は検出されませんでした）\n\n");
    }
    out.push_str("## 録音\n\n");
    out.push_str(&format!(
        "{} 〜 {}（{}）\n\n",
        started_at.format("%H:%M"),
        ended_at.format("%H:%M"),
        human_duration(seconds)
    ));
    for track in tracks {
        let name = track.kind.display_name();
        let length = human_duration(track.seconds.round() as u64);
        if keep_audio {
            out.push_str(&format!(
                "- {name}（{}、{length}）: [{}]({})\n",
                track.device,
                track.path.file_name().unwrap_or_default().to_string_lossy(),
                file_url(&track.path)
            ));
        } else {
            out.push_str(&format!("- {name}（{}、{length}）: 音声は削除済み\n", track.device));
        }
    }
    if !warnings.is_empty() {
        out.push_str("\n> [!note] 注意\n");
        for warning in warnings {
            out.push_str(&format!("> - {warning}\n"));
        }
    }
    out
}

/// `meeting-2026-11-30-1000.md`, with `-2`, `-3`… if that name is taken.
pub fn unique_path(dir: &Path, started_at: DateTime<Local>) -> PathBuf {
    let stem = format!("meeting-{}", started_at.format("%Y-%m-%d-%H%M"));
    let mut path = dir.join(format!("{stem}.md"));
    let mut n = 2;
    while path.exists() {
        path = dir.join(format!("{stem}-{n}.md"));
        n += 1;
    }
    path
}

/// Appends `text` to the note. If the note is gone (moved or deleted while
/// recording), starts it again with the header so nothing is lost.
pub fn append(path: &Path, started_at: DateTime<Local>, text: &str) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let fresh = !path.exists();
    let mut file = std::fs::OpenOptions::new().create(true).append(true).open(path)?;
    if fresh {
        file.write_all(header(started_at).as_bytes())?;
    }
    if !text.is_empty() {
        // Start on a fresh paragraph even if the last thing in the file is
        // something you were typing without a trailing newline.
        let mut block = String::from(if fresh { "" } else { separator(path) });
        block.push_str(text);
        file.write_all(block.as_bytes())?;
    }
    file.flush()
}

/// What to put before an appended block so it starts a new paragraph.
fn separator(path: &Path) -> &'static str {
    use std::io::{Read as _, Seek as _, SeekFrom};
    let Ok(mut file) = std::fs::File::open(path) else { return "" };
    let Ok(len) = file.seek(SeekFrom::End(0)) else { return "" };
    if len == 0 {
        return "";
    }
    let take = len.min(2) as usize;
    let mut tail = [0u8; 2];
    if file.seek(SeekFrom::End(-(take as i64))).is_err() || file.read_exact(&mut tail[..take]).is_err() {
        return "\n\n";
    }
    let tail = &tail[..take];
    if tail.ends_with(b"\n\n") {
        ""
    } else if tail.ends_with(b"\n") {
        "\n"
    } else {
        "\n\n"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seg(start: i64, end: i64, who: &str, text: &str) -> Segment {
        let kind = if who == "自分" { TrackKind::Mic } else { TrackKind::System };
        Segment { start_ms: start, end_ms: end, kind, speaker: who.into(), text: text.into(), translation: None }
    }

    #[test]
    fn merges_same_speaker_and_keeps_order() {
        let merged = merge(vec![
            seg(5_000, 6_000, "自分", "はい。"),
            seg(0, 1_000, "相手", "始めます。"),
            seg(1_500, 3_000, "相手", "今日は二点です。"),
            seg(9_000, 10_000, "相手", "以上です。"),
        ]);
        let texts: Vec<_> = merged.iter().map(|s| (s.speaker.as_str(), s.text.as_str())).collect();
        assert_eq!(
            texts,
            vec![("相手", "始めます。今日は二点です。"), ("自分", "はい。"), ("相手", "以上です。")]
        );
    }

    #[test]
    fn clock_formats_hours() {
        assert_eq!(clock(3_723_000), "01:02:03");
    }

    #[test]
    fn parses_back_what_it_writes() {
        let mut english = seg(3_724_000, 3_725_000, "相手", "Let's move it to Wednesday.");
        english.translation = Some("水曜に移しましょう。".into());
        let block = transcript_block(&[seg(3_723_000, 3_724_000, "相手", "了解です。**強調**も残る"), english]);
        assert!(block.contains("Wednesday.\n> 訳: 水曜に移しましょう。\n\n"));
        let text = format!("## メモ\n\n- 手書き\n\n{block}> [!warning] 失敗\n");
        let parsed = parse_transcript(&text);
        assert_eq!(parsed.len(), 2);
        assert_eq!((parsed[0].start_ms, parsed[0].text.as_str()), (3_723_000, "了解です。**強調**も残る"));
        assert_eq!(parsed[0].translation, None);
        assert_eq!(parsed[1].translation.as_deref(), Some("水曜に移しましょう。"));
    }

    #[test]
    fn append_keeps_text_typed_into_the_note() {
        let dir = std::env::temp_dir().join(format!("meeting-scribe-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("note.md");
        let started = Local::now();
        append(&path, started, "").unwrap();
        append(&path, started, "**[00:00:01] 相手**: 一つ目\n\n").unwrap();
        // Someone types into the note between two appends, without a newline.
        let mut typed = std::fs::read_to_string(&path).unwrap();
        typed = typed.replace("## メモ\n\n", "## メモ\n\n- 自分のメモ\n");
        typed.push_str("ここに追記");
        std::fs::write(&path, &typed).unwrap();
        append(&path, started, "**[00:00:31] 相手**: 二つ目\n\n").unwrap();

        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("- 自分のメモ"));
        assert!(text.contains("一つ目\n\nここに追記\n\n**[00:00:31] 相手**: 二つ目"));
        assert_eq!(text.matches("## 文字起こし").count(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
