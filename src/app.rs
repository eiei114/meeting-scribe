//! The window, in three columns.
//!
//! Left: start/stop, clock, level meters (click the microphone to mute),
//! the language each side speaks, screenshots on/off, and the note.
//! Middle: the transcript as it is appended (with 日本語訳, memos and
//! screenshots), following along unless you have scrolled up, and a memo box.
//! Right: 要約. Pick an agent (Claude Code, Codex or pi), a model and an
//! effort, press 要約する, and the summary of the meeting so far streams in.
//!
//! Stopping returns the window at once; the rest of the take is transcribed
//! in the background (shown under the button) while you can already start
//! the next recording.

use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::{DateTime, Local};
use gpui::{
    div, img, point, prelude::*, px, relative, rgb, AnyElement, App, Bounds, ClipboardItem, Context, Div,
    ElementId, Entity, FontWeight, ObjectFit, PathPromptOptions, ScrollHandle, SharedString, Stateful,
    StyledImage, TitlebarOptions, Window, WindowBounds, WindowOptions,
};

use crate::agent::{self, Agent, Choice, Defaults, ModelOption, UiState};
use crate::config;
use crate::note;
use crate::pipeline::{
    self, Insert, LineKind, LiveSettings, Session, SharedLines, SharedSettings, SharedStatus, Status,
    TranscriptLine,
};
use crate::recorder::TrackKind;
use crate::summary;
use crate::text_input::{self, Submitted, TextInput};

const BG: u32 = 0x17181c;
const PANE: u32 = 0x1d1f24;
const BORDER: u32 = 0x2b2d34;
const PANEL: u32 = 0x25272e;
const PANEL_HOVER: u32 = 0x30333b;
const TAB_TRACK: u32 = 0x15161a;
const TEXT: u32 = 0xe9e9ec;
const SUBTLE: u32 = 0x9a9ca5;
const RED: u32 = 0xd93f45;
const RED_HOVER: u32 = 0xe8585d;
const STOP: u32 = 0x3d4049;
const STOP_HOVER: u32 = 0x4a4e59;
const BUSY: u32 = 0x2c2e35;
const AMBER: u32 = 0xf5a524;
const METER: u32 = 0x46a758;
const METER_TRACK: u32 = 0x2e3037;
const ERROR: u32 = 0xff8589;
/// Speaker colours: the other side vs. you.
const THEM: u32 = 0x6cb6ff;
const YOU: u32 = 0x7ad694;
/// The summary column.
const ACCENT: u32 = 0x7c6cf0;
const ACCENT_HOVER: u32 = 0x8f81f5;
const ACCENT_TEXT: u32 = 0xb9aefc;

const LEFT_WIDTH: f32 = 300.;

enum Phase {
    Idle,
    Recording { session: Box<Session>, since: Instant },
}

/// A stopped recording whose last stretch is still being transcribed.
struct Finishing {
    status: SharedStatus,
    note: Option<PathBuf>,
}

/// What an agent / model / effort picker edits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Target {
    /// The 要約 column (saved as soon as it changes).
    Summary,
    /// 設定 → 要約の既定 (saved with 保存).
    DefaultSummary,
    /// 設定 → 日本語訳の担当 (saved with 保存).
    Translate,
}

impl Target {
    fn key(self) -> &'static str {
        match self {
            Target::Summary => "summary",
            Target::DefaultSummary => "default-summary",
            Target::Translate => "translate",
        }
    }
}

/// Element id unique to one picker.
fn tid(target: Target, name: &str, ix: usize) -> ElementId {
    ElementId::NamedInteger(format!("{}-{name}", target.key()).into(), ix as u64)
}

/// The 設定 screen's working copy.
struct SettingsDraft {
    config: config::Config,
    ui: UiState,
    output_dir: Entity<TextInput>,
    system_label: Entity<TextInput>,
    mic_label: Entity<TextInput>,
    error: Option<String>,
}

enum Notice {
    Info(SharedString),
    Error(SharedString),
}

/// The 要約 column: the running (or last) job and what it has written.
struct SummaryPane {
    job: Option<summary::Job>,
    view: summary::Progress,
    at: Option<DateTime<Local>>,
    source: String,
    scroll: ScrollHandle,
    copied: bool,
}

impl SummaryPane {
    fn new() -> Self {
        Self {
            job: None,
            view: summary::Progress::default(),
            at: None,
            source: String::new(),
            scroll: ScrollHandle::new(),
            copied: false,
        }
    }

    fn running(&self) -> bool {
        self.job.as_ref().is_some_and(|job| job.is_running())
    }

    fn clear(&mut self) {
        self.job = None;
        self.view = summary::Progress::default();
        self.at = None;
        self.copied = false;
    }
}

struct ScribeView {
    phase: Phase,
    /// Stopped takes still being finished in the background.
    finishing: Vec<Finishing>,
    notice: Option<Notice>,
    note: Option<PathBuf>,
    devices: Vec<(TrackKind, String)>,
    meter_system: f32,
    meter_mic: f32,
    mic_muted: bool,
    elapsed: Duration,
    interval_secs: u32,
    status: SharedStatus,
    /// The session's growing transcript, and our copy of it.
    source_lines: SharedLines,
    lines: Vec<TranscriptLine>,
    scroll: ScrollHandle,
    memo: Entity<TextInput>,
    ticking: bool,
    /// Agent, model and effort picks, saved in `ui-state.json`.
    ui: UiState,
    claude_defaults: Defaults,
    codex_defaults: Defaults,
    pi_defaults: Defaults,
    claude_models: Vec<ModelOption>,
    codex_models: Vec<ModelOption>,
    /// pi's own list (cached, then refreshed at launch).
    pi_listed: Vec<ModelOption>,
    pi_loading: bool,
    pi_error: Option<String>,
    summary: SummaryPane,
    /// Which picker's model menu is open, and its provider tab (None follows
    /// the current model).
    menu: Option<Target>,
    menu_group: Option<String>,
    /// The 設定 screen, while open: an editable copy saved with 保存.
    settings: Option<SettingsDraft>,
    /// Languages, 日本語訳 and screenshots, shared with the recording so a
    /// change applies from the next chunk.
    live: SharedSettings,
}

/// Peak (0..1) to meter fill on a -60..0 dBFS scale.
fn meter_value(peak: f32) -> f32 {
    if peak <= 1e-6 {
        return 0.0;
    }
    ((20.0 * peak.log10() + 60.0) / 60.0).clamp(0.0, 1.0)
}

/// Rise instantly, fall slowly, like a VU meter.
fn smooth(current: f32, target: f32) -> f32 {
    if target >= current {
        target
    } else {
        (current - 0.035).max(target)
    }
}

fn clock(elapsed: Duration) -> String {
    let s = elapsed.as_secs();
    format!("{:02}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
}

fn file_name(path: &std::path::Path) -> String {
    path.file_name().unwrap_or_default().to_string_lossy().to_string()
}

fn at_bottom(scroll: &ScrollHandle) -> bool {
    -scroll.offset().y >= scroll.max_offset().y - px(24.)
}

fn memo_line(at_ms: i64, text: String) -> TranscriptLine {
    TranscriptLine {
        start_ms: at_ms,
        kind: LineKind::Memo,
        speaker: note::MEMO.into(),
        text,
        translation: None,
        image: None,
    }
}

impl ScribeView {
    fn new(cx: &mut Context<Self>) -> Self {
        // Write the default config on first launch so 設定 has a file to open.
        let (notice, interval_secs) = match config::load_or_create() {
            Ok(config) => (None, config.live_interval_secs.max(10)),
            Err(e) => (Some(Notice::Error(format!("{e:#}").into())), 30),
        };
        let memo = cx.new(|cx| TextInput::new("メモを書いて Enter（いまの時刻で残ります）", cx));
        cx.subscribe(&memo, |this: &mut Self, _, event: &Submitted, cx| this.add_memo(event.0.clone(), cx))
            .detach();
        let claude_defaults = agent::claude_defaults();
        let codex_defaults = agent::codex_defaults();
        Self {
            phase: Phase::Idle,
            finishing: Vec::new(),
            notice,
            note: None,
            devices: Vec::new(),
            meter_system: 0.0,
            meter_mic: 0.0,
            mic_muted: false,
            elapsed: Duration::ZERO,
            interval_secs,
            status: SharedStatus::default(),
            source_lines: SharedLines::default(),
            lines: Vec::new(),
            scroll: ScrollHandle::new(),
            memo,
            ticking: false,
            ui: agent::load_state(),
            claude_models: agent::claude_models(&claude_defaults),
            codex_models: agent::codex_models(&codex_defaults),
            claude_defaults,
            codex_defaults,
            pi_defaults: agent::pi_defaults(),
            pi_listed: agent::cached_pi_models(),
            pi_loading: false,
            pi_error: None,
            summary: SummaryPane::new(),
            menu: None,
            menu_group: None,
            settings: None,
            live: SharedSettings::new(Mutex::new(LiveSettings::load(
                &config::load_or_create().unwrap_or_default(),
            ))),
        }
    }

    fn recording(&self) -> bool {
        matches!(self.phase, Phase::Recording { .. })
    }

    /// Recording, or a stopped take still being finished: closing now would
    /// lose audio or leave the note without its end.
    fn is_busy(&self) -> bool {
        self.recording() || !self.finishing.is_empty()
    }

    fn status(&self) -> Status {
        self.status.lock().map(|s| s.clone()).unwrap_or_default()
    }

    /// Copies lines the session added since the last look. Keeps the list
    /// pinned to the bottom only if it already was, so rereading is not
    /// interrupted.
    fn sync_lines(&mut self) {
        let fresh: Vec<TranscriptLine> = match self.source_lines.lock() {
            Ok(source) if source.len() > self.lines.len() => source[self.lines.len()..].to_vec(),
            _ => return,
        };
        let follow = at_bottom(&self.scroll);
        self.lines.extend(fresh);
        if follow {
            self.scroll.scroll_to_bottom();
        }
    }

    /// Copies what the summary job has written, following the end the same way.
    fn sync_summary(&mut self) {
        let Some(job) = &self.summary.job else { return };
        let fresh = match job.progress.lock() {
            Ok(p) => {
                let view = &self.summary.view;
                if p.text.len() == view.text.len()
                    && p.done == view.done
                    && p.thinking == view.thinking
                    && p.error == view.error
                {
                    return;
                }
                p.clone()
            }
            Err(_) => return,
        };
        let grew = fresh.text.len() > self.summary.view.text.len();
        let follow = at_bottom(&self.summary.scroll);
        self.summary.view = fresh;
        if grew && follow {
            self.summary.scroll.scroll_to_bottom();
        }
    }

    fn toggle(&mut self, cx: &mut Context<Self>) {
        match self.phase {
            Phase::Idle => self.start(cx),
            Phase::Recording { .. } => self.stop(cx),
        }
    }

    fn start(&mut self, cx: &mut Context<Self>) {
        self.notice = None;
        // A broken config must not cost the meeting: record with defaults and say so.
        let config = match config::load_or_create() {
            Ok(config) => config,
            Err(error) => {
                self.notice = Some(Notice::Error(
                    format!("{error:#}\n既定の設定で録音します。").into(),
                ));
                config::Config::default()
            }
        };
        match pipeline::begin(config, self.live.clone()) {
            Ok(session) => {
                session.levels.mic_muted.store(self.mic_muted, Ordering::Relaxed);
                self.devices = session.devices.clone();
                self.status = session.status.clone();
                self.source_lines = session.lines.clone();
                self.lines.clear();
                self.scroll.set_offset(point(px(0.), px(0.)));
                self.interval_secs = session.interval_secs;
                self.note = self.status().note;
                self.elapsed = Duration::ZERO;
                self.summary.clear();
                self.phase = Phase::Recording { session: Box::new(session), since: Instant::now() };
                self.start_ticker(cx);
            }
            Err(error) => self.notice = Some(Notice::Error(format!("{error:#}").into())),
        }
        cx.notify();
    }

    /// Hands the take to a background task and frees the window at once.
    fn stop(&mut self, cx: &mut Context<Self>) {
        let Phase::Recording { session, .. } = std::mem::replace(&mut self.phase, Phase::Idle) else {
            return;
        };
        let status = session.status.clone();
        self.finishing.push(Finishing { status: status.clone(), note: self.note.clone() });
        self.notice = None;
        cx.spawn(async move |this, cx| {
            let result = cx.background_spawn(async move { pipeline::finish(*session) }).await;
            this.update(cx, |this, cx| {
                this.finishing.retain(|f| !Arc::ptr_eq(&f.status, &status));
                this.sync_lines();
                this.notice = Some(match result {
                    Ok(outcome) => {
                        let mut text = format!("保存しました: {}", file_name(&outcome.note));
                        for warning in &outcome.warnings {
                            text.push_str(&format!("\n・{warning}"));
                        }
                        Notice::Info(text.into())
                    }
                    Err(error) => Notice::Error(format!("{error:#}").into()),
                });
                cx.notify();
            })
            .ok();
        })
        .detach();
        self.start_ticker(cx);
        cx.notify();
    }

    fn toggle_mute(&mut self, cx: &mut Context<Self>) {
        self.mic_muted = !self.mic_muted;
        if let Phase::Recording { session, .. } = &self.phase {
            session.levels.mic_muted.store(self.mic_muted, Ordering::Relaxed);
        }
        cx.notify();
    }

    /// A memo from the box under the transcript. While recording it is placed
    /// in the note by time (with the chunk that covers it); otherwise it goes
    /// at the end of the open note.
    fn add_memo(&mut self, text: String, cx: &mut Context<Self>) {
        let text = text.trim().to_string();
        if text.is_empty() {
            return;
        }
        match &self.phase {
            Phase::Recording { session, .. } => {
                let at = session.position_ms();
                if let Ok(mut inserts) = session.inserts.lock() {
                    inserts.push(Insert { at_ms: at, markdown: note::memo_block(at, &text) });
                }
                if let Ok(mut lines) = session.lines.lock() {
                    lines.push(memo_line(at, text));
                }
            }
            Phase::Idle => {
                let Some(path) = self.note.clone() else {
                    self.notice = Some(Notice::Error("メモは、録音中か、メモを開いているときに書けます。".into()));
                    cx.notify();
                    return;
                };
                let at = self.lines.iter().map(|l| l.start_ms).max().unwrap_or(0);
                if let Err(error) = note::append(&path, Local::now(), &note::memo_block(at, &text)) {
                    self.notice = Some(Notice::Error(format!("メモに書き込めません: {error}").into()));
                    cx.notify();
                    return;
                }
                if let Ok(mut lines) = self.source_lines.lock() {
                    lines.push(memo_line(at, text));
                }
            }
        }
        self.sync_lines();
        self.scroll.scroll_to_bottom();
        cx.notify();
    }

    /// Repaints meters, clock, transcript and summary while any of them moves.
    fn start_ticker(&mut self, cx: &mut Context<Self>) {
        if self.ticking {
            return;
        }
        self.ticking = true;
        cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(Duration::from_millis(66)).await;
            let alive = this.update(cx, |this, cx| this.tick(cx)).unwrap_or(false);
            if !alive {
                break;
            }
        })
        .detach();
    }

    fn tick(&mut self, cx: &mut Context<Self>) -> bool {
        self.sync_lines();
        self.sync_summary();
        match &self.phase {
            Phase::Recording { session, since } => {
                self.meter_system = smooth(self.meter_system, meter_value(session.levels.system.take()));
                self.meter_mic = smooth(self.meter_mic, meter_value(session.levels.mic.take()));
                self.elapsed = since.elapsed();
            }
            Phase::Idle => {
                self.meter_system = 0.0;
                self.meter_mic = 0.0;
            }
        }
        cx.notify();
        let alive = self.recording() || !self.finishing.is_empty() || self.summary.running();
        if !alive {
            self.ticking = false;
        }
        alive
    }

    // ---- summary -------------------------------------------------------

    /// Loads pi's model list in the background (it takes several seconds).
    fn refresh_pi_models(&mut self, cx: &mut Context<Self>) {
        if self.pi_loading {
            return;
        }
        self.pi_loading = true;
        self.pi_error = None;
        let config = config::load_or_create().unwrap_or_default();
        cx.spawn(async move |this, cx| {
            let result = cx.background_spawn(async move { agent::load_pi_models(&config) }).await;
            this.update(cx, |this, cx| {
                this.pi_loading = false;
                match result {
                    Ok(models) => this.pi_listed = models,
                    Err(error) => this.pi_error = Some(format!("{error:#}")),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn models(&self, agent: Agent) -> Vec<ModelOption> {
        match agent {
            Agent::Claude => self.claude_models.clone(),
            Agent::Codex => self.codex_models.clone(),
            Agent::Pi => agent::pi_models(&self.pi_defaults, &self.pi_listed),
        }
    }

    fn defaults(&self, agent: Agent) -> &Defaults {
        match agent {
            Agent::Claude => &self.claude_defaults,
            Agent::Codex => &self.codex_defaults,
            Agent::Pi => &self.pi_defaults,
        }
    }

    /// The note as it is now (your メモ plus the transcript so far), or the
    /// transcript lines when there is no note file to read.
    fn summary_input(&self) -> Option<(String, String)> {
        if let Some(path) = &self.note {
            if let Ok(text) = std::fs::read_to_string(path) {
                return Some((text, file_name(path)));
            }
        }
        (!self.lines.is_empty())
            .then(|| (summary::lines_as_text(&self.lines), format!("書き起こし {} 件", self.lines.len())))
    }

    fn toggle_summary(&mut self, cx: &mut Context<Self>) {
        if let Some(job) = &self.summary.job {
            if job.is_running() {
                job.stop();
                self.sync_summary();
                cx.notify();
                return;
            }
        }
        let Some((input, source)) = self.summary_input() else { return };
        let config = config::load_or_create().unwrap_or_default();
        let agent = self.ui.summary_agent;
        let choice = self.ui.choice(agent).clone();
        self.summary.clear();
        self.menu = None;
        self.summary.at = Some(Local::now());
        self.summary.source = source;
        self.summary.scroll.set_offset(point(px(0.), px(0.)));
        match summary::start(agent, &choice, &config, &input) {
            Ok(job) => {
                self.summary.job = Some(job);
                self.start_ticker(cx);
            }
            Err(error) => {
                self.summary.view = summary::Progress {
                    error: Some(format!("{error:#}")),
                    done: true,
                    ..Default::default()
                };
            }
        }
        cx.notify();
    }

    fn copy_summary(&mut self, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(self.summary.view.text.clone()));
        self.summary.copied = true;
        cx.notify();
    }

    /// Opens an existing note: its transcript fills the middle column and it
    /// becomes what 要約する reads.
    fn pick_note(&mut self, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("要約するメモを選ぶ".into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = paths.await else { return };
            let Some(path) = paths.into_iter().next() else { return };
            this.update(cx, |this, cx| {
                this.open_note(path);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn open_note(&mut self, path: PathBuf) {
        if self.recording() {
            return;
        }
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) => {
                self.notice = Some(Notice::Error(format!("{}: {error}", path.display()).into()));
                return;
            }
        };
        let mic = config::load_or_create().map(|c| c.mic_label).unwrap_or_else(|_| "自分".into());
        let lines: Vec<TranscriptLine> = note::parse_transcript(&text)
            .into_iter()
            .map(|line| {
                let kind = if line.speaker == mic {
                    LineKind::Speech(TrackKind::Mic)
                } else if line.speaker == note::MEMO {
                    LineKind::Memo
                } else if line.speaker == note::SCREEN {
                    LineKind::Screen
                } else {
                    LineKind::Speech(TrackKind::System)
                };
                TranscriptLine {
                    start_ms: line.start_ms,
                    kind,
                    speaker: line.speaker,
                    text: line.text,
                    translation: line.translation,
                    image: line.image,
                }
            })
            .collect();
        self.notice = Some(Notice::Info(
            format!("{} を開きました（書き起こし {} 件）", file_name(&path), lines.len()).into(),
        ));
        self.source_lines = Arc::new(Mutex::new(lines.clone()));
        self.lines = lines;
        self.scroll.set_offset(point(px(0.), px(0.)));
        self.devices.clear();
        self.elapsed = Duration::ZERO;
        self.note = Some(path);
        self.summary.clear();
    }

    // ---- left column ---------------------------------------------------

    fn device_of(&self, kind: TrackKind) -> Option<&str> {
        self.devices.iter().find(|(k, _)| *k == kind).map(|(_, name)| name.as_str())
    }

    fn controls(&self, live: &Status, cx: &mut Context<Self>) -> impl IntoElement {
        let (status, dot) = match self.phase {
            Phase::Idle => ("待機中", SUBTLE),
            Phase::Recording { .. } => ("録音中", RED),
        };
        let stage = match self.phase {
            Phase::Recording { .. } => {
                let every = format!("{}秒ごとに書き出し中", self.interval_secs);
                if !live.stage.is_empty() {
                    format!("{every}（{}）", live.stage)
                } else if let Some(at) = live.updated_at {
                    format!("{every}（最終 {}）", at.format("%H:%M:%S"))
                } else {
                    every
                }
            }
            Phase::Idle => "ボタンを押すと PC の音とマイクを録音します".into(),
        };

        let (label, bg, hover) = match self.phase {
            Phase::Idle => ("●  録音開始", RED, RED_HOVER),
            Phase::Recording { .. } => ("■  停止", STOP, STOP_HOVER),
        };
        let button = div()
            .id("main-button")
            .w_full()
            .py_3()
            .rounded_lg()
            .flex()
            .justify_center()
            .items_center()
            .bg(rgb(bg))
            .text_color(rgb(0xffffff))
            .font_weight(FontWeight::SEMIBOLD)
            .child(label)
            .cursor_pointer()
            .hover(move |s| s.bg(rgb(hover)))
            .on_click(cx.listener(|this, _, _, cx| this.toggle(cx)));

        let live_error = match (&self.phase, &live.error) {
            (Phase::Recording { .. }, Some(error)) => Some(div().text_xs().text_color(rgb(ERROR)).child(error.clone())),
            _ => None,
        };

        // Stopped takes still being transcribed in the background.
        let finishing = self.finishing.iter().map(|f| {
            let s = f.status.lock().map(|s| s.clone()).unwrap_or_default();
            let name = f.note.as_deref().map(file_name).unwrap_or_default();
            let progress = s.percent.map(|p| format!(" {p}%")).unwrap_or_default();
            div()
                .flex()
                .items_center()
                .gap_2()
                .text_xs()
                .text_color(rgb(AMBER))
                .child(div().size(px(6.)).flex_none().rounded_full().bg(rgb(AMBER)))
                .child(div().min_w_0().child(format!("前の録音を仕上げ中{progress}（{name}）")))
        });

        let notice = self.notice.as_ref().map(|notice| {
            let (text, color) = match notice {
                Notice::Info(text) => (text.clone(), SUBTLE),
                Notice::Error(text) => (text.clone(), ERROR),
            };
            div().text_xs().text_color(rgb(color)).child(text)
        });

        let note_row = self.note.clone().map(|path| {
            let name = file_name(&path);
            let open_path = path.clone();
            let reveal_path = path.clone();
            div()
                .flex()
                .items_center()
                .gap_2()
                .text_xs()
                .child(div().flex_1().overflow_hidden().text_color(rgb(SUBTLE)).child(name))
                .child(small_button("open-note", "開く").on_click(move |_, _, cx| cx.open_with_system(&open_path)))
                .child(small_button("reveal-note", "フォルダ").on_click(move |_, _, cx| cx.reveal_path(&reveal_path)))
        });

        let settings = self.live_settings();
        div()
            .w(px(LEFT_WIDTH))
            .flex_none()
            .h_full()
            .flex()
            .flex_col()
            .gap_3()
            .p_5()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().size(px(10.)).rounded_full().bg(rgb(dot)))
                    .child(div().font_weight(FontWeight::SEMIBOLD).child(status))
                    .child(div().flex_1())
                    .child(
                        small_button("settings", if self.settings.is_some() { "設定を閉じる" } else { "設定" })
                            .on_click(cx.listener(|this, _, _, cx| this.toggle_settings(cx))),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(div().text_3xl().font_weight(FontWeight::SEMIBOLD).child(clock(self.elapsed)))
                    .child(div().text_xs().text_color(rgb(SUBTLE)).child(stage)),
            )
            .child(meter("相手（PC の音）", self.device_of(TrackKind::System), self.meter_system))
            .child(self.mic_meter(cx))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(self.language_row("相手の言語", TrackKind::System, &settings.language_them, cx))
                    .child(self.language_row("自分の言語", TrackKind::Mic, &settings.language_me, cx))
                    .child(self.screenshot_row(settings.screenshots, cx)),
            )
            .child(button)
            .children(finishing)
            .children(live_error)
            .children(notice)
            .child(div().flex_1())
            .children(note_row)
    }

    /// The microphone meter, with a mute switch: muted takes record silence.
    fn mic_meter(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = self.mic_muted;
        let switch = div()
            .id("mute")
            .flex_none()
            .px_2()
            .py(px(2.))
            .rounded_md()
            .text_xs()
            .cursor_pointer()
            .bg(rgb(if muted { RED } else { PANEL }))
            .text_color(rgb(if muted { 0xffffff } else { SUBTLE }))
            .hover(move |s| s.bg(rgb(if muted { RED_HOVER } else { PANEL_HOVER })))
            .child(if muted { "ミュート中" } else { "ミュート" })
            .on_click(cx.listener(|this, _, _, cx| this.toggle_mute(cx)));
        let device = if muted { "録音していません".to_string() } else { self.device_of(TrackKind::Mic).unwrap_or("").to_string() };
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .text_xs()
                    .child(div().flex_none().text_color(rgb(TEXT)).child("自分（マイク）"))
                    .child(div().flex_1().min_w_0().truncate().text_color(rgb(if muted { ERROR } else { SUBTLE })).child(device))
                    .child(switch),
            )
            .child(
                div()
                    .h(px(8.))
                    .w_full()
                    .rounded_full()
                    .bg(rgb(METER_TRACK))
                    .child(div().h_full().w(relative(if muted { 0.0 } else { self.meter_mic })).rounded_full().bg(rgb(METER))),
            )
    }

    /// whisper's language for one side: 日本語 / 英語 / 自動. Applies from the next chunk.
    fn language_row(&self, label: &'static str, kind: TrackKind, current: &str, cx: &mut Context<Self>) -> impl IntoElement {
        let name = match kind {
            TrackKind::System => "lang-them",
            TrackKind::Mic => "lang-me",
        };
        div()
            .flex()
            .items_center()
            .gap_2()
            .child(div().text_xs().text_color(rgb(TEXT)).child(label))
            .child(div().flex_1())
            .child(tab_track().children([("ja", "日本語"), ("en", "英語"), ("auto", "自動")].iter().enumerate().map(
                |(ix, (value, label))| {
                    let selected = current == *value;
                    let tab = tab((name, ix).into(), (*label).into(), selected, true);
                    if selected {
                        tab
                    } else {
                        tab.on_click(cx.listener(move |this, _, _, cx| this.set_language(kind, value, cx)))
                    }
                },
            )))
    }

    fn screenshot_row(&self, on: bool, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .items_center()
            .gap_2()
            .child(div().text_xs().text_color(rgb(TEXT)).child("音源の画面を撮る"))
            .child(div().flex_1())
            .child(tab_track().children([(false, "オフ"), (true, "オン")].map(|(value, label)| {
                let selected = value == on;
                let tab = tab(("screens", value as usize).into(), label.into(), selected, true);
                if selected {
                    tab
                } else {
                    tab.on_click(cx.listener(move |this, _, _, cx| this.set_screenshots(value, cx)))
                }
            })))
    }

    // ---- middle column -------------------------------------------------

    fn transcript(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let waiting = match self.phase {
            Phase::Recording { .. } => Some(format!("{}秒ごとに、ここへ書き起こしが追加されます…", self.interval_secs)),
            Phase::Idle if !self.finishing.is_empty() => Some("残りを文字起こししています…".into()),
            Phase::Idle => None,
        };
        let empty = self.lines.is_empty().then(|| {
            div().text_sm().text_color(rgb(SUBTLE)).child(match self.phase {
                Phase::Idle => "録音を始めると、ここに書き起こしが流れます。".to_string(),
                _ => "まだ発話はありません。".to_string(),
            })
        });

        let body = div()
            .id("transcript")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .px_5()
            .pb_4()
            .flex()
            .flex_col()
            .gap_3()
            .children(empty)
            .children(self.lines.iter().enumerate().map(|(ix, line)| transcript_entry(ix, line)))
            .children(
                waiting
                    .filter(|_| !self.lines.is_empty())
                    .map(|text| div().text_xs().text_color(rgb(SUBTLE)).child(text)),
            );

        div()
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .flex_col()
            .bg(rgb(PANE))
            .border_l_1()
            .border_color(rgb(BORDER))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_5()
                    .pt_5()
                    .pb_3()
                    .child(div().font_weight(FontWeight::SEMIBOLD).child("文字起こし"))
                    .child(div().text_xs().text_color(rgb(SUBTLE)).child(format!("{} 件", self.lines.len())))
                    .child(div().flex_1())
                    .child(div().text_xs().text_color(rgb(SUBTLE)).child("英語の日本語訳"))
                    .child(self.translate_tabs(cx)),
            )
            .child(body)
            .child(div().px_5().pt_2().pb_4().border_t_1().border_color(rgb(BORDER)).child(self.memo.clone()))
    }

    fn live_settings(&self) -> LiveSettings {
        self.live.lock().map(|s| s.clone()).unwrap_or_else(|_| LiveSettings {
            language_them: "ja".into(),
            language_me: "ja".into(),
            translate: false,
            screenshots: false,
        })
    }

    fn set_language(&mut self, kind: TrackKind, language: &str, cx: &mut Context<Self>) {
        if let Ok(mut live) = self.live.lock() {
            match kind {
                TrackKind::System => live.language_them = language.to_string(),
                TrackKind::Mic => live.language_me = language.to_string(),
            }
        }
        match kind {
            TrackKind::System => self.ui.language_them = language.to_string(),
            TrackKind::Mic => self.ui.language_me = language.to_string(),
        }
        agent::save_state(&self.ui);
        cx.notify();
    }

    fn set_translate(&mut self, on: bool, cx: &mut Context<Self>) {
        if let Ok(mut live) = self.live.lock() {
            live.translate = on;
        }
        self.ui.translate = on;
        agent::save_state(&self.ui);
        cx.notify();
    }

    fn set_screenshots(&mut self, on: bool, cx: &mut Context<Self>) {
        if let Ok(mut live) = self.live.lock() {
            live.screenshots = on;
        }
        self.ui.screenshots = on;
        agent::save_state(&self.ui);
        cx.notify();
    }

    fn translate_tabs(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let on = self.live_settings().translate;
        tab_track().children([(false, "オフ"), (true, "オン")].map(|(value, label)| {
            let selected = value == on;
            let tab = tab(("translate", value as usize).into(), label.into(), selected, true);
            if selected {
                tab
            } else {
                tab.on_click(cx.listener(move |this, _, _, cx| this.set_translate(value, cx)))
            }
        }))
    }

    // ---- agent / model / effort pickers --------------------------------

    /// The agent and model/effort a picker shows.
    fn pick(&self, target: Target) -> (Agent, Choice) {
        match (target, &self.settings) {
            (Target::Summary, _) => (self.ui.summary_agent, self.ui.choice(self.ui.summary_agent).clone()),
            (Target::DefaultSummary, Some(draft)) => {
                (draft.ui.summary_agent, draft.ui.choice(draft.ui.summary_agent).clone())
            }
            (Target::Translate, Some(draft)) => (
                draft.config.translate_agent,
                Choice { model: draft.config.translate_model.clone(), effort: draft.config.translate_effort.clone() },
            ),
            (_, None) => (Agent::Claude, Choice::default()),
        }
    }

    fn current_model(&self, target: Target) -> ModelOption {
        let (agent, choice) = self.pick(target);
        self.models(agent).into_iter().find(|m| m.id == choice.model).unwrap_or_else(|| ModelOption {
            id: choice.model.clone(),
            label: choice.model.clone(),
            group: String::new(),
            effort: true,
            needs_login: false,
            efforts: Vec::new(),
        })
    }

    fn set_agent(&mut self, target: Target, agent: Agent, cx: &mut Context<Self>) {
        match target {
            Target::Summary => {
                if self.summary.running() {
                    return;
                }
                self.ui.summary_agent = agent;
                agent::save_state(&self.ui);
            }
            Target::DefaultSummary => {
                if let Some(draft) = &mut self.settings {
                    draft.ui.summary_agent = agent;
                }
            }
            Target::Translate => {
                if let Some(draft) = &mut self.settings {
                    if draft.config.translate_agent != agent {
                        draft.config.translate_agent = agent;
                        // Model names differ per agent; start from a quick pick,
                        // since translation runs every chunk.
                        let (model, effort) = match agent {
                            Agent::Claude => ("haiku", "low"),
                            Agent::Codex => ("", "low"),
                            Agent::Pi => ("", ""),
                        };
                        draft.config.translate_model = model.into();
                        draft.config.translate_effort = effort.into();
                    }
                }
            }
        }
        self.menu = None;
        cx.notify();
    }

    fn set_model(&mut self, target: Target, id: String, cx: &mut Context<Self>) {
        match target {
            Target::Summary => {
                let agent = self.ui.summary_agent;
                self.ui.choice_mut(agent).model = id;
                agent::save_state(&self.ui);
            }
            Target::DefaultSummary => {
                if let Some(draft) = &mut self.settings {
                    let agent = draft.ui.summary_agent;
                    draft.ui.choice_mut(agent).model = id;
                }
            }
            Target::Translate => {
                if let Some(draft) = &mut self.settings {
                    draft.config.translate_model = id;
                }
            }
        }
        self.menu = None;
        cx.notify();
    }

    fn set_effort(&mut self, target: Target, effort: String, cx: &mut Context<Self>) {
        match target {
            Target::Summary => {
                let agent = self.ui.summary_agent;
                self.ui.choice_mut(agent).effort = effort;
                agent::save_state(&self.ui);
            }
            Target::DefaultSummary => {
                if let Some(draft) = &mut self.settings {
                    let agent = draft.ui.summary_agent;
                    draft.ui.choice_mut(agent).effort = effort;
                }
            }
            Target::Translate => {
                if let Some(draft) = &mut self.settings {
                    draft.config.translate_effort = effort;
                }
            }
        }
        cx.notify();
    }

    fn agent_tabs(&self, target: Target, enabled: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let (current, _) = self.pick(target);
        tab_track().children(Agent::ALL.iter().enumerate().map(|(ix, &agent)| {
            let selected = agent == current;
            let tab = tab(tid(target, "agent", ix), agent.label().into(), selected, enabled);
            if selected || !enabled {
                tab
            } else {
                tab.on_click(cx.listener(move |this, _, _, cx| this.set_agent(target, agent, cx)))
            }
        }))
    }

    fn effort_tabs(&self, target: Target, model: &ModelOption, enabled: bool, cx: &mut Context<Self>) -> AnyElement {
        if !model.effort {
            return div()
                .text_xs()
                .text_color(rgb(SUBTLE))
                .child("このモデルは effort を選べません")
                .into_any_element();
        }
        let (agent, choice) = self.pick(target);
        let default = &self.defaults(agent).effort;
        let default_label = if default.is_empty() { "既定".to_string() } else { format!("既定（{default}）") };
        // A model that lists its own levels (Codex) gets exactly those.
        let levels: Vec<String> = if model.efforts.is_empty() {
            agent.effort_levels().iter().map(|level| level.to_string()).collect()
        } else {
            model.efforts.clone()
        };
        let options = std::iter::once((String::new(), default_label))
            .chain(levels.into_iter().map(|level| (level.clone(), level)));
        div()
            .flex()
            .items_center()
            .gap_2()
            .child(div().text_xs().text_color(rgb(SUBTLE)).child("effort"))
            .child(tab_track().children(options.enumerate().map(|(ix, (value, label))| {
                let selected = value == choice.effort;
                let tab = tab(tid(target, "effort", ix), label.into(), selected, enabled);
                if selected || !enabled {
                    tab
                } else {
                    tab.on_click(cx.listener(move |this, _, _, cx| this.set_effort(target, value.clone(), cx)))
                }
            })))
            .into_any_element()
    }

    fn model_button(&self, target: Target, model: &ModelOption, enabled: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let (agent, _) = self.pick(target);
        let open = self.menu == Some(target);
        let mut button = div()
            .id(tid(target, "model-button", 0))
            .flex()
            .items_center()
            .gap_2()
            .max_w(px(260.))
            .px_2()
            .py_1()
            .rounded_md()
            .bg(rgb(if open { PANEL_HOVER } else { PANEL }))
            .text_xs()
            .child(div().flex_none().text_color(rgb(SUBTLE)).child("モデル"))
            // pi's menu groups models under provider tabs; the button needs both.
            .child(div().min_w_0().truncate().child(if agent == Agent::Pi && !model.id.is_empty() {
                model.id.clone()
            } else {
                model.label.clone()
            }))
            .child(div().flex_none().text_size(px(9.)).text_color(rgb(SUBTLE)).child("▼"));
        if enabled {
            button = button.cursor_pointer().hover(|s| s.bg(rgb(PANEL_HOVER))).on_click(cx.listener(move |this, _, _, cx| {
                this.menu = if this.menu == Some(target) { None } else { Some(target) };
                this.menu_group = None;
                cx.notify();
            }));
        }
        button
    }

    fn model_menu(&self, target: Target, cx: &mut Context<Self>) -> impl IntoElement {
        let (agent, choice) = self.pick(target);
        let models = self.models(agent);
        let chosen = choice.model;

        // pi lists well over a hundred models: one tab per provider, and only
        // that provider's models below it.
        let mut groups: Vec<(String, bool)> = Vec::new();
        for model in &models {
            if !groups.iter().any(|(group, _)| group == &model.group) {
                groups.push((model.group.clone(), model.needs_login));
            }
        }
        let tabbed = groups.len() > 2;
        let active = self
            .menu_group
            .clone()
            .filter(|group| groups.iter().any(|(g, _)| g == group))
            .or_else(|| models.iter().find(|m| m.id == chosen).map(|m| m.group.clone()))
            .or_else(|| groups.first().map(|(g, _)| g.clone()))
            .unwrap_or_default();
        let group_tabs = tabbed.then(|| {
            div().px_3().pt_2().child(tab_track().children(groups.iter().enumerate().map(|(ix, (group, _))| {
                let selected = *group == active;
                let tab = tab(tid(target, "group", ix), group.clone().into(), selected, true);
                if selected {
                    tab
                } else {
                    let group = group.clone();
                    tab.on_click(cx.listener(move |this, _, _, cx| {
                        this.menu_group = Some(group.clone());
                        cx.notify();
                    }))
                }
            })))
        });

        let mut list = div().id(tid(target, "model-menu", 0)).max_h(px(300.)).overflow_y_scroll().flex().flex_col().pb_1();
        let mut group: Option<String> = None;
        for (ix, model) in models.into_iter().enumerate() {
            if tabbed && model.group != active {
                continue;
            }
            if group.as_deref() != Some(model.group.as_str()) {
                let mut title = model.group.clone();
                if model.needs_login {
                    title.push_str("（ログイン切れ）");
                }
                list = list.child(div().px_3().pt_2().pb_1().text_xs().text_color(rgb(SUBTLE)).child(title));
                group = Some(model.group.clone());
            }
            let selected = model.id == chosen;
            let id = model.id.clone();
            list = list.child(
                div()
                    .id(tid(target, "model", ix))
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_3()
                    .py_1()
                    .cursor_pointer()
                    .hover(|s| s.bg(rgb(PANEL_HOVER)))
                    .child(
                        div()
                            .w(px(10.))
                            .flex_none()
                            .text_xs()
                            .text_color(rgb(ACCENT_TEXT))
                            .child(if selected { "●" } else { "" }),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_sm()
                            .text_color(rgb(if model.needs_login { SUBTLE } else { TEXT }))
                            .child(model.label),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| this.set_model(target, id.clone(), cx))),
            );
        }

        let header = match agent {
            Agent::Claude => div()
                .px_3()
                .pt_2()
                .text_xs()
                .text_color(rgb(SUBTLE))
                .child("別名（opus など）は常にその系列の最新モデルを指します")
                .into_any_element(),
            Agent::Codex => div()
                .px_3()
                .pt_2()
                .text_xs()
                .text_color(rgb(SUBTLE))
                .child(format!("Codex のモデル {} 件（Codex が保存した一覧から）", self.codex_models.len().saturating_sub(1)))
                .into_any_element(),
            Agent::Pi => {
                let state = if self.pi_loading {
                    "読み込み中…".to_string()
                } else if let Some(error) = &self.pi_error {
                    error.clone()
                } else {
                    format!("pi で使えるモデル {} 件", self.pi_listed.len())
                };
                let mut row = div().flex().items_center().gap_2().px_3().pt_2().text_xs().child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_color(rgb(if self.pi_error.is_some() { ERROR } else { SUBTLE }))
                        .child(state),
                );
                if !self.pi_loading {
                    row = row.child(
                        div()
                            .id(tid(target, "reload-models", 0))
                            .px_2()
                            .py_1()
                            .rounded_md()
                            .bg(rgb(PANEL_HOVER))
                            .cursor_pointer()
                            .child("再読み込み")
                            .on_click(cx.listener(|this, _, _, cx| this.refresh_pi_models(cx))),
                    );
                }
                row.into_any_element()
            }
        };

        div()
            .flex()
            .flex_col()
            .rounded_lg()
            .border_1()
            .border_color(rgb(BORDER))
            .bg(rgb(PANEL))
            .child(header)
            .children(group_tabs)
            .child(list)
    }

    /// Model and effort on one row, with the model menu under it when open.
    fn model_and_effort(&self, target: Target, enabled: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let model = self.current_model(target);
        div()
            .w_full()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_x_3()
                    .gap_y_2()
                    .child(self.model_button(target, &model, enabled, cx))
                    .child(self.effort_tabs(target, &model, enabled, cx)),
            )
            .children((self.menu == Some(target)).then(|| self.model_menu(target, cx)))
    }

    // ---- 設定 ------------------------------------------------------------

    fn toggle_settings(&mut self, cx: &mut Context<Self>) {
        if self.settings.is_some() {
            self.settings = None;
            self.menu = None;
            cx.notify();
            return;
        }
        let config = match config::load_or_create() {
            Ok(config) => config,
            Err(error) => {
                self.notice = Some(Notice::Error(format!("{error:#}\n既定値から始めます。").into()));
                config::Config::default()
            }
        };
        let output_dir =
            cx.new(|cx| TextInput::with_text("メモを保存するフォルダ", config.output_dir.display().to_string(), cx));
        let system_label = cx.new(|cx| TextInput::with_text("相手", config.system_label.clone(), cx));
        let mic_label = cx.new(|cx| TextInput::with_text("自分", config.mic_label.clone(), cx));
        self.settings = Some(SettingsDraft { config, ui: self.ui.clone(), output_dir, system_label, mic_label, error: None });
        self.menu = None;
        cx.notify();
    }

    fn save_settings(&mut self, cx: &mut Context<Self>) {
        let Some(mut draft) = self.settings.take() else { return };
        let dir = draft.output_dir.read(cx).text().trim().to_string();
        let system = draft.system_label.read(cx).text().trim().to_string();
        let mic = draft.mic_label.read(cx).text().trim().to_string();
        let result = if dir.is_empty() {
            Err("メモの保存先を入れてください。".to_string())
        } else {
            draft.config.output_dir = PathBuf::from(&dir);
            if !system.is_empty() {
                draft.config.system_label = system;
            }
            if !mic.is_empty() {
                draft.config.mic_label = mic;
            }
            std::fs::create_dir_all(&draft.config.output_dir)
                .map_err(|error| format!("保存先を作れません: {dir}（{error}）"))
                .and_then(|_| config::save(&draft.config).map_err(|error| format!("{error:#}")))
        };
        match result {
            Ok(()) => {
                self.ui = draft.ui;
                agent::save_state(&self.ui);
                if !self.recording() {
                    self.interval_secs = draft.config.live_interval_secs.max(10);
                }
                self.menu = None;
                self.notice = Some(Notice::Info("設定を保存しました。次の録音から使われます。".into()));
            }
            Err(error) => {
                draft.error = Some(error);
                self.settings = Some(draft);
            }
        }
        cx.notify();
    }

    fn pick_output_dir(&mut self, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("メモの保存先".into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = paths.await else { return };
            let Some(path) = paths.into_iter().next() else { return };
            this.update(cx, |this, cx| {
                if let Some(draft) = &this.settings {
                    draft.output_dir.update(cx, |input, cx| input.set_text(path.display().to_string(), cx));
                }
            })
            .ok();
        })
        .detach();
    }

    fn update_draft(&mut self, cx: &mut Context<Self>, change: impl FnOnce(&mut config::Config)) {
        if let Some(draft) = &mut self.settings {
            change(&mut draft.config);
        }
        cx.notify();
    }

    /// A row of tabs over `options` for one numeric/boolean setting.
    fn choice_tabs<T: PartialEq + Copy + 'static>(
        &self,
        name: &'static str,
        current: T,
        options: &[(T, &'static str)],
        apply: fn(&mut config::Config, T),
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        tab_track().children(options.iter().enumerate().map(|(ix, &(value, label))| {
            let selected = value == current;
            let tab = tab((name, ix).into(), label.into(), selected, true);
            if selected {
                tab
            } else {
                tab.on_click(cx.listener(move |this, _, _, cx| this.update_draft(cx, |config| apply(config, value))))
            }
        }))
    }

    fn settings_pane(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(draft) = &self.settings else { return div().into_any_element() };
        let config = &draft.config;

        let row = |label: &'static str, control: AnyElement| {
            div()
                .flex()
                .items_start()
                .gap_3()
                .child(div().w(px(170.)).flex_none().pt(px(6.)).text_sm().child(label))
                // A row, so tab tracks keep their own width instead of stretching.
                .child(div().flex_1().min_w_0().flex().items_center().child(control))
        };
        let section = |title: &'static str, note: &'static str| {
            div()
                .flex()
                .flex_col()
                .gap_1()
                .pt_4()
                .pb_1()
                .border_b_1()
                .border_color(rgb(BORDER))
                .child(div().text_base().font_weight(FontWeight::SEMIBOLD).text_color(rgb(ACCENT_TEXT)).child(title))
                .children((!note.is_empty()).then(|| div().text_xs().text_color(rgb(SUBTLE)).child(note)))
        };

        let output = div()
            .w_full()
            .flex()
            .items_center()
            .gap_2()
            .child(div().flex_1().min_w_0().child(draft.output_dir.clone()))
            .child(small_button("pick-output", "フォルダを選ぶ").on_click(cx.listener(|this, _, _, cx| this.pick_output_dir(cx))))
            .into_any_element();
        let keep = self
            .choice_tabs("keep-audio", config.keep_audio, &[(true, "残す"), (false, "消す")], |c, v| c.keep_audio = v, cx)
            .into_any_element();
        let interval = self
            .choice_tabs(
                "interval",
                config.live_interval_secs,
                &[(15, "15秒"), (30, "30秒"), (60, "1分"), (120, "2分")],
                |c, v| c.live_interval_secs = v,
                cx,
            )
            .into_any_element();
        let shots = self
            .choice_tabs(
                "shot-interval",
                config.screenshot_interval_secs,
                &[(30, "30秒"), (60, "1分"), (120, "2分"), (300, "5分")],
                |c, v| c.screenshot_interval_secs = v,
                cx,
            )
            .into_any_element();
        let labels = div()
            .flex()
            .items_center()
            .gap_2()
            .child(div().text_xs().text_color(rgb(THEM)).child("相手"))
            .child(div().w(px(120.)).child(draft.system_label.clone()))
            .child(div().text_xs().text_color(rgb(YOU)).child("自分"))
            .child(div().w(px(120.)).child(draft.mic_label.clone()))
            .into_any_element();

        let body = div()
            .id("settings-body")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .px_5()
            .pb_5()
            .flex()
            .flex_col()
            .gap_3()
            .child(section("保存", ""))
            .child(row("メモの保存先", output))
            .child(row("録音データ（WAV・画面）", keep))
            .child(section("書き起こし", "相手と自分の言語、日本語訳と画面撮影のオン／オフは、それぞれの列で切り替えます。"))
            .child(row("書き出しの間隔", interval))
            .child(row("音源の画面を撮る間隔", shots))
            .child(row("話者の名前", labels))
            .child(section("要約の既定", "要約の列で選ぶものと同じです。ここで決めたものが、次からずっと使われます。"))
            .child(row("エージェント", self.agent_tabs(Target::DefaultSummary, true, cx).into_any_element()))
            .child(row("モデルと effort", self.model_and_effort(Target::DefaultSummary, true, cx).into_any_element()))
            .child(section("日本語訳の担当", "区切りごと（既定30秒）に呼ぶので、速いモデルと低い effort がおすすめです。"))
            .child(row("エージェント", self.agent_tabs(Target::Translate, true, cx).into_any_element()))
            .child(row("モデルと effort", self.model_and_effort(Target::Translate, true, cx).into_any_element()))
            .child(section("その他", "要約の指示文、空耳として捨てる語、CLI や whisper の場所は設定ファイルで変えられます。"))
            .child(row(
                "設定ファイル",
                small_button("open-config", "config.toml を開く")
                    .on_click(|_, _, cx| cx.open_with_system(&config::config_path()))
                    .into_any_element(),
            ));

        let footer = div()
            .flex()
            .items_center()
            .gap_3()
            .px_5()
            .py_3()
            .border_t_1()
            .border_color(rgb(BORDER))
            .children(draft.error.clone().map(|error| div().flex_1().text_xs().text_color(rgb(ERROR)).child(error)))
            .child(div().flex_1())
            .child(small_button("cancel-settings", "閉じる").on_click(cx.listener(|this, _, _, cx| this.toggle_settings(cx))))
            .child(
                div()
                    .id("save-settings")
                    .px_4()
                    .py_2()
                    .rounded_lg()
                    .bg(rgb(ACCENT))
                    .hover(|s| s.bg(rgb(ACCENT_HOVER)))
                    .cursor_pointer()
                    .text_color(rgb(0xffffff))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("保存")
                    .on_click(cx.listener(|this, _, _, cx| this.save_settings(cx))),
            );

        div()
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .flex_col()
            .bg(rgb(PANE))
            .border_l_1()
            .border_color(rgb(BORDER))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_5()
                    .pt_5()
                    .pb_2()
                    .child(div().text_lg().font_weight(FontWeight::SEMIBOLD).child("設定"))
                    .child(div().text_xs().text_color(rgb(SUBTLE)).child("保存すると次の録音から使われます")),
            )
            .child(body)
            .child(footer)
            .into_any_element()
    }

    // ---- right column --------------------------------------------------

    fn summary_status(&self) -> Option<(String, u32)> {
        let view = &self.summary.view;
        if let Some(job) = &self.summary.job {
            let label = job_label(job);
            if !view.done {
                let secs = job.started.elapsed().as_secs();
                let doing = if view.thinking && view.text.is_empty() { "考え中" } else { "要約中" };
                return Some((format!("{label} で{doing}… {secs}秒"), SUBTLE));
            }
            let secs = view.finished_at.map(|t| (t - job.started).as_secs()).unwrap_or(0);
            if view.stopped {
                return Some((format!("途中で止めました（{secs}秒）"), SUBTLE));
            }
            if view.error.is_none() {
                let at = self.summary.at.map(|t| t.format("%H:%M").to_string()).unwrap_or_default();
                return Some((
                    format!("{at} 時点の要約 · {} · {label} · {secs}秒", self.summary.source),
                    SUBTLE,
                ));
            }
        }
        None
    }

    fn summary_pane(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let running = self.summary.running();
        let agent = self.ui.summary_agent;
        let model = self.current_model(Target::Summary);
        let has_source = self.note.is_some() || !self.lines.is_empty();

        let header = div()
            .flex()
            .items_center()
            .gap_2()
            .px_5()
            .pt_5()
            .pb_3()
            .child(div().font_weight(FontWeight::SEMIBOLD).child("要約"))
            .child(div().flex_1())
            .child(self.agent_tabs(Target::Summary, !running, cx));

        let settings = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_x_3()
            .gap_y_2()
            .px_5()
            .pb_3()
            .child(self.model_button(Target::Summary, &model, !running, cx))
            .child(self.effort_tabs(Target::Summary, &model, !running, cx));

        let (label, bg, hover, color) = if running {
            ("■  止める", STOP, STOP_HOVER, 0xffffff)
        } else if has_source {
            ("要約する", ACCENT, ACCENT_HOVER, 0xffffff)
        } else {
            ("要約する", BUSY, BUSY, SUBTLE)
        };
        let mut primary = div()
            .id("summarize")
            .px_4()
            .py_2()
            .rounded_lg()
            .bg(rgb(bg))
            .text_color(rgb(color))
            .font_weight(FontWeight::SEMIBOLD)
            .child(label);
        if running || has_source {
            primary = primary
                .cursor_pointer()
                .hover(move |s| s.bg(rgb(hover)))
                .on_click(cx.listener(|this, _, _, cx| this.toggle_summary(cx)));
        }
        let copy = (!running && !self.summary.view.text.is_empty()).then(|| {
            small_button("copy-summary", if self.summary.copied { "コピーしました" } else { "コピー" })
                .on_click(cx.listener(|this, _, _, cx| this.copy_summary(cx)))
        });
        let pick = (!running && !self.is_busy()).then(|| {
            small_button("pick-note", "メモを選ぶ").on_click(cx.listener(|this, _, _, cx| this.pick_note(cx)))
        });
        let actions = div()
            .flex()
            .items_center()
            .gap_2()
            .px_5()
            .pb_2()
            .child(primary)
            .children(copy)
            .child(div().flex_1())
            .children(pick);

        let status = self
            .summary_status()
            .map(|(text, color)| div().px_5().pb_3().text_xs().text_color(rgb(color)).child(text));

        let menu = (self.menu == Some(Target::Summary)).then(|| div().mx_5().mb_3().child(self.model_menu(Target::Summary, cx)));

        let view = &self.summary.view;
        let mut body = div()
            .id("summary")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&self.summary.scroll)
            .px_5()
            .pb_5()
            .flex()
            .flex_col()
            .gap_1();
        if let Some(error) = &view.error {
            body = body.child(
                div()
                    .p_3()
                    .mb_2()
                    .rounded_lg()
                    .border_1()
                    .border_color(rgb(0x5a2a2e))
                    .bg(rgb(0x2a1d20))
                    .text_xs()
                    .text_color(rgb(ERROR))
                    .child(error.clone()),
            );
        }
        if view.text.is_empty() && view.error.is_none() {
            let hint = if running {
                format!("{} に送りました。少し待つと、ここに要約が流れます。", agent.label())
            } else if has_source {
                format!(
                    "「要約する」を押すと、ここまでの会話（メモと書き起こし）を {} が要約します。\n押したときだけ、メモの中身をこのエージェントに送ります。",
                    agent.label()
                )
            } else {
                "録音を始めるか、「メモを選ぶ」で要約するメモを開いてください。".to_string()
            };
            body = body.child(div().text_sm().text_color(rgb(SUBTLE)).child(hint));
        }
        body = body.children(markdown(&view.text));
        if running && !view.text.is_empty() {
            body = body.child(div().pt_1().text_xs().text_color(rgb(ACCENT_TEXT)).child("書いています…"));
        }

        div()
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .flex_col()
            .bg(rgb(PANE))
            .border_l_1()
            .border_color(rgb(BORDER))
            .child(header)
            .child(settings)
            .child(actions)
            .children(status)
            .children(menu)
            .child(body)
    }
}

fn job_label(job: &summary::Job) -> String {
    let mut parts = vec![job.agent.label().to_string()];
    if !job.choice.model.is_empty() {
        parts.push(job.choice.model.clone());
    }
    if !job.choice.effort.is_empty() {
        parts.push(job.choice.effort.clone());
    }
    parts.join(" / ")
}

fn transcript_entry(ix: usize, line: &TranscriptLine) -> impl IntoElement {
    let (color, text_color) = match line.kind {
        LineKind::Speech(TrackKind::System) => (THEM, TEXT),
        LineKind::Speech(TrackKind::Mic) => (YOU, TEXT),
        LineKind::Memo => (AMBER, TEXT),
        LineKind::Screen => (ACCENT_TEXT, SUBTLE),
        LineKind::Warning => (ERROR, ERROR),
    };
    // A screenshot shows as a thumbnail; click to open it full size.
    let shot = line.image.clone().filter(|path| path.is_file()).map(|path| {
        let open = path.clone();
        div()
            .id(("shot", ix))
            .w_full()
            .h(px(180.))
            .rounded_md()
            .overflow_hidden()
            .bg(rgb(TAB_TRACK))
            .cursor_pointer()
            .child(img(path).size_full().object_fit(ObjectFit::Contain))
            .on_click(move |_, _, cx| cx.open_with_system(&open))
    });
    div()
        .flex()
        .flex_col()
        .gap_1()
        .when(line.kind == LineKind::Memo, |memo| {
            memo.pl_2().border_l_2().border_color(rgb(AMBER))
        })
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .text_xs()
                .child(div().text_color(rgb(SUBTLE)).child(note::clock(line.start_ms)))
                .child(
                    div()
                        .text_color(rgb(color))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(line.speaker.clone()),
                ),
        )
        .child(div().text_sm().text_color(rgb(text_color)).child(line.text.clone()))
        .children(line.translation.clone().map(|translation| {
            div()
                .flex()
                .gap_2()
                .pl_2()
                .border_l_2()
                .border_color(rgb(ACCENT))
                .text_sm()
                .child(div().flex_none().text_xs().text_color(rgb(ACCENT_TEXT)).child("訳"))
                .child(div().flex_1().min_w_0().text_color(rgb(0xc9cad3)).child(translation))
        }))
        .children(shot)
}

/// Drops the inline marks GPUI would show literally.
fn inline(text: &str) -> String {
    text.replace("**", "").replace("__", "").replace('`', "")
}

/// `- item`, `* item`, `・item` → item.
fn bullet(line: &str) -> Option<&str> {
    ["- ", "* ", "+ ", "・", "• "].iter().find_map(|mark| line.strip_prefix(mark))
}

/// `12. item` → ("12.", item).
fn numbered(line: &str) -> Option<(&str, &str)> {
    let (number, rest) = line.split_once(". ")?;
    (!number.is_empty() && number.chars().all(|c| c.is_ascii_digit())).then(|| (&line[..number.len() + 1], rest))
}

/// Just enough Markdown for a summary: headings, bullets, numbered lists, paragraphs.
fn markdown(text: &str) -> Vec<AnyElement> {
    let mut out = Vec::new();
    for raw in text.lines() {
        let trimmed = raw.trim_start();
        let depth = (raw.len() - trimmed.len()) / 2;
        let line = trimmed.trim_end();
        if line.is_empty() || line.chars().all(|c| c == '-') {
            continue;
        }
        let element = if let Some(h) = line.strip_prefix("### ") {
            div().pt_2().text_sm().font_weight(FontWeight::SEMIBOLD).child(inline(h)).into_any_element()
        } else if let Some(h) = line.strip_prefix("## ") {
            div()
                .pt_4()
                .pb_1()
                .mb_1()
                .border_b_1()
                .border_color(rgb(BORDER))
                .text_base()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(ACCENT_TEXT))
                .child(inline(h))
                .into_any_element()
        } else if let Some(h) = line.strip_prefix("# ") {
            div().pt_2().text_lg().font_weight(FontWeight::SEMIBOLD).child(inline(h)).into_any_element()
        } else if let Some(item) = bullet(line) {
            list_item("•".into(), inline(item), depth)
        } else if let Some((number, item)) = numbered(line) {
            list_item(number.to_string(), inline(item), depth)
        } else {
            div().text_sm().child(inline(line)).into_any_element()
        };
        out.push(element);
    }
    out
}

fn list_item(mark: String, text: String, depth: usize) -> AnyElement {
    div()
        .flex()
        .gap_2()
        .pl(px(depth as f32 * 16.))
        .text_sm()
        .child(div().flex_none().min_w(px(12.)).text_color(rgb(SUBTLE)).child(mark))
        .child(div().flex_1().min_w_0().child(text))
        .into_any_element()
}

fn tab_track() -> Div {
    div().flex().flex_wrap().p(px(2.)).gap(px(2.)).rounded_md().bg(rgb(TAB_TRACK))
}

fn tab(id: ElementId, label: SharedString, selected: bool, enabled: bool) -> Stateful<Div> {
    let mut tab = div()
        .id(id)
        .px_2()
        .py(px(3.))
        .rounded_sm()
        .text_xs()
        .text_color(rgb(if selected { TEXT } else { SUBTLE }))
        .child(label);
    if selected {
        tab = tab.bg(rgb(PANEL_HOVER));
    } else if enabled {
        tab = tab.cursor_pointer().hover(|s| s.text_color(rgb(TEXT)).bg(rgb(PANEL)));
    }
    tab
}

fn small_button(id: &'static str, label: &'static str) -> Stateful<Div> {
    div()
        .id(id)
        .px_2()
        .py_1()
        .rounded_md()
        .bg(rgb(PANEL))
        .hover(|s| s.bg(rgb(PANEL_HOVER)))
        .cursor_pointer()
        .text_xs()
        .child(label)
}

fn meter(label: &'static str, device: Option<&str>, fill: f32) -> impl IntoElement {
    div()
        .flex()
        .flex_col()
        .gap_1()
        .child(
            div()
                .flex()
                .justify_between()
                .gap_2()
                .text_xs()
                .child(div().flex_none().text_color(rgb(TEXT)).child(label))
                .child(
                    div()
                        .text_color(rgb(SUBTLE))
                        .overflow_hidden()
                        .child(device.unwrap_or("").to_string()),
                ),
        )
        .child(
            div()
                .h(px(8.))
                .w_full()
                .rounded_full()
                .bg(rgb(METER_TRACK))
                .child(div().h_full().w(relative(fill)).rounded_full().bg(rgb(METER))),
        )
}

impl Render for ScribeView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let live = self.status();
        // 設定 takes the place of the transcript and 要約; the left column
        // (record / stop) stays.
        let main: Vec<AnyElement> = if self.settings.is_some() {
            vec![self.settings_pane(cx).into_any_element()]
        } else {
            vec![self.transcript(cx).into_any_element(), self.summary_pane(cx).into_any_element()]
        };
        div()
            .size_full()
            .flex()
            .flex_row()
            .bg(rgb(BG))
            .text_color(rgb(TEXT))
            .font_family("Yu Gothic UI")
            .text_sm()
            .child(self.controls(&live, cx))
            .children(main)
    }
}

pub fn run(open: Option<PathBuf>) {
    gpui_platform::application().run(|cx: &mut App| {
        text_input::bind_keys(cx);
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();

        let bounds = Bounds::centered(None, gpui::size(px(1320.), px(720.)), cx);
        let window = cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(TitlebarOptions {
                    title: Some("meeting-scribe".into()),
                    ..Default::default()
                }),
                ..Default::default()
            },
            |window, cx| {
                let view = cx.new(|cx| {
                    let mut view = ScribeView::new(cx);
                    view.refresh_pi_models(cx);
                    if let Some(path) = open {
                        view.open_note(path);
                    }
                    view
                });
                let weak = view.downgrade();
                // Closing mid-recording would lose the take; ask to stop first.
                window.on_window_should_close(cx, move |_window, cx| {
                    let Some(view) = weak.upgrade() else {
                        return true;
                    };
                    if !view.read(cx).is_busy() {
                        return true;
                    }
                    view.update(cx, |view, cx| {
                        view.notice = Some(Notice::Error(
                            "録音中・仕上げ中は閉じられません。停止して完了を待ってから閉じてください。"
                                .into(),
                        ));
                        cx.notify();
                    });
                    false
                });
                view
            },
        );
        if let Err(error) = window {
            eprintln!("meeting-scribe: window failed to open: {error:#}");
            cx.quit();
            return;
        }
        cx.activate(true);
    });
}
