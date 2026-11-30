//! Two-track capture: PC audio through WASAPI loopback and the default
//! microphone, each written as 16-bit mono WAV at the device's own rate.
//!
//! cpal streams are not `Send`, so one dedicated thread opens and owns them.
//! Audio callbacks only downmix and hand buffers to a writer thread per track.
//! The writer appends to the WAV and to an in-memory `Pending` buffer that the
//! live transcriber drains chunk by chunk.
//!
//! WASAPI loopback delivers no packets while nothing is playing, which would
//! squeeze silent stretches out of the PC track and misalign it against the
//! microphone. A silent output stream on the same device keeps the audio
//! engine running so loopback always delivers (silent) frames.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::JoinHandle;

use anyhow::{anyhow, bail, Context as _};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, Sample, SampleFormat, SizedSample, SupportedStreamConfig};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrackKind {
    /// PC audio (other participants), via loopback.
    System,
    /// Microphone (you).
    Mic,
}

impl TrackKind {
    pub fn file_stem(self) -> &'static str {
        match self {
            TrackKind::System => "system",
            TrackKind::Mic => "mic",
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            TrackKind::System => "PC の音",
            TrackKind::Mic => "マイク",
        }
    }
}

/// Peak level since the UI last looked, as f32 bits. Non-negative floats
/// order the same as their bit patterns, so `fetch_max` works on the bits.
#[derive(Default)]
pub struct Level(AtomicU32);

impl Level {
    fn feed(&self, peak: f32) {
        self.0.fetch_max(peak.to_bits(), Ordering::Relaxed);
    }

    pub fn take(&self) -> f32 {
        f32::from_bits(self.0.swap(0, Ordering::Relaxed))
    }
}

#[derive(Default)]
pub struct Levels {
    pub system: Level,
    pub mic: Level,
    /// While set, the microphone records silence: the take keeps its length
    /// (so times stay aligned) but nothing you say is kept or transcribed.
    pub mic_muted: AtomicBool,
}

impl Levels {
    fn of(&self, kind: TrackKind) -> &Level {
        match kind {
            TrackKind::System => &self.system,
            TrackKind::Mic => &self.mic,
        }
    }
}

/// Mono samples recorded but not yet transcribed. `samples[0]` is frame
/// `start_frame` of the take.
#[derive(Default)]
pub struct Pending {
    pub start_frame: u64,
    pub samples: Vec<f32>,
}

impl Pending {
    pub fn end_frame(&self) -> u64 {
        self.start_frame + self.samples.len() as u64
    }
}

/// What the live transcriber needs to know about one open track.
#[derive(Clone)]
pub struct LiveTrack {
    pub kind: TrackKind,
    pub device: String,
    pub sample_rate: u32,
    pub pending: Arc<Mutex<Pending>>,
}

#[derive(Clone, Debug)]
pub struct TrackInfo {
    pub kind: TrackKind,
    pub path: PathBuf,
    pub device: String,
    pub sample_rate: u32,
    pub frames: u64,
    /// Loudest sample of the whole take, 0.0..=1.0.
    pub peak: f32,
    /// Buffer under/overruns reported by the driver. One or two at stream
    /// start are normal; many mean the take has gaps.
    pub xruns: u32,
}

impl TrackInfo {
    pub fn seconds(&self) -> f64 {
        self.frames as f64 / self.sample_rate.max(1) as f64
    }
}

pub struct Finished {
    pub tracks: Vec<TrackInfo>,
    pub warnings: Vec<String>,
}

/// A running recording. `Send`, so it can be stopped from a background task.
pub struct Recording {
    stop_tx: mpsc::Sender<()>,
    thread: JoinHandle<Finished>,
    pub levels: Arc<Levels>,
    pub live: Vec<LiveTrack>,
}

impl Recording {
    pub fn devices(&self) -> Vec<(TrackKind, String)> {
        self.live.iter().map(|t| (t.kind, t.device.clone())).collect()
    }

    /// Stops both streams, finalizes the WAV files and reports what was
    /// captured. Every recorded sample is in `Pending` when this returns.
    pub fn stop(self) -> anyhow::Result<Finished> {
        let _ = self.stop_tx.send(());
        self.thread
            .join()
            .map_err(|_| anyhow!("録音スレッドが異常終了しました"))
    }
}

type Warnings = Arc<Mutex<Vec<String>>>;

fn warn(warnings: &Warnings, message: String) {
    if let Ok(mut list) = warnings.lock() {
        // Device errors can repeat every buffer; keep the note readable.
        if list.len() < 20 && !list.contains(&message) {
            list.push(message);
        }
    }
}

fn device_name(device: &cpal::Device) -> String {
    device
        .description()
        .map(|d| d.name().to_string())
        .unwrap_or_else(|_| "(名前不明)".into())
}

type Opened = (cpal::Stream, JoinHandle<anyhow::Result<TrackInfo>>, LiveTrack);

/// Starts recording into `dir`. Fails only if neither track could be opened.
pub fn start(dir: &Path) -> anyhow::Result<Recording> {
    std::fs::create_dir_all(dir)
        .with_context(|| format!("録音フォルダを作れません: {}", dir.display()))?;
    let dir = dir.to_path_buf();
    let levels = Arc::new(Levels::default());
    let (stop_tx, stop_rx) = mpsc::channel::<()>();
    let (ready_tx, ready_rx) = mpsc::sync_channel::<anyhow::Result<Vec<LiveTrack>>>(1);

    let thread_levels = levels.clone();
    let thread = std::thread::Builder::new()
        .name("meeting-scribe-capture".into())
        .spawn(move || {
            let warnings: Warnings = Arc::default();
            let host = cpal::default_host();
            let mut streams: Vec<cpal::Stream> = Vec::new();
            let mut writers: Vec<JoinHandle<anyhow::Result<TrackInfo>>> = Vec::new();
            let mut live = Vec::new();
            let mut keep = |opened: Opened| {
                streams.push(opened.0);
                writers.push(opened.1);
                live.push(opened.2);
            };

            // PC audio: the default output device opened as an input = loopback.
            let mut keepalive = None;
            match host.default_output_device() {
                Some(device) => {
                    match open_keepalive(&device, &warnings) {
                        Ok(stream) => keepalive = Some(stream),
                        Err(error) => warn(&warnings, format!("無音キープ用の出力を開けません: {error:#}")),
                    }
                    match device.default_output_config().map_err(anyhow::Error::from).and_then(
                        |config| open_capture(&device, config, TrackKind::System, &dir, &thread_levels, &warnings),
                    ) {
                        Ok(opened) => keep(opened),
                        Err(error) => warn(&warnings, format!("PC の音を録れません: {error:#}")),
                    }
                }
                None => warn(&warnings, "出力デバイスが見つかりません".into()),
            }

            match host.default_input_device() {
                Some(device) => match device.default_input_config().map_err(anyhow::Error::from).and_then(
                    |config| open_capture(&device, config, TrackKind::Mic, &dir, &thread_levels, &warnings),
                ) {
                    Ok(opened) => keep(opened),
                    Err(error) => warn(&warnings, format!("マイクを録れません: {error:#}")),
                },
                None => warn(&warnings, "マイクが見つかりません".into()),
            }

            if writers.is_empty() {
                let reasons = warnings.lock().map(|w| w.join(" / ")).unwrap_or_default();
                let _ = ready_tx.send(Err(anyhow!("録音を開始できません: {reasons}")));
                return Finished { tracks: Vec::new(), warnings: Vec::new() };
            }
            let _ = ready_tx.send(Ok(live));

            let _ = stop_rx.recv();
            // Dropping a stream drops its callback and with it the writer's
            // sender, so each writer drains, finalizes and returns.
            drop(streams);
            drop(keepalive);
            let mut tracks = Vec::new();
            for writer in writers {
                match writer.join() {
                    Ok(Ok(track)) => tracks.push(track),
                    Ok(Err(error)) => warn(&warnings, format!("WAV の書き込みに失敗: {error:#}")),
                    Err(_) => warn(&warnings, "WAV 書き込みスレッドが異常終了しました".into()),
                }
            }
            let warnings = warnings.lock().map(|w| w.clone()).unwrap_or_default();
            Finished { tracks, warnings }
        })
        .context("録音スレッドを起動できません")?;

    let live = ready_rx
        .recv()
        .map_err(|_| anyhow!("録音スレッドが応答しません"))??;
    Ok(Recording { stop_tx, thread, levels, live })
}

fn open_capture(
    device: &cpal::Device,
    config: SupportedStreamConfig,
    kind: TrackKind,
    dir: &Path,
    levels: &Arc<Levels>,
    warnings: &Warnings,
) -> anyhow::Result<Opened> {
    let channels = config.channels().max(1) as usize;
    let sample_rate = config.sample_rate();
    let path = dir.join(format!("{}.wav", kind.file_stem()));
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut wav = hound::WavWriter::create(&path, spec)
        .with_context(|| format!("WAV を作れません: {}", path.display()))?;

    let (tx, rx) = mpsc::channel::<Vec<f32>>();
    let device_label = device_name(device);
    let pending: Arc<Mutex<Pending>> = Arc::default();
    let live = LiveTrack {
        kind,
        device: device_label.clone(),
        sample_rate,
        pending: pending.clone(),
    };
    let xruns = Arc::new(AtomicU32::new(0));
    let writer_xruns = xruns.clone();
    let writer = std::thread::Builder::new()
        .name(format!("meeting-scribe-{}", kind.file_stem()))
        .spawn(move || -> anyhow::Result<TrackInfo> {
            let mut frames = 0u64;
            let mut peak = 0f32;
            while let Ok(block) = rx.recv() {
                for &sample in &block {
                    peak = peak.max(sample.abs());
                    let value = (sample.clamp(-1.0, 1.0) * i16::MAX as f32) as i16;
                    wav.write_sample(value)?;
                }
                frames += block.len() as u64;
                if let Ok(mut pending) = pending.lock() {
                    pending.samples.extend_from_slice(&block);
                }
            }
            wav.finalize()?;
            Ok(TrackInfo {
                kind,
                path,
                device: device_label,
                sample_rate,
                frames,
                peak: peak.min(1.0),
                // The channel closes only after the stream (and its error
                // callback) is gone, so this count is final.
                xruns: writer_xruns.load(Ordering::Relaxed),
            })
        })?;

    let stream_config: cpal::StreamConfig = config.clone().into();
    let level = levels.clone();
    let errors = warnings.clone();
    let stream = match config.sample_format() {
        SampleFormat::F32 => build_capture::<f32>(device, stream_config, channels, tx, level, kind, errors, xruns),
        SampleFormat::I16 => build_capture::<i16>(device, stream_config, channels, tx, level, kind, errors, xruns),
        SampleFormat::I32 => build_capture::<i32>(device, stream_config, channels, tx, level, kind, errors, xruns),
        SampleFormat::U16 => build_capture::<u16>(device, stream_config, channels, tx, level, kind, errors, xruns),
        SampleFormat::U8 => build_capture::<u8>(device, stream_config, channels, tx, level, kind, errors, xruns),
        other => bail!("未対応のサンプル形式です: {other}"),
    }?;
    stream.play().context("録音を開始できません")?;
    Ok((stream, writer, live))
}

#[allow(clippy::too_many_arguments)]
fn build_capture<T>(
    device: &cpal::Device,
    config: cpal::StreamConfig,
    channels: usize,
    tx: mpsc::Sender<Vec<f32>>,
    levels: Arc<Levels>,
    kind: TrackKind,
    warnings: Warnings,
    xruns: Arc<AtomicU32>,
) -> anyhow::Result<cpal::Stream>
where
    T: SizedSample,
    f32: FromSample<T>,
{
    let stream = device.build_input_stream(
        config,
        move |data: &[T], _: &cpal::InputCallbackInfo| {
            if kind == TrackKind::Mic && levels.mic_muted.load(Ordering::Relaxed) {
                let _ = tx.send(vec![0.0; data.len() / channels]);
                return;
            }
            let mut mono = Vec::with_capacity(data.len() / channels);
            let mut peak = 0f32;
            for frame in data.chunks(channels) {
                let sum: f32 = frame.iter().map(|&s| f32::from_sample(s)).sum();
                let sample = sum / channels as f32;
                peak = peak.max(sample.abs());
                mono.push(sample);
            }
            levels.of(kind).feed(peak);
            let _ = tx.send(mono);
        },
        move |error: cpal::Error| {
            if matches!(error.kind(), cpal::ErrorKind::Xrun) {
                xruns.fetch_add(1, Ordering::Relaxed);
            } else {
                warn(&warnings, format!("{}: {error}", kind.display_name()));
            }
        },
        None,
    )?;
    Ok(stream)
}

/// Plays silence on the output device so loopback keeps delivering frames.
fn open_keepalive(device: &cpal::Device, warnings: &Warnings) -> anyhow::Result<cpal::Stream> {
    let config = device.default_output_config()?;
    let stream_config: cpal::StreamConfig = config.clone().into();
    let stream = match config.sample_format() {
        SampleFormat::F32 => build_silence::<f32>(device, stream_config, warnings.clone()),
        SampleFormat::I16 => build_silence::<i16>(device, stream_config, warnings.clone()),
        SampleFormat::I32 => build_silence::<i32>(device, stream_config, warnings.clone()),
        SampleFormat::U16 => build_silence::<u16>(device, stream_config, warnings.clone()),
        other => bail!("未対応のサンプル形式です: {other}"),
    }?;
    stream.play()?;
    Ok(stream)
}

fn build_silence<T: SizedSample>(
    device: &cpal::Device,
    config: cpal::StreamConfig,
    warnings: Warnings,
) -> anyhow::Result<cpal::Stream> {
    Ok(device.build_output_stream(
        config,
        |data: &mut [T], _: &cpal::OutputCallbackInfo| {
            for sample in data.iter_mut() {
                *sample = T::EQUILIBRIUM;
            }
        },
        move |error| warn(&warnings, format!("無音キープ: {error}")),
        None,
    )?)
}
