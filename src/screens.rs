//! 画面: while recording, a screenshot of the app that is playing sound,
//! every `screenshot_interval_secs`.
//!
//! Which app: the audio sessions on the default output device, sampled for
//! about a second; the loudest one that is not this app and not system
//! sounds. Browsers play audio from a child process, so the window search
//! walks up to the parent until it finds a visible top-level window.
//!
//! Capture uses PrintWindow with PW_RENDERFULLCONTENT, so the window does not
//! need to be in front. Shots go to `recordings/<start>/screens/` as JPEG
//! (at most 1280 px wide); a shot that looks the same as the previous one of
//! the same window is skipped. Each saved shot becomes an [`Insert`] that the
//! live writer places in the note by time, and a line in the window.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::note;
use crate::pipeline::{Insert, LineKind, SharedInserts, SharedLines, SharedSettings, TranscriptLine};

/// Quieter than this (peak, 0..1) does not count as playing.
const PLAYING_PEAK: f32 = 0.003;
/// Mean per-pixel difference (0..255) of a 32×18 grey thumbnail below which
/// two shots count as the same screen.
const SAME_SCREEN: f32 = 2.5;
const MAX_WIDTH: u32 = 1280;

pub struct Shooter {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Shooter {
    pub fn stop(mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

pub struct Context {
    pub dir: PathBuf,
    pub interval: Duration,
    pub settings: SharedSettings,
    pub inserts: SharedInserts,
    pub lines: SharedLines,
    /// Take position in ms (recorded audio), so shots line up with the transcript.
    pub position: Box<dyn Fn() -> i64 + Send>,
}

pub fn start(context: Context) -> Shooter {
    let stop = Arc::new(AtomicBool::new(false));
    let flag = stop.clone();
    let thread = std::thread::Builder::new()
        .name("meeting-scribe-screens".into())
        .spawn(move || run(context, flag))
        .ok();
    Shooter { stop, thread }
}

fn run(context: Context, stop: Arc<AtomicBool>) {
    let _com = platform::com_init();
    let mut last: Option<(String, Vec<u8>)> = None;
    let mut count = 0u32;
    // First shot a few seconds in, then every interval.
    let mut next = Instant::now() + Duration::from_secs(5);
    while !stop.load(Ordering::Relaxed) {
        std::thread::sleep(Duration::from_millis(250));
        if Instant::now() < next {
            continue;
        }
        next = Instant::now() + context.interval;
        let enabled = context.settings.lock().map(|s| s.screenshots).unwrap_or(false);
        if !enabled {
            continue;
        }
        let at_ms = (context.position)();
        let Some(shot) = platform::capture_playing_app() else { continue };
        let thumb = thumbnail(&shot.image);
        let key = format!("{}|{}", shot.process, shot.title);
        if let Some((last_key, last_thumb)) = &last {
            if *last_key == key && difference(last_thumb, &thumb) < SAME_SCREEN {
                continue;
            }
        }
        count += 1;
        let dir = context.dir.join("screens");
        let path = dir.join(format!("{:04}-{}.jpg", count, note::clock(at_ms).replace(':', "")));
        if std::fs::create_dir_all(&dir).is_err() || save_jpeg(&shot.image, &path).is_err() {
            continue;
        }
        last = Some((key, thumb));
        let label = if shot.title.is_empty() {
            shot.process.clone()
        } else {
            format!("{} — {}", shot.process, shot.title)
        };
        if let Ok(mut inserts) = context.inserts.lock() {
            inserts.push(Insert { at_ms, markdown: note::screen_block(at_ms, &label, &path) });
        }
        if let Ok(mut lines) = context.lines.lock() {
            lines.push(TranscriptLine {
                start_ms: at_ms,
                kind: LineKind::Screen,
                speaker: "画面".into(),
                text: label,
                translation: None,
                image: Some(path),
            });
        }
    }
}

fn save_jpeg(image: &image::RgbaImage, path: &std::path::Path) -> anyhow::Result<()> {
    let rgb = image::DynamicImage::ImageRgba8(image.clone());
    let rgb = if rgb.width() > MAX_WIDTH {
        let height = (rgb.height() as f64 * MAX_WIDTH as f64 / rgb.width() as f64).round() as u32;
        rgb.resize_exact(MAX_WIDTH, height.max(1), image::imageops::FilterType::Triangle)
    } else {
        rgb
    };
    let file = std::io::BufWriter::new(std::fs::File::create(path)?);
    let encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(file, 80);
    rgb.to_rgb8().write_with_encoder(encoder)?;
    Ok(())
}

fn thumbnail(image: &image::RgbaImage) -> Vec<u8> {
    image::imageops::thumbnail(&image::DynamicImage::ImageRgba8(image.clone()).to_luma8(), 32, 18).into_raw()
}

fn difference(a: &[u8], b: &[u8]) -> f32 {
    if a.len() != b.len() || a.is_empty() {
        return f32::MAX;
    }
    a.iter().zip(b).map(|(x, y)| (*x as f32 - *y as f32).abs()).sum::<f32>() / a.len() as f32
}

pub struct Shot {
    /// Executable name without `.exe`, e.g. `chrome`.
    pub process: String,
    pub title: String,
    pub image: image::RgbaImage,
}

#[cfg(windows)]
mod platform {
    use std::collections::HashMap;

    use windows::core::Interface as _;
    use windows::Win32::Foundation::{HWND, LPARAM, RECT, S_OK};
    use windows::Win32::Graphics::Gdi::{
        CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, ReleaseDC, SelectObject, BITMAPINFO,
        BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS,
    };
    use windows::Win32::Media::Audio::Endpoints::IAudioMeterInformation;
    use windows::Win32::Media::Audio::{
        eMultimedia, eRender, AudioSessionStateActive, IAudioSessionControl2, IAudioSessionManager2,
        IMMDeviceEnumerator, MMDeviceEnumerator,
    };
    use windows::Win32::Storage::Xps::{PrintWindow, PRINT_WINDOW_FLAGS};
    use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_ALL, COINIT_MULTITHREADED};
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindow, GetWindowRect, GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindowVisible,
        GW_OWNER,
    };

    use super::{Shot, PLAYING_PEAK};

    pub struct Com(bool);

    impl Drop for Com {
        fn drop(&mut self) {
            if self.0 {
                unsafe { CoUninitialize() };
            }
        }
    }

    pub fn com_init() -> Com {
        Com(unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok())
    }

    /// Loudest audio session peaks per process over about a second.
    fn playing_processes() -> windows::core::Result<HashMap<u32, f32>> {
        let mut peaks: HashMap<u32, f32> = HashMap::new();
        let own = std::process::id();
        unsafe {
            let enumerator: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let device = enumerator.GetDefaultAudioEndpoint(eRender, eMultimedia)?;
            let manager: IAudioSessionManager2 = device.Activate(CLSCTX_ALL, None)?;
            for _ in 0..5 {
                let sessions = manager.GetSessionEnumerator()?;
                for i in 0..sessions.GetCount()? {
                    let Ok(control) = sessions.GetSession(i) else { continue };
                    if control.GetState().map(|s| s != AudioSessionStateActive).unwrap_or(true) {
                        continue;
                    }
                    let Ok(control2) = control.cast::<IAudioSessionControl2>() else { continue };
                    if control2.IsSystemSoundsSession() == S_OK {
                        continue;
                    }
                    let Ok(pid) = control2.GetProcessId() else { continue };
                    if pid == 0 || pid == own {
                        continue;
                    }
                    let Ok(meter) = control.cast::<IAudioMeterInformation>() else { continue };
                    let peak = meter.GetPeakValue().unwrap_or(0.0);
                    let entry = peaks.entry(pid).or_insert(0.0);
                    *entry = entry.max(peak);
                }
                std::thread::sleep(std::time::Duration::from_millis(200));
            }
        }
        peaks.retain(|_, peak| *peak >= PLAYING_PEAK);
        Ok(peaks)
    }

    /// pid -> (parent pid, exe name).
    fn processes() -> HashMap<u32, (u32, String)> {
        let mut out = HashMap::new();
        unsafe {
            let Ok(snapshot) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return out };
            let mut entry = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
            let mut ok = Process32FirstW(snapshot, &mut entry).is_ok();
            while ok {
                let len = entry.szExeFile.iter().position(|&c| c == 0).unwrap_or(entry.szExeFile.len());
                let name = String::from_utf16_lossy(&entry.szExeFile[..len]);
                out.insert(entry.th32ProcessID, (entry.th32ParentProcessID, name));
                ok = Process32NextW(snapshot, &mut entry).is_ok();
            }
            let _ = windows::Win32::Foundation::CloseHandle(snapshot);
        }
        out
    }

    struct Found {
        pid: u32,
        windows: Vec<(HWND, i64)>,
    }

    unsafe extern "system" fn collect(hwnd: HWND, lparam: LPARAM) -> windows::core::BOOL {
        let found = &mut *(lparam.0 as *mut Found);
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == found.pid
            && IsWindowVisible(hwnd).as_bool()
            && !IsIconic(hwnd).as_bool()
            && GetWindow(hwnd, GW_OWNER).map(|owner| owner.is_invalid()).unwrap_or(true)
        {
            let mut rect = RECT::default();
            if GetWindowRect(hwnd, &mut rect).is_ok() {
                let area = (rect.right - rect.left) as i64 * (rect.bottom - rect.top) as i64;
                if area >= 200 * 150 {
                    found.windows.push((hwnd, area));
                }
            }
        }
        true.into()
    }

    /// The biggest visible top-level window of `pid`.
    fn main_window(pid: u32) -> Option<HWND> {
        let mut found = Found { pid, windows: Vec::new() };
        unsafe {
            let _ = EnumWindows(Some(collect), LPARAM(&mut found as *mut Found as isize));
        }
        found.windows.into_iter().max_by_key(|(_, area)| *area).map(|(hwnd, _)| hwnd)
    }

    fn title(hwnd: HWND) -> String {
        let mut buffer = [0u16; 512];
        let len = unsafe { GetWindowTextW(hwnd, &mut buffer) }.max(0) as usize;
        String::from_utf16_lossy(&buffer[..len])
    }

    fn print_window(hwnd: HWND) -> Option<image::RgbaImage> {
        unsafe {
            let mut rect = RECT::default();
            GetWindowRect(hwnd, &mut rect).ok()?;
            let (width, height) = (rect.right - rect.left, rect.bottom - rect.top);
            if width <= 0 || height <= 0 {
                return None;
            }
            let screen = GetDC(None);
            let dc = CreateCompatibleDC(Some(screen));
            let info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: width,
                    biHeight: -height, // top-down rows
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
            let bitmap = CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0).ok();
            let mut result = None;
            if let Some(bitmap) = bitmap {
                let old = SelectObject(dc, bitmap.into());
                // PW_RENDERFULLCONTENT: also GPU-composed content (browsers, Electron).
                if PrintWindow(hwnd, dc, PRINT_WINDOW_FLAGS(2)).as_bool() && !bits.is_null() {
                    let len = (width * height * 4) as usize;
                    let bgra = std::slice::from_raw_parts(bits as *const u8, len);
                    let mut rgba = Vec::with_capacity(len);
                    for px in bgra.chunks_exact(4) {
                        rgba.extend_from_slice(&[px[2], px[1], px[0], 255]);
                    }
                    result = image::RgbaImage::from_raw(width as u32, height as u32, rgba);
                }
                SelectObject(dc, old);
                let _ = DeleteObject(bitmap.into());
            }
            let _ = DeleteDC(dc);
            ReleaseDC(None, screen);
            result.filter(|image| !mostly_black(image))
        }
    }

    /// A failed capture comes back black.
    fn mostly_black(image: &image::RgbaImage) -> bool {
        let pixels = image.pixels().step_by(97);
        let (mut dark, mut total) = (0usize, 0usize);
        for p in pixels {
            total += 1;
            if p[0] < 8 && p[1] < 8 && p[2] < 8 {
                dark += 1;
            }
        }
        total > 0 && dark * 100 >= total * 98
    }

    pub fn capture_playing_app() -> Option<Shot> {
        let peaks = playing_processes().ok()?;
        let (&pid, _) = peaks.iter().max_by(|a, b| a.1.total_cmp(b.1))?;
        let processes = processes();
        // Walk up from the process that owns the audio to one with a window.
        let mut current = pid;
        for _ in 0..5 {
            if let Some(hwnd) = main_window(current) {
                let process = processes
                    .get(&current)
                    .map(|(_, name)| name.trim_end_matches(".exe").to_string())
                    .unwrap_or_default();
                let image = print_window(hwnd)?;
                return Some(Shot { process, title: title(hwnd), image });
            }
            let (parent, _) = processes.get(&current)?;
            if *parent == 0 || *parent == current {
                return None;
            }
            current = *parent;
        }
        None
    }
}

#[cfg(not(windows))]
mod platform {
    pub struct Com;
    pub fn com_init() -> Com {
        Com
    }
    pub fn capture_playing_app() -> Option<super::Shot> {
        None
    }
}

/// For `--screenshot`: one capture now, saved to `path`.
pub fn capture_once(path: &std::path::Path) -> anyhow::Result<String> {
    let _com = platform::com_init();
    let shot = platform::capture_playing_app().ok_or_else(|| anyhow::anyhow!("音を出しているアプリのウィンドウが見つかりません"))?;
    save_jpeg(&shot.image, path)?;
    Ok(format!("{} — {} ({}x{})", shot.process, shot.title, shot.image.width(), shot.image.height()))
}
