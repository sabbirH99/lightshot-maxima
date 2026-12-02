//! Screen-region video recording on macOS: ScreenCaptureKit (picture + system sound), the microphone
//! through CoreAudio (cpal), and a bundled ffmpeg that turns it into an MP4.
//!
//! It mirrors rec.rs (Windows) step for step, so the frontend cannot tell the two apart:
//! overlay region -> `start_recording` -> floating bar + click-through outline (both excluded from
//! the capture) -> `stop_recording` (finishes the MP4, hands sampled thumbnails to the frontend, which
//! builds the frame strip) -> `finish_recording` closes the helper windows.
//!
//! Timing: a pacer thread writes frames and sound on one clock (clock.rs), so the video has a steady
//! frame rate even when the screen stands still, the sound stays in step, and a pause cuts the same time
//! out of both.

use std::{
    collections::VecDeque,
    fs::File,
    io::Write,
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering::{Relaxed, SeqCst}},
        Arc, Mutex,
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

use screencapturekit::{
    cm::CMSampleBufferExt,
    cv::CVPixelBufferLockFlags,
    prelude::*,
};
use serde::Serialize;
use tauri::{ipc::Response, AppHandle, Emitter, Manager, PhysicalPosition, PhysicalSize, State};

use super::{
    clock::RecClock,
    fx::{self, Area, MouseWatch},
    saved, AppState,
};

const BAR_W: f64 = 560.0; // logical px (keep tauri.conf.json in step)
const BAR_H: f64 = 46.0;
const THUMB_EVERY: Duration = Duration::from_millis(250);
const THUMB_MAX_W: u32 = 320;
const SYS_RATE: u32 = 48_000; // system sound: stereo, interleaved f32
const APP_ID: &str = "com.maxima.lightshot";
const FX_TITLE: &str = "lsm-fx"; // the one window of ours that stays in the video

#[derive(Clone)]
pub struct RecCfg {
    pub fps: u32,
    pub cursor: bool,
    pub clip: String,    // "strip" (frame-strip image) or "mp4" (the video file)
    pub quality: String, // video size: "small" | "balanced" | "high"
    pub keep: bool,      // true: save files + copy; false: clipboard only (files are temporary)
    pub ripple: bool,    // show mouse clicks in the video
    pub sys_audio: bool, // record system sound
    pub mic: bool,       // record the microphone
}

impl Default for RecCfg {
    fn default() -> Self {
        Self {
            fps: 30,
            cursor: true,
            clip: "mp4".into(),
            quality: "balanced".into(),
            keep: true,
            ripple: true,
            sys_audio: true,
            mic: false,
        }
    }
}

#[derive(Default)]
pub struct RecState {
    pub recorder: Option<Recorder>,
    pub thumbs: Vec<Thumb>,
    pub cfg: RecCfg,
    /// a recording is being set up right now
    pub starting: bool,
}

pub struct Thumb {
    t_ms: u64,
    w: u32,
    h: u32,
    rgba: Vec<u8>,
}

#[derive(Serialize)]
pub struct RecInfo {
    path: String,
    duration_ms: u64,
    fps: u32,
    w: u32,
    h: u32,
    clip: String,
    size_kb: u64,
    shrunk: bool,
    keep: bool,
    warning: Option<String>,
    thumbs: Vec<ThumbInfo>,
}

fn temp_dir() -> std::path::PathBuf {
    std::env::temp_dir().join("LightshotMaxima")
}

/// Temporary recordings (clipboard-only mode) are removed after a day.
fn clean_temp() {
    if let Ok(rd) = std::fs::read_dir(temp_dir()) {
        for e in rd.flatten() {
            let old = e
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.elapsed().ok())
                .map(|d| d > Duration::from_secs(24 * 3600))
                .unwrap_or(false);
            if old && !e.file_name().to_string_lossy().starts_with(UNSAVED) {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
}

/// Prefix of recordings that could not be saved: the daily clean-up leaves them alone.
const UNSAVED: &str = "unsaved-";

/// Bits per pixel per frame for the built-in encoder (used when ffmpeg is not available).
fn bits_per_pixel(quality: &str) -> f64 {
    match quality {
        "small" => 0.03,
        "high" => 0.10,
        _ => 0.05,
    }
}

/// x264 constant-quality value for the ffmpeg shrink pass (lower = better, bigger).
fn crf(quality: &str) -> &'static str {
    match quality {
        "small" => "28",
        "high" => "20",
        _ => "24",
    }
}

/// Re-encode src into dest with x264 at constant quality: same look, a fraction of the size.
fn shrink(ffmpeg: &std::path::Path, src: &str, dest: &str, quality: &str) -> Result<(), String> {
    let tmp = format!("{dest}.part");
    let out = std::process::Command::new(ffmpeg)
        .args(["-v", "error", "-y", "-i", src, "-c:v", "libx264", "-preset", "veryfast", "-crf"])
        .arg(crf(quality))
        .args(["-pix_fmt", "yuv420p", "-c:a", "copy", "-movflags", "+faststart", "-f", "mp4", &tmp])
        .output()
        .map_err(|e| e.to_string())?;
    if !out.status.success() {
        let _ = std::fs::remove_file(&tmp);
        return Err(String::from_utf8_lossy(&out.stderr).to_string());
    }
    std::fs::rename(&tmp, dest).map_err(|e| e.to_string())
}

/// Writes the finished recording from `src` (temp) into `dir` (shrunk when ffmpeg is available),
/// under a name that is still free. `src` stays unless this succeeds. Returns (path, shrunk, note).
fn save_into(
    src: &str,
    dir: &std::path::Path,
    ffmpeg: Option<&std::path::Path>,
    quality: &str,
) -> Result<(String, bool, Option<String>), String> {
    let name = std::path::Path::new(src).file_name().ok_or("bad path")?.to_string_lossy().to_string();
    let reserved = saved::reserve(dir, &name)?;
    let dest = reserved.to_string_lossy().to_string();
    let mut shrunk = false;
    let mut note = None;
    if let Some(ff) = ffmpeg {
        match shrink(ff, src, &dest, quality) {
            Ok(()) => shrunk = true,
            Err(e) => note = Some(format!("ffmpeg shrink failed, saving original: {e}")),
        }
    }
    if !shrunk {
        // copy+delete: temp and the save folder can be on different drives
        if let Err(e) = std::fs::copy(src, &dest) {
            let _ = std::fs::remove_file(&dest);
            return Err(e.to_string());
        }
    }
    let _ = std::fs::remove_file(src);
    Ok((dest, shrunk, note))
}

struct SaveResult {
    path: String,
    shrunk: bool,
    /// something the user should know (another folder was used, or saving failed)
    warning: Option<String>,
}

/// Saves into `Videos` of the chosen folder, else of the default folder. A recording is never lost:
/// if both fail it stays in the temp folder under a name the daily clean-up leaves alone.
fn save_video(
    src: &str,
    chosen: Option<&std::path::Path>,
    default: &std::path::Path,
    ffmpeg: Option<&std::path::Path>,
    quality: &str,
    mut note: impl FnMut(&str),
) -> SaveResult {
    let mut reason = String::new();
    let mut tried: Vec<std::path::PathBuf> = Vec::new();
    for main in [chosen, Some(default)].into_iter().flatten() {
        let fallback = chosen.is_some_and(|c| c != main);
        let result = saved::ensure(main, saved::Kind::Videos).and_then(|dir| {
            tried.push(dir.clone());
            save_into(src, &dir, ffmpeg, quality)
        });
        match result {
            Ok((path, shrunk, msg)) => {
                if let Some(m) = msg {
                    note(&m);
                }
                let warning = fallback
                    .then(|| format!("Your save folder could not be used ({reason}). Saved in the default folder instead."));
                return SaveResult { path, shrunk, warning };
            }
            Err(e) => {
                note(&format!("could not save into {}: {e}", main.display()));
                reason = e;
            }
        }
    }
    let kept = std::path::Path::new(src);
    let safe = kept.with_file_name(format!(
        "{UNSAVED}{}",
        kept.file_name().unwrap_or_default().to_string_lossy()
    ));
    let path = if std::fs::rename(kept, &safe).is_ok() { safe } else { kept.to_path_buf() };
    SaveResult {
        path: path.to_string_lossy().to_string(),
        shrunk: false,
        warning: Some(format!("Could not save the recording ({reason}). It is still in the temporary folder.")),
    }
}

/// The encoder can hold the file for a moment after finishing.
fn remove_recording(path: &str) -> bool {
    for _ in 0..20 {
        match std::fs::remove_file(path) {
            Ok(()) => return true,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return true,
            Err(_) => std::thread::sleep(Duration::from_millis(50)),
        }
    }
    false
}

fn hide_helpers(app: &AppHandle) {
    for label in ["recbar", "rec-outline", "rec-fx"] {
        if let Some(w) = app.get_webview_window(label) {
            let _ = w.hide();
        }
    }
}

#[derive(Serialize)]
pub struct ThumbInfo {
    t_ms: u64,
    w: u32,
    h: u32,
}

/// Append a line to log.txt in the app config folder (kept small) to diagnose problems in the field.
pub fn log(app: &AppHandle, msg: &str) {
    if let Ok(dir) = app.path().app_config_dir() {
        let _ = std::fs::create_dir_all(&dir);
        let p = dir.join("log.txt");
        if std::fs::metadata(&p).map(|m| m.len() > 200_000).unwrap_or(false) {
            let _ = std::fs::remove_file(&p);
        }
        let secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(p) {
            let _ = writeln!(f, "[{secs}] {msg}");
        }
    }
}

#[tauri::command]
pub fn log_line(app: AppHandle, msg: String) {
    log(&app, &msg);
}

/// Delete a temporary recording (clipboard-only mode). Refuses anything outside the temp folder.
#[tauri::command]
pub fn discard_recording(path: String) {
    let p = PathBuf::from(&path);
    if p.starts_with(temp_dir()) {
        let _ = std::fs::remove_file(p);
    }
}

pub fn norm_quality(q: &str) -> String {
    match q {
        "small" | "high" => q.to_string(),
        _ => "balanced".to_string(),
    }
}

// ---------------------------------------------------------------- ffmpeg

fn ffmpeg_works(p: &Path) -> bool {
    Command::new(p).arg("-version").stdin(Stdio::null()).output().map(|o| o.status.success()).unwrap_or(false)
}

/// The ffmpeg that ships inside the app (Contents/MacOS next to the program, or Contents/Resources),
/// else one on PATH or in the usual Homebrew folders (a GUI app does not inherit the shell PATH).
pub fn find_ffmpeg() -> Option<PathBuf> {
    static FOUND: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    if let Some(p) = FOUND.get() {
        return Some(p.clone());
    }
    let mut cands: Vec<PathBuf> = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            cands.push(dir.join("ffmpeg"));
            cands.push(dir.join("../Resources/ffmpeg"));
            cands.push(dir.join("../Resources/binaries/ffmpeg"));
        }
    }
    cands.extend(["ffmpeg", "/opt/homebrew/bin/ffmpeg", "/usr/local/bin/ffmpeg"].map(PathBuf::from));
    let found = cands.into_iter().find(|p| ffmpeg_works(p));
    if let Some(p) = &found {
        let _ = FOUND.set(p.clone());
    }
    found
}

#[tauri::command]
pub fn ffmpeg_available() -> bool {
    find_ffmpeg().is_some()
}

/// Hardware H.264 when this ffmpeg has it (fast, cool), else x264.
fn has_encoder(ffmpeg: &Path, name: &str) -> bool {
    Command::new(ffmpeg)
        .args(["-hide_banner", "-encoders"])
        .stdin(Stdio::null())
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).contains(name))
        .unwrap_or(false)
}

// ---------------------------------------------------------------- the recording session

struct Frame {
    data: Vec<u8>, // BGRA, rows packed, top row first
    fresh: bool,
}

/// Everything the capture callbacks, the microphone and the pacer thread share.
struct Session {
    clock: RecClock,
    latest: Mutex<Frame>,
    sys_q: Mutex<VecDeque<f32>>,
    mic_q: Mutex<VecDeque<f32>>,
    sys_on: AtomicBool,
    mic_on: AtomicBool,
    sys_failed: AtomicBool,
    mic_failed: AtomicBool,
    stop: AtomicBool,
    thumbs: Mutex<Vec<Thumb>>,
    w: u32,
    h: u32,
    fps: u32,
}

impl Session {
    fn new(cfg: &RecCfg, w: u32, h: u32) -> Self {
        Self {
            clock: RecClock::default(),
            latest: Mutex::new(Frame { data: Vec::new(), fresh: false }),
            sys_q: Mutex::new(VecDeque::new()),
            mic_q: Mutex::new(VecDeque::new()),
            sys_on: AtomicBool::new(cfg.sys_audio),
            mic_on: AtomicBool::new(cfg.mic),
            sys_failed: AtomicBool::new(false),
            mic_failed: AtomicBool::new(false),
            stop: AtomicBool::new(false),
            thumbs: Mutex::new(Vec::new()),
            w,
            h,
            fps: cfg.fps.max(1),
        }
    }
}

/// Receives screen frames and system sound from ScreenCaptureKit.
struct Handler {
    session: Arc<Session>,
}

impl SCStreamOutputTrait for Handler {
    fn did_output_sample_buffer(&self, sample: CMSampleBuffer, kind: SCStreamOutputType) {
        match kind {
            SCStreamOutputType::Screen => self.screen(&sample),
            SCStreamOutputType::Audio => self.sound(&sample),
            _ => {}
        }
    }
}

impl Handler {
    fn screen(&self, sample: &CMSampleBuffer) {
        let Some(pb) = sample.pixel_buffer() else { return };
        let Ok(guard) = pb.lock(CVPixelBufferLockFlags::READ_ONLY) else { return };
        let Some(data) = (unsafe { guard.as_slice() }) else { return };
        let (w, h) = (self.session.w as usize, self.session.h as usize);
        let stride = pb.bytes_per_row();
        if pb.width() < w || pb.height() < h || data.len() < stride * (h - 1) + w * 4 {
            return; // an incomplete frame (the stream is still starting up)
        }
        let mut f = self.session.latest.lock().unwrap();
        f.data.resize(w * h * 4, 0);
        for y in 0..h {
            f.data[y * w * 4..(y + 1) * w * 4].copy_from_slice(&data[y * stride..y * stride + w * 4]);
        }
        f.fresh = true;
        drop(f);
        self.session.clock.start(Instant::now()); // the recording clock starts with the first picture
    }

    /// System sound arrives as 32-bit float, one buffer per channel (planar) or one interleaved buffer.
    fn sound(&self, sample: &CMSampleBuffer) {
        if !self.session.sys_on.load(Relaxed) || self.session.clock.paused() {
            return;
        }
        let Ok(list) = sample.audio_buffer_list() else { return };
        let floats = |b: &[u8]| -> Vec<f32> {
            b.chunks_exact(4).map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect()
        };
        let mut out: Vec<f32> = Vec::new();
        match list.num_buffers() {
            0 => {}
            1 => {
                let b = list.get(0).unwrap();
                let v = floats(b.data());
                if b.number_channels >= 2 {
                    out = v; // interleaved stereo
                } else {
                    out = v.iter().flat_map(|s| [*s, *s]).collect(); // mono -> stereo
                }
            }
            _ => {
                let l = floats(list.get(0).unwrap().data());
                let r = floats(list.get(1).unwrap().data());
                out.reserve(l.len() * 2);
                for i in 0..l.len().min(r.len()) {
                    out.push(l[i]);
                    out.push(r[i]);
                }
            }
        }
        let mut q = self.session.sys_q.lock().unwrap();
        q.extend(out);
        // never hoard more than a few seconds if the pacer stalls
        let cap = (SYS_RATE as usize) * 2 * 4;
        while q.len() > cap {
            q.pop_front();
        }
    }
}

/// The microphone through CoreAudio. Mono f32 at the device's own rate.
struct Mic {
    _stream: cpal::Stream,
    rate: u32,
}

fn start_mic(session: Arc<Session>) -> Result<Mic, String> {
    use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
    let device = cpal::default_host().default_input_device().ok_or("no microphone found")?;
    let cfg = device.default_input_config().map_err(|e| e.to_string())?;
    let channels = cfg.channels() as usize;
    let rate = cfg.sample_rate().0;
    let format = cfg.sample_format();
    let config: cpal::StreamConfig = cfg.into();
    let push = move |mono: Vec<f32>| {
        if !session.mic_on.load(Relaxed) || session.clock.paused() {
            return;
        }
        let mut q = session.mic_q.lock().unwrap();
        q.extend(mono);
        let cap = rate as usize * 4;
        while q.len() > cap {
            q.pop_front();
        }
    };
    let err = |e: cpal::StreamError| eprintln!("microphone: {e}");
    let stream = match format {
        cpal::SampleFormat::F32 => device.build_input_stream(
            &config,
            move |d: &[f32], _: &_| push(d.chunks(channels.max(1)).map(|c| c.iter().sum::<f32>() / c.len() as f32).collect()),
            err,
            None,
        ),
        cpal::SampleFormat::I16 => device.build_input_stream(
            &config,
            move |d: &[i16], _: &_| {
                push(d.chunks(channels.max(1)).map(|c| c.iter().map(|s| *s as f32 / 32768.0).sum::<f32>() / c.len() as f32).collect())
            },
            err,
            None,
        ),
        cpal::SampleFormat::U16 => device.build_input_stream(
            &config,
            move |d: &[u16], _: &_| {
                push(
                    d.chunks(channels.max(1))
                        .map(|c| c.iter().map(|s| (*s as f32 - 32768.0) / 32768.0).sum::<f32>() / c.len() as f32)
                        .collect(),
                )
            },
            err,
            None,
        ),
        other => return Err(format!("unsupported microphone format {other:?}")),
    }
    .map_err(|e| e.to_string())?;
    stream.play().map_err(|e| e.to_string())?;
    Ok(Mic { _stream: stream, rate })
}

/// ScreenCaptureKit streams are used from the thread that stops them, not shared; keeping one in the
/// app state is fine as long as it is only touched through the recorder lock.
struct SendStream(SCStream);
unsafe impl Send for SendStream {}

struct SendMic(Option<Mic>);
unsafe impl Send for SendMic {}

pub struct Recorder {
    stream: SendStream,
    mic: SendMic,
    session: Arc<Session>,
    pacer: Option<JoinHandle<Result<(), String>>>,
    ffmpeg_path: PathBuf,
    path: String,
    w: u32,
    h: u32,
    fps: u32,
    clip: String,
    quality: String,
    mouse: Option<MouseWatch>,
    mic_rate: u32,
    parts: Parts,
}

struct Parts {
    video: PathBuf,
    sys: PathBuf,
    mic: PathBuf,
}

/// Writes frames and sound on the recording clock until `stop` is set; then closes the video pipe.
fn pace(session: Arc<Session>, mut video: ChildStdin, mut child: Child, parts: (PathBuf, PathBuf), mic_rate: u32) -> Result<(), String> {
    let mut sys_file = File::create(&parts.0).map_err(|e| e.to_string())?;
    let mut mic_file = File::create(&parts.1).map_err(|e| e.to_string())?;
    let (mut frames, mut sys_written, mut mic_written) = (0u64, 0u64, 0u64);
    let mut last_thumb: Option<Duration> = None;
    let step = Duration::from_micros(1_000_000 / session.fps as u64);
    let mut last_paused = false;
    let result = loop {
        let stopping = session.stop.load(SeqCst);
        let now = Instant::now();
        if session.clock.started().is_some() {
            let paused = session.clock.paused();
            if paused {
                // pausing leaves nothing behind in the queues
                session.sys_q.lock().unwrap().clear();
                session.mic_q.lock().unwrap().clear();
            }
            last_paused = paused;
            if !paused {
                let active = session.clock.active(now);
                let secs = active.as_secs_f64();
                // picture
                let want = (secs * session.fps as f64) as u64;
                if frames < want {
                    let frame = {
                        let mut f = session.latest.lock().unwrap();
                        f.fresh = false;
                        f.data.clone()
                    };
                    if !frame.is_empty() {
                        while frames < want {
                            if video.write_all(&frame).is_err() {
                                break;
                            }
                            frames += 1;
                        }
                        if last_thumb.map_or(true, |t| active.saturating_sub(t) >= THUMB_EVERY) {
                            last_thumb = Some(active);
                            session.thumbs.lock().unwrap().push(thumbnail(&frame, session.w as usize, session.h as usize, active));
                        }
                    }
                }
                // sound: whatever arrived, padded with silence only when it falls well behind
                let feed = |q: &Mutex<VecDeque<f32>>, file: &mut File, written: &mut u64, rate: u32, ch: u64, on: bool| {
                    let target = (secs * rate as f64) as u64 * ch;
                    if *written >= target {
                        return;
                    }
                    let need = (target - *written) as usize;
                    let mut buf: Vec<f32> = Vec::with_capacity(need);
                    {
                        let mut q = q.lock().unwrap();
                        if on {
                            let take = need.min(q.len());
                            buf.extend(q.drain(..take));
                        } else {
                            q.clear();
                        }
                    }
                    let lag = (rate as u64 * ch * 15 / 100) as usize; // 150 ms
                    if buf.len() + lag < need || !on {
                        buf.resize(need, 0.0);
                    }
                    let bytes: Vec<u8> = buf.iter().flat_map(|s| s.to_le_bytes()).collect();
                    if file.write_all(&bytes).is_ok() {
                        *written += buf.len() as u64;
                    }
                };
                feed(&session.sys_q, &mut sys_file, &mut sys_written, SYS_RATE, 2, session.sys_on.load(Relaxed));
                feed(&session.mic_q, &mut mic_file, &mut mic_written, mic_rate, 1, session.mic_on.load(Relaxed));
            }
        }
        if stopping {
            break Ok(());
        }
        std::thread::sleep(step.min(Duration::from_millis(20)));
    };
    let _ = last_paused;
    drop(video); // end of input: ffmpeg finishes the file
    let status = child.wait().map_err(|e| e.to_string())?;
    result.and_then(|_| if status.success() { Ok(()) } else { Err("the video encoder failed".to_string()) })
}

/// Small RGBA copy for the frame strip (the picture is BGRA, top row first).
fn thumbnail(bgra: &[u8], w: usize, h: usize, at: Duration) -> Thumb {
    let tw = (THUMB_MAX_W as usize).min(w).max(1);
    let th = (h * tw / w.max(1)).max(1);
    let mut rgba = vec![255u8; tw * th * 4];
    for ty in 0..th {
        let srow = (ty * h / th) * w;
        for tx in 0..tw {
            let si = (srow + tx * w / tw) * 4;
            let di = (ty * tw + tx) * 4;
            rgba[di] = bgra[si + 2];
            rgba[di + 1] = bgra[si + 1];
            rgba[di + 2] = bgra[si];
        }
    }
    Thumb { t_ms: at.as_millis() as u64, w: tw as u32, h: th as u32, rgba }
}

/// Joins the picture and the two sound tracks into the final MP4.
fn mux(ffmpeg: &Path, parts: &Parts, mic_rate: u32, out: &str) -> Result<(), String> {
    let o = Command::new(ffmpeg)
        .args(["-v", "error", "-y", "-i"])
        .arg(&parts.video)
        .args(["-f", "f32le", "-ar", &SYS_RATE.to_string(), "-ac", "2", "-i"])
        .arg(&parts.sys)
        .args(["-f", "f32le", "-ar", &mic_rate.to_string(), "-ac", "1", "-i"])
        .arg(&parts.mic)
        .args([
            "-filter_complex",
            "[1:a]aresample=48000[s];[2:a]aresample=48000,pan=stereo|c0=c0|c1=c0[m];[s][m]amix=inputs=2:duration=longest:normalize=0[a]",
            "-map", "0:v", "-map", "[a]", "-c:v", "copy", "-c:a", "aac", "-b:a", "160k", "-movflags", "+faststart",
        ])
        .arg(out)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| e.to_string())?;
    if o.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&o.stderr).to_string())
    }
}

// ---------------------------------------------------------------- start

/// Runs off the main thread, so the helper windows can appear and animate while it works.
#[tauri::command]
pub async fn start_recording(app: AppHandle, x: f64, y: f64, w: f64, h: f64, stamp: String) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        {
            let state = app.state::<AppState>();
            let mut st = state.rec.lock().unwrap();
            if st.starting || st.recorder.is_some() {
                return Err("already recording".to_string());
            }
            st.starting = true;
        }
        let result = begin_recording(&app, x, y, w, h, stamp);
        app.state::<AppState>().rec.lock().unwrap().starting = false;
        if result.is_err() {
            let _ = app.emit_to("rec-outline", "rec-anim", false);
            let _ = app.emit_to("recbar", "rec-reset", ());
            hide_helpers(&app);
        }
        result
    })
    .await
    .map_err(|e| e.to_string())?
}

fn begin_recording(app: &AppHandle, x: f64, y: f64, w: f64, h: f64, stamp: String) -> Result<(), String> {
    let pressed = Instant::now();
    let state = app.state::<AppState>();
    let (min_x, min_y, _, _) = *state.bounds.lock().unwrap();
    let (cx, cy) = (x + w / 2.0, y + h / 2.0);

    // which monitor holds the region (its center decides), and that monitor's rect
    let mon_rect = {
        let shots = state.capture.lock().unwrap();
        let s = shots
            .iter()
            .find(|s| cx >= s.x as f64 && cx < (s.x + s.w as i32) as f64 && cy >= s.y as f64 && cy < (s.y + s.h as i32) as f64)
            .ok_or("region is not on a monitor")?;
        (s.x, s.y, s.w, s.h)
    };

    // region relative to that monitor, clamped, with even sizes (H.264 needs them)
    let (mx, my, mw, mh) = mon_rect;
    let sx = (x - mx as f64).max(0.0) as u32;
    let sy = (y - my as f64).max(0.0) as u32;
    let ex = ((x + w - mx as f64).min(mw as f64)).max(0.0) as u32;
    let ey = ((y + h - my as f64).min(mh as f64)).max(0.0) as u32;
    if ex <= sx || ey <= sy {
        return Err("region too small".into());
    }
    let cw = (ex - sx) & !1;
    let ch = (ey - sy) & !1;
    if cw < 16 || ch < 16 {
        return Err("region too small to record".into());
    }

    let cfg = state.rec.lock().unwrap().cfg.clone();
    let ffmpeg = find_ffmpeg().ok_or("ffmpeg was not found inside the app. Reinstall Lightshot Maxima.")?;

    clean_temp();
    let dir = temp_dir();
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let safe: String = stamp.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-').collect();
    let path = dir.join(format!("rec-{safe}.mp4")).to_string_lossy().to_string();
    let parts = Parts {
        video: dir.join(format!("rec-{safe}.video.mp4")),
        sys: dir.join(format!("rec-{safe}.sys.f32")),
        mic: dir.join(format!("rec-{safe}.mic.f32")),
    };

    let outline = app.get_webview_window("rec-outline").ok_or("outline window missing")?;
    let bar = app.get_webview_window("recbar").ok_or("bar window missing")?;

    // make sure the overlay is really gone before the first frame is taken
    if let Some(o) = app.get_webview_window("overlay") {
        let _ = o.hide();
        let _ = o.is_visible();
    }
    fx::wait_for_compositor();
    let overlay_gone = pressed.elapsed();

    if *state.sounds.lock().unwrap() {
        play(Cue::Record);
    }

    // helper windows come up at once (feedback while the capture starts). Outline and bar are
    // excluded from capture, so they never appear in the video.
    let abs_x = min_x + mx + sx as i32;
    let abs_y = min_y + my + sy as i32;
    let _ = outline.set_content_protected(true);
    let _ = outline.set_ignore_cursor_events(true);
    let _ = outline.set_position(PhysicalPosition::new(abs_x, abs_y));
    let _ = outline.set_size(PhysicalSize::new(cw, ch));
    let _ = outline.show();
    let sf = outline.scale_factor().unwrap_or(1.0);
    let (bw, bh) = ((BAR_W * sf) as i32, (BAR_H * sf) as i32);

    if let Some(w) = app.get_webview_window("rec-fx") {
        let _ = w.set_title(FX_TITLE);
        let _ = w.set_ignore_cursor_events(true);
        let _ = w.set_position(PhysicalPosition::new(abs_x, abs_y));
        let _ = w.set_size(PhysicalSize::new(cw, ch));
        let _ = w.show();
        let a = app.clone();
        let _ = app.run_on_main_thread(move || fx::set_blocking(&a, false));
        let _ = app.emit_to("rec-fx", "rec-fx-reset", ());
    }

    let mon_abs_x = min_x + mx;
    let mon_abs_y = min_y + my;
    let mut bar_x = abs_x + cw as i32 / 2 - bw / 2;
    bar_x = bar_x.clamp(mon_abs_x, (mon_abs_x + mw as i32 - bw).max(mon_abs_x));
    let gap = (10.0 * sf) as i32;
    let mut bar_y = abs_y + ch as i32 + gap;
    if bar_y + bh > mon_abs_y + mh as i32 {
        bar_y = abs_y - bh - gap;
        if bar_y < mon_abs_y {
            bar_y = abs_y + ch as i32 - bh - gap;
        }
    }
    let _ = bar.set_content_protected(true);
    let _ = bar.set_position(PhysicalPosition::new(bar_x, bar_y));
    let _ = bar.set_size(PhysicalSize::new(bw as u32, bh as u32));
    let _ = bar.show();
    let b = bar.clone();
    let _ = app.run_on_main_thread(move || fx::raise(&b));
    let _ = app.emit_to("recbar", "rec-show", ());
    let _ = app.emit_to("rec-outline", "rec-anim", true);

    // ---- the capture: which display, which part of it, which of our windows to leave out
    std::thread::sleep(Duration::from_millis(80)); // let the helper windows register with the system
    let content = SCShareableContent::get().map_err(|e| screen_permission_hint(&e.to_string()))?;
    let mon_px = (min_x + mx, min_y + my);
    let scale = app
        .available_monitors()
        .ok()
        .and_then(|ms| ms.into_iter().find(|m| m.position().x == mon_px.0 && m.position().y == mon_px.1))
        .map(|m| m.scale_factor())
        .unwrap_or(sf);
    let (px, py) = (mon_px.0 as f64 / scale, mon_px.1 as f64 / scale);
    let displays = content.displays();
    let display = displays
        .iter()
        .find(|d| {
            let f = d.frame();
            (f.origin.x - px).abs() < 2.0 && (f.origin.y - py).abs() < 2.0
        })
        .or_else(|| displays.first())
        .ok_or("no display found")?;
    // the part of that display to record, in points, relative to the display's own corner
    let region = CGRect::new((abs_x - mon_px.0) as f64 / scale, (abs_y - mon_px.1) as f64 / scale, cw as f64 / scale, ch as f64 / scale);
    let windows = content.windows();
    let ours: Vec<&SCWindow> = windows
        .iter()
        .filter(|win| {
            win.owning_application().is_some_and(|a| a.bundle_identifier() == APP_ID)
                && win.title().as_deref() != Some(FX_TITLE)
        })
        .collect();
    let filter = SCContentFilter::create()
        .with_display(display)
        .with_excluding_windows(&ours)
        .build()
        .map_err(|e| e.to_string())?;
    let interval = CMTime::new(1, cfg.fps.max(1) as i32);
    let config = SCStreamConfiguration::new()
        .with_width(cw)
        .with_height(ch)
        .with_source_rect(region)
        .with_pixel_format(PixelFormat::BGRA)
        .with_shows_cursor(cfg.cursor)
        .with_minimum_frame_interval(&interval)
        .with_queue_depth(6)
        .with_captures_audio(true)
        .with_sample_rate(SYS_RATE as i32)
        .with_channel_count(2)
        .with_excludes_current_process_audio(true);

    let session = Arc::new(Session::new(&cfg, cw, ch));

    // ---- the encoder (reads raw pictures from a pipe)
    let hw = has_encoder(&ffmpeg, "h264_videotoolbox");
    let bpp = bits_per_pixel(&cfg.quality).max(0.07); // the final pass shrinks it, so record generously
    let bitrate = ((cw as f64 * ch as f64 * cfg.fps as f64 * bpp) as u64).clamp(2_000_000, 40_000_000);
    let mut cmd = Command::new(&ffmpeg);
    cmd.args(["-v", "error", "-y", "-f", "rawvideo", "-pixel_format", "bgra", "-video_size"])
        .arg(format!("{cw}x{ch}"))
        .args(["-framerate"])
        .arg(cfg.fps.to_string())
        .args(["-i", "pipe:0", "-an"]);
    if hw {
        cmd.args(["-c:v", "h264_videotoolbox", "-b:v"]).arg(bitrate.to_string());
    } else {
        cmd.args(["-c:v", "libx264", "-preset", "veryfast", "-crf", "18"]);
    }
    cmd.args(["-pix_fmt", "yuv420p", "-movflags", "+faststart"])
        .arg(&parts.video)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut child = cmd.spawn().map_err(|e| format!("could not start ffmpeg: {e}"))?;
    let video = child.stdin.take().ok_or("ffmpeg has no input pipe")?;

    // ---- the microphone (optional: a missing or blocked microphone never stops the recording)
    let mic = if cfg.mic {
        match start_mic(session.clone()) {
            Ok(m) => Some(m),
            Err(e) => {
                log(app, &format!("microphone: {e}"));
                session.mic_failed.store(true, SeqCst);
                None
            }
        }
    } else {
        None
    };
    let mic_rate = mic.as_ref().map_or(48_000, |m| m.rate);

    let mut stream = SCStream::new(&filter, &config).map_err(|e| e.to_string())?;
    stream
        .add_output_handler(Handler { session: session.clone() }, SCStreamOutputType::Screen)
        .map_err(|e| e.to_string())?;
    stream
        .add_output_handler(Handler { session: session.clone() }, SCStreamOutputType::Audio)
        .map_err(|e| e.to_string())?;
    stream.start_capture().map_err(|e| screen_permission_hint(&e.to_string()))?;
    let capture_started = pressed.elapsed();

    let pacer = {
        let (s, p, m) = (session.clone(), (parts.sys.clone(), parts.mic.clone()), mic_rate);
        std::thread::spawn(move || pace(s, video, child, p, m))
    };

    let mouse = Some(MouseWatch::start(
        app.clone(),
        Area { x: abs_x, y: abs_y, w: cw as i32, h: ch as i32 },
        Area { x: bar_x, y: bar_y, w: bw, h: bh },
        cfg.ripple,
    ));

    state.rec.lock().unwrap().recorder = Some(Recorder {
        stream: SendStream(stream),
        mic: SendMic(mic),
        session,
        pacer: Some(pacer),
        ffmpeg_path: ffmpeg,
        path,
        w: cw,
        h: ch,
        fps: cfg.fps,
        clip: cfg.clip,
        quality: cfg.quality,
        mouse,
        mic_rate,
        parts,
    });
    log(
        app,
        &format!("recording started: {cw}x{ch} fps={} hw={hw} overlay gone {overlay_gone:?}, capturing {capture_started:?}", cfg.fps),
    );
    let _ = app.emit_to("recbar", "rec-started", ());
    Ok(())
}

/// macOS asks for Screen Recording permission the first time; a refusal comes back as a vague error.
fn screen_permission_hint(e: &str) -> String {
    format!("Screen recording was not allowed ({e}). Open System Settings > Privacy & Security > Screen & System Audio Recording, switch Lightshot Maxima on, then quit and reopen the app.")
}

// ---------------------------------------------------------------- stop

/// Stops capture, microphone and the pacer, then builds the final MP4.
fn end_recording(rec: &mut Recorder) -> Result<Vec<Thumb>, String> {
    let _ = rec.stream.0.stop_capture();
    rec.mic.0 = None; // closes the microphone
    rec.session.stop.store(true, SeqCst);
    let pace = rec.pacer.take().ok_or("recording already ended")?.join().map_err(|_| "recording thread crashed".to_string())?;
    let thumbs = std::mem::take(&mut *rec.session.thumbs.lock().unwrap());
    pace?;
    mux(&rec.ffmpeg_path, &rec.parts, rec.mic_rate, &rec.path)?;
    Ok(thumbs)
}

fn remove_parts(p: &Parts) {
    for f in [&p.video, &p.sys, &p.mic] {
        let _ = std::fs::remove_file(f);
    }
}

/// async + spawn_blocking: stopping, joining the sound and the ffmpeg passes can take a few seconds
/// and must not freeze the app's event loop.
#[tauri::command]
pub async fn stop_recording(app: AppHandle, keep: Option<bool>) -> Result<RecInfo, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        let mut rec = state.rec.lock().unwrap().recorder.take().ok_or("not recording")?;
        let keep = keep.unwrap_or_else(|| state.rec.lock().unwrap().cfg.keep);
        let duration_ms = rec.session.clock.active(Instant::now()).as_millis() as u64;
        let mouse = rec.mouse.take();
        end_effects(&app, mouse);
        let failed = (rec.session.sys_failed.load(Relaxed), rec.session.mic_failed.load(Relaxed));
        let sounds = *state.sounds.lock().unwrap();
        let result = end_recording(&mut rec);
        remove_parts(&rec.parts);
        if sounds {
            play(Cue::End); // only after capture is closed, so it can never be in the file
        }
        let thumbs = result?;
        log(&app, &format!("sound failed (system, mic): {failed:?}"));

        let mut path = rec.path.clone();
        let mut shrunk = false;
        let mut warning = None;
        if keep {
            let chosen = state.save_dir.lock().unwrap().clone();
            let default = saved::default_main(&app).unwrap_or_else(|_| temp_dir());
            let ff = Some(rec.ffmpeg_path.as_path());
            let result = save_video(&rec.path, chosen.as_deref(), &default, ff, &rec.quality, |m| log(&app, m));
            path = result.path;
            shrunk = result.shrunk;
            warning = result.warning;
            saved::begin(&app, path.clone().into(), warning.clone());
        }
        let size_kb = std::fs::metadata(&path).map(|m| m.len() / 1024).unwrap_or(0);
        log(&app, &format!("recording stopped: keep={keep} {size_kb} KB, shrunk={shrunk}, thumbs={}", thumbs.len()));

        let infos = thumbs.iter().map(|t| ThumbInfo { t_ms: t.t_ms, w: t.w, h: t.h }).collect();
        state.rec.lock().unwrap().thumbs = thumbs;
        Ok(RecInfo {
            path,
            duration_ms,
            fps: rec.fps,
            w: rec.w,
            h: rec.h,
            clip: rec.clip.clone(),
            size_kb,
            shrunk,
            keep,
            warning,
            thumbs: infos,
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Ends highlight mode and the effects window, and lets the red outline ease out.
fn end_effects(app: &AppHandle, mouse: Option<MouseWatch>) {
    drop(mouse);
    if let Some(w) = app.get_webview_window("rec-fx") {
        let _ = w.hide();
    }
    let _ = app.emit_to("rec-outline", "rec-anim", false);
}

/// Throws the recording away: nothing is saved or copied, the clipboard is not touched.
#[tauri::command]
pub async fn cancel_recording(app: AppHandle) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        let mut rec = state.rec.lock().unwrap().recorder.take().ok_or("not recording")?;
        let mouse = rec.mouse.take();
        end_effects(&app, mouse);
        let sounds = *state.sounds.lock().unwrap();
        let _ = rec.stream.0.stop_capture();
        rec.mic.0 = None;
        rec.session.stop.store(true, SeqCst);
        if let Some(p) = rec.pacer.take() {
            let _ = p.join();
        }
        if sounds {
            play(Cue::End);
        }
        remove_parts(&rec.parts);
        let removed = remove_recording(&rec.path);
        log(&app, &format!("recording cancelled: removed={removed}"));
        if removed {
            Ok(())
        } else {
            Err("the temporary file could not be deleted (it is removed within a day)".to_string())
        }
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub fn get_thumb(state: State<AppState>, index: usize) -> Result<Response, String> {
    state
        .rec
        .lock()
        .unwrap()
        .thumbs
        .get(index)
        .map(|t| Response::new(t.rgba.clone()))
        .ok_or_else(|| "no thumbnail".to_string())
}

#[tauri::command]
pub fn finish_recording(app: AppHandle, state: State<AppState>) {
    {
        let mut st = state.rec.lock().unwrap();
        if st.starting || st.recorder.is_some() {
            return; // a new recording already owns these windows
        }
        st.thumbs.clear();
    }
    hide_helpers(&app);
}

/// Puts a file on the clipboard so it pastes into Finder, Mail, Slack and so on.
#[tauri::command]
pub fn copy_file(path: String) -> Result<(), String> {
    let escaped = path.replace('\\', "\\\\").replace('"', "\\\"");
    let script = format!("set the clipboard to (POSIX file \"{escaped}\")");
    let out = Command::new("osascript").args(["-e", &script]).output().map_err(|e| e.to_string())?;
    out.status.success().then_some(()).ok_or_else(|| String::from_utf8_lossy(&out.stderr).to_string())
}

// ---------------------------------------------------------------- settings

#[derive(Serialize)]
pub struct RecSettings {
    fps: u32,
    cursor: bool,
    clip: String,
    quality: String,
    keep: bool,
    ripple: bool,
    sysaudio: bool,
    mic: bool,
}

#[tauri::command]
pub fn get_rec_settings(state: State<AppState>) -> RecSettings {
    let c = state.rec.lock().unwrap().cfg.clone();
    RecSettings {
        fps: c.fps,
        cursor: c.cursor,
        clip: c.clip,
        quality: c.quality,
        keep: c.keep,
        ripple: c.ripple,
        sysaudio: c.sys_audio,
        mic: c.mic,
    }
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub fn set_rec_settings(
    app: AppHandle,
    state: State<AppState>,
    fps: u32,
    cursor: bool,
    clip: String,
    quality: String,
    keep: bool,
    ripple: bool,
    sysaudio: bool,
    mic: bool,
) {
    state.rec.lock().unwrap().cfg = RecCfg {
        fps: if fps == 60 { 60 } else { 30 },
        cursor,
        clip: if clip == "mp4" { "mp4".into() } else { "strip".into() },
        quality: norm_quality(&quality),
        keep,
        ripple,
        sys_audio: sysaudio,
        mic,
    };
    super::save_config(&app);
}

/// State of the two audio buttons on the recording bar.
#[derive(Serialize)]
pub struct RecAudio {
    sys: bool,
    mic: bool,
    sys_failed: bool,
    mic_failed: bool,
}

#[tauri::command]
pub fn get_rec_audio(state: State<AppState>) -> RecAudio {
    let st = state.rec.lock().unwrap();
    let live = st.recorder.as_ref().map(|r| &r.session);
    RecAudio {
        sys: st.cfg.sys_audio,
        mic: st.cfg.mic,
        sys_failed: live.is_some_and(|s| s.sys_failed.load(Relaxed)),
        mic_failed: live.is_some_and(|s| s.mic_failed.load(Relaxed)),
    }
}

/// Live mute/unmute from the recording bar; the choice is remembered.
#[tauri::command]
pub fn set_rec_audio(app: AppHandle, state: State<AppState>, source: String, on: bool) {
    {
        let mut st = state.rec.lock().unwrap();
        let is_mic = source == "mic";
        if is_mic {
            st.cfg.mic = on;
        } else {
            st.cfg.sys_audio = on;
        }
        if let Some(r) = st.recorder.as_ref() {
            if is_mic { &r.session.mic_on } else { &r.session.sys_on }.store(on, Relaxed);
        }
    }
    super::save_config(&app);
}

/// Pause or resume. Paused time is cut out of the video and its sound.
#[tauri::command]
pub fn set_recording_paused(app: AppHandle, state: State<AppState>, paused: bool) -> Result<(), String> {
    {
        let st = state.rec.lock().unwrap();
        let rec = st.recorder.as_ref().ok_or("not recording")?;
        rec.session.clock.set_paused(paused, Instant::now());
        if let Some(m) = &rec.mouse {
            m.set_paused(paused);
        }
    }
    let _ = app.emit_to("rec-outline", "rec-paused", paused);
    Ok(())
}

/// Arm or cancel highlight mode (the next drag over the region draws a box into the video).
#[tauri::command]
pub fn set_highlight(state: State<AppState>, on: bool) -> bool {
    let st = state.rec.lock().unwrap();
    match st.recorder.as_ref().and_then(|r| r.mouse.as_ref()) {
        Some(m) => {
            let on = on && !m.paused();
            m.arm(on);
            on
        }
        None => false,
    }
}

/// The effects window got a mouse press while highlight mode was on (see `MouseWatch::check_seen`).
#[tauri::command]
pub fn highlight_pointer(state: State<AppState>) {
    if let Some(m) = state.rec.lock().unwrap().recorder.as_ref().and_then(|r| r.mouse.as_ref()) {
        m.check_seen();
    }
}

pub fn is_recording(app: &AppHandle) -> bool {
    app.state::<AppState>().rec.lock().unwrap().recorder.is_some()
}

pub fn is_starting(app: &AppHandle) -> bool {
    app.state::<AppState>().rec.lock().unwrap().starting
}

// ---------------------------------------------------------------- start / end sounds

#[derive(Clone, Copy)]
enum Cue {
    /// recording start: two gentle rising notes
    Record,
    /// recording over: two falling notes with a softer, longer tail
    End,
}

const RATE: u32 = 48_000;

fn note(out: &mut Vec<f32>, f0: f32, f1: f32, ms: u32, decay_ms: f32, level: f32) {
    let n = (RATE * ms / 1000) as usize;
    let mut phase = 0.0f32;
    for i in 0..n {
        let t = i as f32 / RATE as f32;
        let k = i as f32 / n as f32;
        phase += std::f32::consts::TAU * (f0 + (f1 - f0) * k) / RATE as f32;
        let attack = (t / 0.006).min(1.0);
        let release = ((n - i) as f32 / (RATE as f32 * 0.012)).min(1.0);
        out.push(phase.sin() * level * attack * release * (-t * 1000.0 / decay_ms).exp());
    }
}

fn samples(cue: Cue) -> Vec<f32> {
    let mut s = Vec::new();
    match cue {
        Cue::Record => {
            note(&mut s, 660.0, 660.0, 70, 40.0, 0.07);
            note(&mut s, 990.0, 990.0, 110, 40.0, 0.07);
        }
        Cue::End => {
            note(&mut s, 880.0, 880.0, 80, 45.0, 0.065);
            note(&mut s, 587.0, 587.0, 160, 60.0, 0.065);
        }
    }
    s
}

/// Plays a cue through the system sound player; never blocks and never fails loudly.
fn play(cue: Cue) {
    std::thread::spawn(move || {
        let pcm: Vec<u8> = samples(cue).iter().flat_map(|v| ((v.clamp(-1.0, 1.0) * 32767.0) as i16).to_le_bytes()).collect();
        let mut wav = Vec::with_capacity(44 + pcm.len());
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(36 + pcm.len() as u32).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
        wav.extend_from_slice(&1u16.to_le_bytes()); // mono
        wav.extend_from_slice(&RATE.to_le_bytes());
        wav.extend_from_slice(&(RATE * 2).to_le_bytes());
        wav.extend_from_slice(&2u16.to_le_bytes());
        wav.extend_from_slice(&16u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&(pcm.len() as u32).to_le_bytes());
        wav.extend_from_slice(&pcm);
        let name = match cue {
            Cue::Record => "cue-record.wav",
            Cue::End => "cue-end.wav",
        };
        let path = std::env::temp_dir().join("LightshotMaxima").join(name);
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if std::fs::write(&path, wav).is_ok() {
            let _ = Command::new("afplay").arg(&path).status();
        }
    });
}
