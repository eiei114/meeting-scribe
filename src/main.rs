//! meeting-scribe: one button to record PC audio (WASAPI loopback) and the
//! microphone, then transcribe both locally with whisper.cpp and save a
//! Markdown note.
//!
//! `meeting-scribe.exe` opens the window.
//! `meeting-scribe.exe --selftest <secs> [out_dir] [interval_secs]` records for
//! the given seconds without a window, runs the same pipeline and prints the
//! note path (used to verify capture end to end).
//! `meeting-scribe.exe --summarize <note.md> [claude|pi] [model] [effort]`
//! streams the same summary the 要約 button writes.
//! `meeting-scribe.exe --transcribe <file.wav> [ja|en|auto] [translate]` runs
//! whisper (and the 日本語訳 pass) on one file.
//! `meeting-scribe.exe --screenshot [out.jpg]` captures the app playing sound now.

#![cfg_attr(
    all(target_os = "windows", not(debug_assertions)),
    windows_subsystem = "windows"
)]

mod agent;
mod app;
mod config;
mod note;
mod pipeline;
mod recorder;
mod screens;
mod summary;
mod text_input;
mod transcribe;
mod translate;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some("--summarize") {
        std::process::exit(summary::cli(&args[2..]));
    }
    if args.get(1).map(String::as_str) == Some("--screenshot") {
        let out = args.get(2).map(std::path::PathBuf::from).unwrap_or_else(|| "screenshot.jpg".into());
        std::process::exit(match screens::capture_once(&out) {
            Ok(label) => {
                println!("{label} -> {}", out.display());
                0
            }
            Err(error) => {
                eprintln!("{error:#}");
                1
            }
        });
    }
    if args.get(1).map(String::as_str) == Some("--transcribe") {
        std::process::exit(translate::cli(&args[2..]));
    }
    if args.get(1).map(String::as_str) == Some("--selftest") {
        let secs: u64 = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(10);
        let out_dir = args.get(3).map(std::path::PathBuf::from);
        let interval = args.get(4).and_then(|s| s.parse().ok());
        std::process::exit(match pipeline::selftest(secs, out_dir, interval) {
            Ok(path) => {
                println!("{}", path.display());
                0
            }
            Err(error) => {
                eprintln!("selftest failed: {error:#}");
                1
            }
        });
    }
    // `meeting-scribe.exe <note.md>` (or a note dropped on the exe) opens that note.
    app::run(args.get(1).map(std::path::PathBuf::from).filter(|p| p.is_file()));
}
