//! Record -> transcribe in chunks while recording -> append to the note.
//! UI-free so the window and `--selftest` share exactly one path.
//!
//! A live thread wakes twice a second. Once `live_interval_secs` of audio is
//! pending on every track, it picks a cut time on the quietest 100 ms of both
//! tracks near the mark (so words are not split), transcribes each track up to
//! that time with whisper-cli, and appends the result to the note. Both tracks
//! share the cut, so every appended block is later than the one before.
//! On stop it drains whatever is left and appends the footer.

use std::path::PathBuf;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use anyhow::anyhow;
use chrono::{DateTime, Local};

use crate::config::{self, Config};
use crate::note::{self, Segment, TrackLine};
use crate::recorder::{self, Finished, Levels, LiveTrack, Recording, TrackKind};
use crate::{screens, transcribe, translate};

/// Below this peak (about -50 dBFS) audio is treated as silent and skipped,
/// which also avoids whisper inventing text for an empty stretch.
const SILENT_PEAK: f32 = 0.003;
/// How far before the mark to look for a quiet cut point.
const CUT_SEARCH_S: f64 = 8.0;
const CUT_WINDOW_S: f64 = 0.1;
const MIN_INTERVAL_S: u32 = 10;

#[derive(Clone, Debug, Default)]
pub struct Status {
    /// What the background work is doing now (shown under the clock).
    pub stage: String,
    /// Progress of the final drain after stop.
    pub percent: Option<u32>,
    pub note: Option<PathBuf>,
    /// Wall-clock time of the last append.
    pub updated_at: Option<DateTime<Local>>,
    pub error: Option<String>,
}

pub type SharedStatus = Arc<Mutex<Status>>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineKind {
    Speech(TrackKind),
    /// Typed into the window's memo box.
    Memo,
    /// A screenshot of the app that was playing sound.
    Screen,
    Warning,
}

/// One paragraph as appended to the note, mirrored for the window.
#[derive(Clone, Debug)]
pub struct TranscriptLine {
    pub start_ms: i64,
    pub kind: LineKind,
    pub speaker: String,
    pub text: String,
    /// 日本語訳 of an English paragraph.
    pub translation: Option<String>,
    /// Screenshot file, for `LineKind::Screen`.
    pub image: Option<PathBuf>,
}

/// Markdown to place in the note by take time (a memo, a screenshot). The
/// live writer adds it with the chunk that covers `at_ms`, so the note stays
/// in time order even though transcripts arrive later than memos.
#[derive(Clone, Debug)]
pub struct Insert {
    pub at_ms: i64,
    pub markdown: String,
}

pub type SharedInserts = Arc<Mutex<Vec<Insert>>>;

/// Choices the window can change mid-recording; read again for every chunk.
#[derive(Clone, Debug)]
pub struct LiveSettings {
    /// whisper `-l` for the PC audio (the other side): `ja`, `en` or `auto`.
    pub language_them: String,
    /// whisper `-l` for your microphone.
    pub language_me: String,
    /// Translate English paragraphs into Japanese.
    pub translate: bool,
    /// Screenshots of the app playing sound.
    pub screenshots: bool,
}

pub type SharedSettings = Arc<Mutex<LiveSettings>>;

impl LiveSettings {
    /// The window's last picks (`ui-state.json`), else the config.
    pub fn load(config: &Config) -> Self {
        let state = crate::agent::load_state();
        let pick = |language: &str| if language.is_empty() { config.language.clone() } else { language.to_string() };
        Self {
            language_them: pick(&state.language_them),
            language_me: pick(&state.language_me),
            translate: state.translate,
            screenshots: state.screenshots,
        }
    }

    fn fallback(config: &Config) -> Self {
        Self {
            language_them: config.language.clone(),
            language_me: config.language.clone(),
            translate: false,
            screenshots: false,
        }
    }

    pub fn language(&self, kind: TrackKind) -> &str {
        match kind {
            TrackKind::System => &self.language_them,
            TrackKind::Mic => &self.language_me,
        }
    }
}

/// Grows only; the window copies the lines it has not seen yet.
pub type SharedLines = Arc<Mutex<Vec<TranscriptLine>>>;

fn update(status: &SharedStatus, f: impl FnOnce(&mut Status)) {
    if let Ok(mut s) = status.lock() {
        f(&mut s);
    }
}

pub struct Session {
    recording: Recording,
    stop_tx: mpsc::Sender<Option<Finished>>,
    live: JoinHandle<Outcome>,
    pub status: SharedStatus,
    pub lines: SharedLines,
    pub levels: Arc<Levels>,
    pub devices: Vec<(TrackKind, String)>,
    pub interval_secs: u32,
    /// Memos and screenshots waiting for the chunk that covers them.
    pub inserts: SharedInserts,
    tracks: Vec<LiveTrack>,
    shooter: Option<screens::Shooter>,
}

impl Session {
    /// How far into the take the recorded audio reaches now. Transcript times
    /// count recorded audio, so memos use this rather than the wall clock.
    pub fn position_ms(&self) -> i64 {
        position_ms(&self.tracks)
    }
}

fn position_ms(tracks: &[LiveTrack]) -> i64 {
    tracks
        .iter()
        .map(|t| {
            let end = t.pending.lock().map(|p| p.end_frame()).unwrap_or(0);
            (end as f64 / t.sample_rate.max(1) as f64 * 1000.0) as i64
        })
        .max()
        .unwrap_or(0)
}

pub struct Outcome {
    pub note: PathBuf,
    pub warnings: Vec<String>,
}

pub fn begin(config: Config, settings: SharedSettings) -> anyhow::Result<Session> {
    let started_at = Local::now();
    let dir = config::data_dir()
        .join("recordings")
        .join(started_at.format("%Y%m%d-%H%M%S").to_string());
    let recording = recorder::start(&dir)?;
    let status = SharedStatus::default();
    let lines = SharedLines::default();
    let inserts = SharedInserts::default();
    let note_path = note::unique_path(&config.output_dir, started_at);
    let interval_secs = config.live_interval_secs.max(MIN_INTERVAL_S);
    let screenshot_secs = config.screenshot_interval_secs;
    let screenshot_settings = settings.clone();

    let mut writer = LiveWriter {
        tracks: recording.live.clone(),
        config,
        started_at,
        dir: dir.clone(),
        note_path: note_path.clone(),
        cut_s: 0.0,
        chunk_no: 0,
        wrote_text: false,
        warnings: Vec::new(),
        status: status.clone(),
        lines: lines.clone(),
        settings,
        inserts: inserts.clone(),
    };
    // Create the note right away so it can be opened (and typed into) while
    // the meeting runs.
    writer.append("");
    if let Err(error) = transcribe::check_tools(&writer.config) {
        update(&status, |s| {
            s.error = Some(format!("{error:#}（録音は続けます）"));
        });
    }
    update(&status, |s| s.note = Some(note_path));

    let shooter = (screenshot_secs > 0).then(|| {
        let tracks = recording.live.clone();
        screens::start(screens::Context {
            dir: dir.clone(),
            interval: Duration::from_secs(screenshot_secs as u64),
            settings: screenshot_settings,
            inserts: inserts.clone(),
            lines: lines.clone(),
            position: Box::new(move || position_ms(&tracks)),
        })
    });

    let (stop_tx, stop_rx) = mpsc::channel();
    let live = std::thread::Builder::new()
        .name("meeting-scribe-live".into())
        .spawn(move || writer.run(stop_rx, interval_secs as f64))?;
    Ok(Session {
        levels: recording.levels.clone(),
        devices: recording.devices(),
        tracks: recording.live.clone(),
        recording,
        stop_tx,
        live,
        status,
        lines,
        interval_secs,
        inserts,
        shooter,
    })
}

/// Stops recording, waits for the rest to be transcribed and appended.
pub fn finish(session: Session) -> anyhow::Result<Outcome> {
    let Session { recording, stop_tx, live, status, shooter, .. } = session;
    update(&status, |s| {
        s.stage = "録音を保存中…".into();
        s.percent = None;
    });
    if let Some(shooter) = shooter {
        shooter.stop();
    }
    let finished = recording.stop();
    let (finished, error) = match finished {
        Ok(finished) => (Some(finished), None),
        Err(error) => (None, Some(error)),
    };
    let _ = stop_tx.send(finished);
    let outcome = live.join().map_err(|_| anyhow!("文字起こしスレッドが異常終了しました"))?;
    match error {
        Some(error) => Err(error.context(format!("メモ: {}", outcome.note.display()))),
        None => Ok(outcome),
    }
}

struct LiveWriter {
    tracks: Vec<LiveTrack>,
    config: Config,
    started_at: DateTime<Local>,
    dir: PathBuf,
    note_path: PathBuf,
    /// Everything before this many seconds into the take has been handled.
    cut_s: f64,
    chunk_no: u32,
    wrote_text: bool,
    warnings: Vec<String>,
    status: SharedStatus,
    lines: SharedLines,
    settings: SharedSettings,
    inserts: SharedInserts,
}

impl LiveWriter {
    fn run(mut self, stop_rx: mpsc::Receiver<Option<Finished>>, interval: f64) -> Outcome {
        loop {
            match stop_rx.recv_timeout(Duration::from_millis(500)) {
                Ok(finished) => return self.finish(finished, interval),
                Err(RecvTimeoutError::Disconnected) => return self.finish(None, interval),
                Err(RecvTimeoutError::Timeout) => {
                    if self.available_end(false) >= self.cut_s + interval {
                        let cut = self.find_cut(interval);
                        update(&self.status, |s| s.stage = "書き出し中…".into());
                        self.process_until(Some(cut), &|_| {});
                        update(&self.status, |s| s.stage.clear());
                    }
                }
            }
        }
    }

    /// End of recorded audio in seconds: the shortest track while recording
    /// (both must have the audio before cutting), the longest after stop.
    fn available_end(&self, longest: bool) -> f64 {
        let ends = self.tracks.iter().map(|t| {
            let end = t.pending.lock().map(|p| p.end_frame()).unwrap_or(0);
            end as f64 / t.sample_rate.max(1) as f64
        });
        if longest {
            ends.fold(0.0, f64::max)
        } else {
            ends.fold(f64::MAX, f64::min)
        }
    }

    /// Quietest 100 ms (both tracks summed) in the last few seconds before the mark.
    fn find_cut(&self, interval: f64) -> f64 {
        let target = self.cut_s + interval;
        let lo = (target - CUT_SEARCH_S).max(self.cut_s + interval / 2.0);
        let mut best = (f64::MAX, target);
        let mut t = lo;
        while t + CUT_WINDOW_S <= target + 1e-9 {
            let energy: f64 = self.tracks.iter().map(|tr| energy(tr, t, t + CUT_WINDOW_S)).sum();
            // `<=` prefers the later of equally quiet spots: longer chunks.
            if energy <= best.0 {
                best = (energy, t + CUT_WINDOW_S / 2.0);
            }
            t += CUT_WINDOW_S;
        }
        best.1
    }

    /// Transcribes every track up to `cut` seconds (or everything if `None`)
    /// and appends the result to the note, with any memos and screenshots
    /// from the same stretch placed by time.
    fn process_until(&mut self, cut: Option<f64>, progress: &(dyn Fn(u32) + Sync)) {
        self.chunk_no += 1;
        let settings = self.settings.lock().map(|s| s.clone()).unwrap_or_else(|_| LiveSettings::fallback(&self.config));
        // Each side can speak its own language (e.g. them English, you Japanese).
        let whisper_for = |kind: TrackKind| {
            let mut config = self.config.clone();
            config.language = settings.language(kind).to_string();
            config
        };
        let (whisper_them, whisper_me) = (whisper_for(TrackKind::System), whisper_for(TrackKind::Mic));
        let chunks_dir = self.dir.join("chunks");

        // Take each track's audio up to the cut.
        let mut work = Vec::new();
        for track in &self.tracks {
            let rate = track.sample_rate.max(1) as f64;
            let Ok(mut pending) = track.pending.lock() else { continue };
            let cut_frame = match cut {
                Some(cut) => (cut * rate).round() as u64,
                None => pending.end_frame(),
            };
            let n = (cut_frame.saturating_sub(pending.start_frame) as usize).min(pending.samples.len());
            let start_frame = pending.start_frame;
            let samples: Vec<f32> = pending.samples.drain(..n).collect();
            pending.start_frame += n as u64;
            drop(pending);
            let peak = samples.iter().fold(0f32, |m, s| m.max(s.abs()));
            if samples.is_empty() || peak < SILENT_PEAK {
                continue;
            }
            let from_ms = (start_frame as f64 / rate * 1000.0) as i64;
            let to_ms = ((start_frame + samples.len() as u64) as f64 / rate * 1000.0) as i64;
            work.push((track.clone(), samples, from_ms, to_ms));
        }

        // Every track at once: the GPU has room for both, so a chunk takes about
        // as long as its slowest track instead of the sum. The CPU threads are
        // split between them so capture is not starved.
        let total = work.len().max(1) as u32;
        let (mut whisper_them, mut whisper_me) = (whisper_them, whisper_me);
        for whisper in [&mut whisper_them, &mut whisper_me] {
            whisper.threads = (self.config.threads / total).max(1);
        }
        let done: Vec<AtomicU32> = work.iter().map(|_| AtomicU32::new(0)).collect();
        let chunk_no = self.chunk_no;
        let results: Vec<_> = std::thread::scope(|scope| {
            let handles: Vec<_> = work
                .into_iter()
                .enumerate()
                .map(|(index, (track, samples, from_ms, to_ms))| {
                    let whisper = match track.kind {
                        TrackKind::System => &whisper_them,
                        TrackKind::Mic => &whisper_me,
                    };
                    let (chunks_dir, done) = (&chunks_dir, &done);
                    scope.spawn(move || {
                        let base = chunks_dir.join(format!("{}-{:04}", track.kind.file_stem(), chunk_no));
                        let result = write_wav(&base.with_extension("wav"), &samples, track.sample_rate)
                            .and_then(|_| {
                                transcribe::run(whisper, &base.with_extension("wav"), &base, &|percent| {
                                    done[index].store(percent, Ordering::Relaxed);
                                    let sum: u32 = done.iter().map(|d| d.load(Ordering::Relaxed)).sum();
                                    progress(sum / total);
                                })
                            });
                        let _ = std::fs::remove_file(base.with_extension("wav"));
                        let _ = std::fs::remove_file(base.with_extension("json"));
                        (track.kind, from_ms, to_ms, result)
                    })
                })
                .collect();
            handles.into_iter().filter_map(|handle| handle.join().ok()).collect()
        });

        let mut segments = Vec::new();
        let mut failures = String::new();
        let mut failed = Vec::new();
        for (kind, from_ms, to_ms, result) in results {
            let speaker = match kind {
                TrackKind::System => self.config.system_label.clone(),
                TrackKind::Mic => self.config.mic_label.clone(),
            };
            match result {
                Ok(raw) => segments.extend(raw.into_iter().map(|s| Segment {
                    start_ms: s.start_ms + from_ms,
                    end_ms: s.end_ms + from_ms,
                    kind,
                    speaker: speaker.clone(),
                    text: s.text,
                    translation: None,
                })),
                Err(error) => {
                    let message = format!("{error:#}");
                    failed.push(TranscriptLine {
                        start_ms: from_ms,
                        kind: LineKind::Warning,
                        speaker: kind.display_name().into(),
                        text: format!(
                            "{}〜{} の文字起こしに失敗しました: {}",
                            note::clock(from_ms),
                            note::clock(to_ms),
                            message.lines().next().unwrap_or("")
                        ),
                        translation: None,
                        image: None,
                    });
                    failures.push_str(&note::failure_block(kind.display_name(), from_ms, to_ms, &message));
                    update(&self.status, |s| s.error = Some(message));
                }
            }
        }
        self.cut_s = match cut {
            Some(cut) => cut,
            None => self.available_end(true),
        };

        if !segments.is_empty() {
            self.wrote_text = true;
        }
        let mut merged = note::merge(segments);
        if settings.translate && merged.iter().any(|s| translate::is_english(&s.text)) {
            let stage = self.status.lock().map(|s| s.stage.clone()).unwrap_or_default();
            update(&self.status, |s| s.stage = "翻訳中…".into());
            let texts: Vec<String> = merged.iter().map(|s| s.text.clone()).collect();
            match translate::translate(&self.config, &texts) {
                Ok(translations) => {
                    for (segment, translation) in merged.iter_mut().zip(translations) {
                        segment.translation = translation;
                    }
                }
                // The transcript still goes out; only the translation is missing.
                Err(error) => update(&self.status, |s| s.error = Some(format!("翻訳に失敗しました: {error:#}"))),
            }
            update(&self.status, |s| s.stage = stage);
        }

        // Memos and screenshots up to the cut join the block in time order.
        let cut_ms = match cut {
            Some(cut) => (cut * 1000.0) as i64,
            None => i64::MAX,
        };
        let inserts: Vec<Insert> = match self.inserts.lock() {
            Ok(mut queue) => {
                let (now, later): (Vec<Insert>, Vec<Insert>) = queue.drain(..).partition(|i| i.at_ms < cut_ms);
                *queue = later;
                now
            }
            Err(_) => Vec::new(),
        };
        let mut pieces: Vec<(i64, String)> = merged
            .iter()
            .map(|segment| (segment.start_ms, note::transcript_block(std::slice::from_ref(segment))))
            .collect();
        pieces.extend(inserts.into_iter().map(|insert| (insert.at_ms, insert.markdown)));
        pieces.sort_by_key(|(at, _)| *at);
        let mut block: String = pieces.into_iter().map(|(_, text)| text).collect();
        block.push_str(&failures);
        if !block.is_empty() {
            self.append(&block);
        }
        if let Ok(mut lines) = self.lines.lock() {
            lines.extend(merged.into_iter().map(|s| TranscriptLine {
                start_ms: s.start_ms,
                kind: LineKind::Speech(s.kind),
                speaker: s.speaker,
                text: s.text,
                translation: s.translation,
                image: None,
            }));
            lines.extend(failed);
        }
        update(&self.status, |s| s.updated_at = Some(Local::now()));
    }

    fn append(&mut self, text: &str) {
        if let Err(error) = note::append(&self.note_path, self.started_at, text) {
            let message = format!("メモに書き込めません: {} ({error})", self.note_path.display());
            update(&self.status, |s| s.error = Some(message.clone()));
            if !self.warnings.contains(&message) {
                self.warnings.push(message);
            }
        }
    }

    fn finish(mut self, finished: Option<Finished>, interval: f64) -> Outcome {
        let ended_at = Local::now();
        let end = self.available_end(true);
        let start = self.cut_s;
        let span = (end - start).max(0.001);
        let status = self.status.clone();
        let report = move |done_s: f64| {
            let percent = ((done_s - start) / span * 100.0).clamp(0.0, 100.0) as u32;
            update(&status, |s| {
                s.stage = "残りを文字起こし中".into();
                s.percent = Some(percent);
            });
        };
        // Drain in interval-sized chunks so a long backlog still reports progress.
        while end - self.cut_s > interval * 1.5 {
            let cut = self.find_cut(interval);
            report(self.cut_s);
            self.process_until(Some(cut), &|_| {});
        }
        report(self.cut_s);
        let status = self.status.clone();
        let chunk_start = self.cut_s;
        self.process_until(None, &move |percent| {
            let done = chunk_start + (end - chunk_start) * percent as f64 / 100.0;
            let p = ((done - start) / span * 100.0).clamp(0.0, 100.0) as u32;
            update(&status, |s| s.percent = Some(p));
        });

        let mut warnings = std::mem::take(&mut self.warnings);
        let mut tracks = Vec::new();
        if let Some(finished) = finished {
            warnings.extend(finished.warnings);
            for track in &finished.tracks {
                let name = track.kind.display_name();
                if track.xruns > 3 {
                    warnings.push(format!("{name}で音の取りこぼしが {} 回ありました", track.xruns));
                }
                if track.peak < SILENT_PEAK {
                    warnings.push(format!("{name}（{}）はずっと無音でした", track.device));
                }
                tracks.push(TrackLine {
                    kind: track.kind,
                    device: track.device.clone(),
                    path: track.path.clone(),
                    seconds: track.seconds(),
                });
            }
        }
        let footer = note::footer(
            self.started_at,
            ended_at,
            &tracks,
            self.config.keep_audio,
            &warnings,
            self.wrote_text,
        );
        self.append(&footer);
        let _ = std::fs::remove_dir(self.dir.join("chunks"));
        if !self.config.keep_audio {
            if let Err(error) = std::fs::remove_dir_all(&self.dir) {
                warnings.push(format!("録音の削除に失敗: {error}"));
            }
        }
        update(&self.status, |s| {
            s.stage = "完了".into();
            s.percent = Some(100);
        });
        Outcome { note: self.note_path, warnings }
    }
}

/// Mean square of a track between two times, from its pending buffer.
fn energy(track: &LiveTrack, from_s: f64, to_s: f64) -> f64 {
    let Ok(pending) = track.pending.lock() else { return 0.0 };
    let rate = track.sample_rate.max(1) as f64;
    let a = ((from_s * rate) as u64).saturating_sub(pending.start_frame) as usize;
    let b = ((to_s * rate) as u64).saturating_sub(pending.start_frame) as usize;
    let slice = &pending.samples[a.min(pending.samples.len())..b.min(pending.samples.len())];
    if slice.is_empty() {
        return 0.0;
    }
    slice.iter().map(|s| (*s as f64) * (*s as f64)).sum::<f64>() / slice.len() as f64
}

fn write_wav(path: &std::path::Path, samples: &[f32], sample_rate: u32) -> anyhow::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut wav = hound::WavWriter::create(path, spec)?;
    for &s in samples {
        wav.write_sample((s.clamp(-1.0, 1.0) * i16::MAX as f32) as i16)?;
    }
    wav.finalize()?;
    Ok(())
}

/// Headless check of the whole path: record `secs`, transcribe, save.
pub fn selftest(secs: u64, out_dir: Option<PathBuf>, interval: Option<u32>) -> anyhow::Result<PathBuf> {
    let mut config = config::load_or_create()?;
    if let Some(dir) = out_dir {
        config.output_dir = dir;
    }
    if let Some(interval) = interval {
        config.live_interval_secs = interval;
    }
    let settings = SharedSettings::new(Mutex::new(LiveSettings::load(&config)));
    let session = begin(config, settings)?;
    for (kind, device) in &session.devices {
        eprintln!("recording {kind:?}: {device}");
    }
    let lines = session.lines.clone();
    let mut seen = 0;
    for tick in 0..secs * 10 {
        std::thread::sleep(Duration::from_millis(100));
        let lines = lines.lock().map(|l| l.clone()).unwrap_or_default();
        for line in &lines[seen..] {
            eprintln!("[{:>5.1}s] {} {}: {}", tick as f64 / 10.0, note::clock(line.start_ms), line.speaker, line.text);
        }
        seen = lines.len();
    }
    let outcome = finish(session)?;
    for warning in &outcome.warnings {
        eprintln!("warning: {warning}");
    }
    Ok(outcome.note)
}
