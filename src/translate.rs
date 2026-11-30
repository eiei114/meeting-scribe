//! 日本語訳: English lines in the transcript, translated into Japanese.
//!
//! While recording, each chunk's English paragraphs go to the configured agent
//! (Claude Code `haiku` with effort `low` by default) in one numbered batch;
//! the reply is matched back by number. Japanese lines, and short English
//! scraps such as "OK", are left alone.

use std::collections::HashMap;
use std::time::Duration;

use crate::agent::Choice;
use crate::config::Config;
use crate::summary;

/// One line, so it survives being passed through `pi.cmd`.
const SYSTEM_PROMPT: &str = "あなたは会議の通訳です。英語の発言を自然な日本語に訳します。";

const INSTRUCTIONS: &str = "\
次は会議の音声認識の書き起こしです。番号付きの各行を、自然な日本語に訳してください。

- 行頭の番号を残し、1行に1つの訳だけを書く（例: 「3. 訳文」）
- 説明・前置き・原文は書かない
- 人名・製品名などの固有名詞は原語のまま
- 聞き違いと思われる語は文脈から補ってよい";

/// A chunk is about 30 seconds; a translator slower than this falls behind.
const TIMEOUT: Duration = Duration::from_secs(90);

/// Mostly Latin letters, and long enough to be worth a translation.
pub fn is_english(text: &str) -> bool {
    let letters: Vec<char> = text.chars().filter(|c| c.is_alphabetic()).collect();
    if letters.len() < 6 {
        return false;
    }
    let latin = letters.iter().filter(|c| c.is_ascii_alphabetic()).count();
    latin * 10 >= letters.len() * 8
}

/// Translates the English entries of `texts`. The result lines up with
/// `texts`; entries that are not English (or that the agent skipped) are None.
pub fn translate(config: &Config, texts: &[String]) -> anyhow::Result<Vec<Option<String>>> {
    let english: Vec<usize> = (0..texts.len()).filter(|&i| is_english(&texts[i])).collect();
    let mut out = vec![None; texts.len()];
    if english.is_empty() {
        return Ok(out);
    }
    let mut input = format!("{INSTRUCTIONS}\n\n");
    for (n, &i) in english.iter().enumerate() {
        input.push_str(&format!("{}. {}\n", n + 1, texts[i].replace('\n', " ")));
    }
    let choice = Choice { model: config.translate_model.clone(), effort: config.translate_effort.clone() };
    let reply = summary::run_blocking(config.translate_agent, &choice, config, SYSTEM_PROMPT, input, TIMEOUT)?;
    let numbered = parse_numbered(&reply);
    for (n, &i) in english.iter().enumerate() {
        out[i] = numbered.get(&(n + 1)).cloned();
    }
    Ok(out)
}

/// `3. 訳文` lines → {3: "訳文"}. Tolerates full-width dots and `3)`.
fn parse_numbered(reply: &str) -> HashMap<usize, String> {
    reply
        .lines()
        .filter_map(|line| {
            let line = line.trim();
            let digits: String = line.chars().take_while(|c| c.is_ascii_digit()).collect();
            let rest = line[digits.len()..].trim_start();
            let rest = rest.strip_prefix(['.', '．', ')', '）', ':', '：'])?.trim();
            let n = digits.parse().ok()?;
            (!rest.is_empty()).then(|| (n, rest.to_string()))
        })
        .collect()
}

/// `--transcribe <wav> [ja|en|auto] [translate]`: whisper on one file, then
/// (optionally) the translation pass, printed as the note would show it.
pub fn cli(args: &[String]) -> i32 {
    let Some(wav) = args.first() else {
        eprintln!("usage: meeting-scribe --transcribe <file.wav> [ja|en|auto] [translate]");
        return 2;
    };
    let mut config = crate::config::load_or_create().unwrap_or_default();
    if let Some(language) = args.get(1) {
        config.language = language.clone();
    }
    let started = std::time::Instant::now();
    let base = std::env::temp_dir().join(format!("meeting-scribe-transcribe-{}", std::process::id()));
    let segments = match crate::transcribe::run(&config, std::path::Path::new(wav), &base, &|_| {}) {
        Ok(segments) => segments,
        Err(error) => {
            eprintln!("{error:#}");
            return 1;
        }
    };
    let _ = std::fs::remove_file(base.with_extension("json"));
    eprintln!("[whisper -l {} {:.1}s]", config.language, started.elapsed().as_secs_f32());
    let texts: Vec<String> = segments.iter().map(|s| s.text.clone()).collect();
    let translations = if args.get(2).map(String::as_str) == Some("translate") {
        let started = std::time::Instant::now();
        match translate(&config, &texts) {
            Ok(t) => {
                eprintln!("[translate {:.1}s]", started.elapsed().as_secs_f32());
                t
            }
            Err(error) => {
                eprintln!("translate failed: {error:#}");
                return 1;
            }
        }
    } else {
        vec![None; texts.len()]
    };
    for (segment, translation) in segments.iter().zip(translations) {
        println!("[{}] {}", crate::note::clock(segment.start_ms), segment.text);
        if let Some(translation) = translation {
            println!("> 訳: {translation}");
        }
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tells_english_from_japanese() {
        assert!(is_english("Let's move the weekly sync to Wednesday."));
        assert!(is_english("Roblox の KPI は? No, the retention is low."));
        assert!(!is_english("KPI対応をしていました。"));
        assert!(!is_english("OK."));
        assert!(!is_english("今日はRobloxのアップデートです"));
    }

    #[test]
    fn reads_numbered_reply() {
        let reply = "1. 定例を水曜に移しましょう。\n\n2）資料は火曜までに出します。\n3. \n余計な行\n";
        let map = parse_numbered(reply);
        assert_eq!(map.get(&1).map(String::as_str), Some("定例を水曜に移しましょう。"));
        assert_eq!(map.get(&2).map(String::as_str), Some("資料は火曜までに出します。"));
        assert!(!map.contains_key(&3));
    }
}
