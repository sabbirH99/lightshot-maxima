//! Screen-region video recording (Windows Graphics Capture + Media Foundation H.264 encoder).
//!
//! Flow: overlay region -> `start_recording` -> floating bar + click-through outline (both excluded
//! from capture) -> `stop_recording` (finishes the MP4, hands sampled thumbnails to the frontend,
//! which builds the frame strip) -> `finish_recording` closes the helper windows.

use std::{
    sync::{atomic::Ordering::Relaxed, Arc, Mutex},
    thread::JoinHandle,
    time::{Duration, Instant},
};

use serde::Serialize;
use tauri::{ipc::Response, AppHandle, Emitter, Manager, PhysicalPosition, PhysicalSize, State};
use windows_capture::{
    capture::{CaptureControl, Context, GraphicsCaptureApiHandler},
    encoder::{
        AudioSettingsBuilder, ContainerSettingsBuilder, VideoEncoder, VideoEncoderError,
        VideoSettingsBuilder, VideoSettingsSubType,
    },
    frame::Frame,
    graphics_capture_api::InternalCaptureControl,
    monitor::Monitor,
    settings::{
        ColorFormat, CursorCaptureSettings, DirtyRegionSettings, DrawBorderSettings,
        MinimumUpdateIntervalSettings, SecondaryWindowSettings, Settings,
    },
};

use super::{
    audio::{self, AudioCtl, AudioStats, AudioThread},
    fx::{self, Area, MouseWatch},
    saved,
    sound::{self, Cue},
    AppState,
};

type Err = Box<dyn std::error::Error + Send + Sync>;

const OUTLINE_PAD: i32 = 0; // the glow is drawn INSIDE the region (that window is excluded from capture)
const BAR_W: f64 = 560.0; // logical px (keep tauri.conf.json in step)
const BAR_H: f64 = 46.0;
const THUMB_EVERY_TICKS: i64 = 2_500_000; // 250 ms in 100 ns units
const THUMB_MAX_W: u32 = 320;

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
        use std::io::Write;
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
    let p = std::path::PathBuf::from(&path);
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

fn ffmpeg_works(p: &std::path::Path) -> bool {
    use std::os::windows::process::CommandExt;
    std::process::Command::new(p)
        .arg("-version")
        .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

pub fn find_ffmpeg() -> Option<std::path::PathBuf> {
    // asking costs a process start (~40 ms), so a found ffmpeg is remembered
    static FOUND: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();
    if let Some(p) = FOUND.get().filter(|p| p.as_os_str() == "ffmpeg" || p.exists()) {
        return Some(p.clone());
    }
    let mut cands = vec![std::path::PathBuf::from("ffmpeg")];
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        cands.push(std::path::PathBuf::from(local).join("Microsoft/WinGet/Links/ffmpeg.exe"));
    }
    let found = cands.into_iter().find(|p| ffmpeg_works(p));
    if let Some(p) = &found {
        let _ = FOUND.set(p.clone());
    }
    found
}

/// Re-encode src into dest with x264 at constant quality: same look, a fraction of the size.
fn shrink(ffmpeg: &std::path::Path, src: &str, dest: &str, quality: &str) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    let tmp = format!("{dest}.part");
    let out = std::process::Command::new(ffmpeg)
        .args(["-v", "error", "-y", "-i", src, "-c:v", "libx264", "-preset", "veryfast", "-crf"])
        .arg(crf(quality))
        .args(["-pix_fmt", "yuv420p", "-c:a", "copy", "-movflags", "+faststart", "-f", "mp4", &tmp])
        .creation_flags(0x0800_0000)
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

/// Prefix of recordings that could not be saved: the daily clean-up leaves them alone.
const UNSAVED: &str = "unsaved-";

pub struct Thumb {
    t_ms: u64,
    w: u32,
    h: u32,
    rgba: Vec<u8>,
}

struct Flags {
    sx: u32,
    sy: u32,
    ex: u32,
    ey: u32,
    out: SharedOut,
    audio: Arc<AudioCtl>,
}

/// The encoder, shared by the capture thread (video) and the audio thread.
///
/// Screens only deliver frames when pixels change, but the MP4 writer gives every frame the length of
/// the gap *before* it, so a still pause would stretch the video and let it drift from the sound. Gaps
/// are therefore never allowed to grow: the previous picture is repeated to fill them.
/// All times are in 100 ns units.
#[derive(Default)]
struct VideoOut {
    encoder: Option<VideoEncoder>,
    frame: Vec<u8>, // last picture sent
    first_ts: Option<i64>,
    last_ts: i64,
    step: i64, // one frame at the chosen rate
    /// what arrived while the encoder was still being created
    pending: Option<Pending>,
    error: Option<String>,
    size: (usize, usize),
    /// recorded time 0, as a frame timestamp
    origin: Option<i64>,
    /// the newest screen picture while paused: shown from the moment recording resumes
    held: Option<Vec<u8>>,
    thumbs: Vec<Thumb>,
    last_thumb_ts: Option<i64>,
}

/// Creating the Media Foundation encoder takes most of a second. Recording does not wait for it:
/// picture and sound are kept here and written once it exists.
#[derive(Default)]
struct Pending {
    frames: Vec<(Vec<u8>, i64)>,
    audio: Vec<u8>,
    bytes: usize,
}

const PENDING_MAX_BYTES: usize = 600_000_000; // beyond this only the newest picture is kept

type SharedOut = Arc<Mutex<VideoOut>>;

const PACER_LAG: i64 = 1_500_000; // 150 ms: a real frame still on its way must not be overtaken

impl VideoOut {
    fn send(&mut self, ts: i64) -> Result<(), VideoEncoderError> {
        if let Some(enc) = self.encoder.as_mut() {
            enc.send_frame_buffer(&self.frame, ts)?;
            self.last_ts = ts;
        }
        Ok(())
    }

    /// Repeats the last picture, one frame apart, up to `limit`.
    fn fill_until(&mut self, limit: i64) -> Result<(), VideoEncoderError> {
        while self.encoder.is_some() && self.first_ts.is_some() && self.last_ts + self.step <= limit {
            self.send(self.last_ts + self.step)?;
        }
        Ok(())
    }

    fn new(fps: u32, (w, h): (u32, u32)) -> Self {
        Self { step: 10_000_000 / fps.max(1) as i64, size: (w as usize, h as usize), ..Default::default() }
    }

    /// For a recording whose encoder is still being created.
    fn waiting(fps: u32, size: (u32, u32)) -> Self {
        Self { pending: Some(Pending::default()), ..Self::new(fps, size) }
    }

    /// A new picture from the screen, captured at `ts`. While paused it is only held back.
    /// Returns whether it became part of the recording; `pixels` gets a buffer back for reuse.
    fn screen(&mut self, pixels: &mut Vec<u8>, ts: i64, ctl: &AudioCtl) -> Result<bool, VideoEncoderError> {
        if ctl.clock.paused() {
            std::mem::swap(self.held.get_or_insert_with(Vec::new), pixels);
            return Ok(false);
        }
        self.held = None;
        self.record(pixels, ts - ticks(ctl.clock.paused_total()))?;
        Ok(true)
    }

    /// `ts` is in recorded time (pauses already taken out).
    fn record(&mut self, pixels: &mut Vec<u8>, ts: i64) -> Result<(), VideoEncoderError> {
        let origin = *self.origin.get_or_insert(ts);
        self.thumbnail(pixels, ts, origin);
        self.push(pixels, ts)
    }

    /// The one place that pauses and resumes a recording (the sound follows through the clock).
    fn set_paused(&mut self, paused: bool, ctl: &AudioCtl, now: Instant) -> Result<(), VideoEncoderError> {
        if paused == ctl.clock.paused() {
            return Ok(());
        }
        if paused {
            if let Some(origin) = self.origin {
                // the current picture lasts right up to the pause
                self.fill_until(origin + ticks(ctl.clock.active(now)) - self.step)?;
            }
            ctl.clock.set_paused(true, now);
        } else {
            ctl.clock.set_paused(false, now);
            // the screen may have changed during the pause and then stayed still
            if let Some(mut pixels) = self.held.take().filter(|p| !p.is_empty()) {
                let ts = self.origin.map(|o| o + ticks(ctl.clock.active(now)));
                if let Some(ts) = ts {
                    self.record(&mut pixels, ts)?;
                }
            }
        }
        Ok(())
    }

    /// The picture sample of a screen that stands still, kept in step by the audio thread.
    fn pace(&mut self, ctl: &AudioCtl) -> Result<(), VideoEncoderError> {
        match self.origin {
            Some(origin) if !ctl.clock.paused() => {
                self.fill_until(origin + ticks(ctl.clock.active(Instant::now())) - PACER_LAG)
            }
            _ => Ok(()),
        }
    }

    /// Sampled small RGBA copy for the frame strip (`pixels` is BGRA, bottom row first).
    fn thumbnail(&mut self, pixels: &[u8], ts: i64, origin: i64) {
        let (w, h) = self.size;
        if w == 0 || pixels.len() < w * h * 4 || self.last_thumb_ts.is_some_and(|l| ts - l < THUMB_EVERY_TICKS) {
            return;
        }
        self.last_thumb_ts = Some(ts);
        let tw = (THUMB_MAX_W as usize).min(w);
        let th = (h * tw / w).max(1);
        let mut rgba = vec![255u8; tw * th * 4];
        for ty in 0..th {
            let srow = (h - 1 - ty * h / th) * w;
            for tx in 0..tw {
                let si = (srow + tx * w / tw) * 4;
                let di = (ty * tw + tx) * 4;
                rgba[di] = pixels[si + 2];
                rgba[di + 1] = pixels[si + 1];
                rgba[di + 2] = pixels[si];
            }
        }
        self.thumbs.push(Thumb { t_ms: ((ts - origin) / 10_000).max(0) as u64, w: tw as u32, h: th as u32, rgba });
    }

    /// The encoder is ready: write everything that was waiting for it.
    fn attach(&mut self, encoder: VideoEncoder) -> Result<(), VideoEncoderError> {
        self.encoder = Some(encoder);
        let Some(p) = self.pending.take() else { return Ok(()) };
        let chunk = (audio::RATE / 10 * audio::CHANNELS * 2) as usize;
        for pcm in p.audio.chunks(chunk) {
            self.audio(pcm)?;
        }
        for (mut pixels, ts) in p.frames {
            self.push(&mut pixels, ts)?;
        }
        Ok(())
    }

    fn audio(&mut self, pcm: &[u8]) -> Result<bool, VideoEncoderError> {
        if let Some(p) = self.pending.as_mut() {
            p.audio.extend_from_slice(pcm);
            return Ok(true);
        }
        match self.encoder.as_mut() {
            Some(enc) => enc.send_audio_buffer(pcm, 0).map(|_| true), // the timestamp is ignored: samples are counted
            None => Ok(false),
        }
    }

    /// A new picture from the screen; `pixels` gets the previous buffer back for reuse.
    fn push(&mut self, pixels: &mut Vec<u8>, ts: i64) -> Result<(), VideoEncoderError> {
        if let Some(p) = self.pending.as_mut() {
            if p.bytes + pixels.len() <= PENDING_MAX_BYTES || p.frames.is_empty() {
                p.bytes += pixels.len();
                p.frames.push((pixels.clone(), ts));
            } else if let Some(last) = p.frames.last_mut() {
                last.0.clone_from(pixels);
            }
            return Ok(());
        }
        self.fill_until(ts - self.step / 2)?;
        std::mem::swap(&mut self.frame, pixels);
        let ts = if self.first_ts.is_some() { ts.max(self.last_ts + 1) } else { ts };
        self.first_ts.get_or_insert(ts);
        self.send(ts)
    }

    /// Fills the rest of the recording and writes the file; `length` = recorded time.
    fn finish(&mut self, length: Duration) -> Result<(), String> {
        if let Some(origin) = self.origin {
            self.fill_until(origin + ticks(length) - self.step).map_err(|e| e.to_string())?;
        }
        self.frame = Vec::new();
        self.held = None;
        if let Some(e) = self.error.take() {
            return Err(e);
        }
        match self.encoder.take() {
            Some(enc) => enc.finish().map_err(|e| e.to_string()),
            None => Ok(()),
        }
    }
}

fn ticks(d: Duration) -> i64 {
    (d.as_nanos() / 100) as i64
}

struct RecHandler {
    flags: Flags,
    tmp: Vec<u8>,
    flipped: Vec<u8>,
}

impl GraphicsCaptureApiHandler for RecHandler {
    type Flags = Flags;
    type Error = Err;

    fn new(ctx: Context<Self::Flags>) -> Result<Self, Self::Error> {
        Ok(Self { flags: ctx.flags, tmp: Vec::new(), flipped: Vec::new() })
    }

    fn on_frame_arrived(
        &mut self,
        frame: &mut Frame,
        _control: InternalCaptureControl,
    ) -> Result<(), Self::Error> {
        let ts = frame.timestamp()?.Duration;
        let (sx, sy, ex, ey) = (self.flags.sx, self.flags.sy, self.flags.ex, self.flags.ey);
        let buf = frame.buffer_crop(sx, sy, ex, ey)?;
        let (w, h) = (buf.width() as usize, buf.height() as usize);
        let data = buf.as_nopadding_buffer(&mut self.tmp);

        // the encoder wants BGRA rows bottom-to-top
        let row = w * 4;
        self.flipped.resize(row * h, 0);
        for y in 0..h {
            let src = (h - 1 - y) * row;
            self.flipped[y * row..(y + 1) * row].copy_from_slice(&data[src..src + row]);
        }
        let ctl = &self.flags.audio;
        if self.flags.out.lock().unwrap().screen(&mut self.flipped, ts, ctl)? {
            ctl.clock.start(Instant::now()); // the recording clock starts with the picture
        }
        Ok(())
    }
}

/// Creates the encoder on its own thread. `failed` runs if that does not work.
fn spawn_encoder(
    out: SharedOut,
    path: String,
    (w, h): (u32, u32),
    fps: u32,
    bitrate: u32,
    failed: impl FnOnce(String) + Send + 'static,
) -> JoinHandle<()> {
    std::thread::spawn(move || {
        let made = VideoEncoder::new(
            VideoSettingsBuilder::new(w, h).sub_type(VideoSettingsSubType::H264).bitrate(bitrate).frame_rate(fps),
            // always has an audio track: sources can be unmuted at any time
            AudioSettingsBuilder::new().sample_rate(audio::RATE).channel_count(audio::CHANNELS).bitrate(160_000),
            ContainerSettingsBuilder::default(),
            &path,
        );
        let result = {
            let mut out = out.lock().unwrap();
            made.and_then(|enc| out.attach(enc)).map_err(|e| {
                let msg = format!("video encoder: {e}");
                out.pending = None;
                out.encoder = None;
                out.error = Some(msg.clone());
                msg
            })
        };
        if let Err(msg) = result {
            failed(msg);
        }
    })
}

/// Audio thread: also paces the video while the screen is still, so both streams keep flowing.
fn start_audio(ctl: Arc<AudioCtl>, out: SharedOut) -> AudioThread {
    let state = ctl.clone();
    AudioThread::spawn(ctl, move |pcm| {
        let mut out = out.lock().unwrap();
        if out.pace(&state).is_err() {
            return false;
        }
        out.audio(pcm).unwrap_or(false)
    })
}

/// Stops the capture and the audio, then finalises the MP4.
fn finish_capture(
    control: CaptureControl<RecHandler, Err>,
    mut audio_thread: AudioThread,
    encoder_thread: JoinHandle<()>,
) -> Result<(Vec<Thumb>, AudioStats), String> {
    let end = Instant::now();
    let cb = control.callback();
    control.stop().map_err(|e| e.to_string())?;
    let stats = audio_thread.stop(end);
    let _ = encoder_thread.join(); // a very short recording can end before the encoder exists

    let h = cb.lock(); // parking_lot mutex: no poisoning
    let mut out = h.flags.out.lock().unwrap();
    out.finish(h.flags.audio.clock.active(end))?;
    Ok((std::mem::take(&mut out.thumbs), stats))
}

pub struct Recorder {
    control: CaptureControl<RecHandler, Err>,
    out: SharedOut,
    path: String,
    w: u32,
    h: u32,
    fps: u32,
    clip: String,
    quality: String,
    ffmpeg: Option<std::path::PathBuf>,
    audio: Arc<AudioCtl>,
    audio_thread: AudioThread,
    encoder_thread: JoinHandle<()>,
    mouse: Option<MouseWatch>,
}

#[derive(Default)]
pub struct RecState {
    pub recorder: Option<Recorder>,
    pub thumbs: Vec<Thumb>,
    pub cfg: RecCfg,
    /// a recording is being set up right now
    pub starting: bool,
}

#[derive(Serialize)]
pub struct ThumbInfo {
    t_ms: u64,
    w: u32,
    h: u32,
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

/// windows-capture and xcap list monitors differently, so match by size, then by order among equals.
fn pick_monitor(sizes: &[(u32, u32)], idx: usize) -> Result<Monitor, String> {
    let target = sizes[idx];
    let nth = sizes[..idx].iter().filter(|s| **s == target).count();
    Monitor::enumerate()
        .map_err(|e| e.to_string())?
        .into_iter()
        .filter(|m| m.width().ok() == Some(target.0) && m.height().ok() == Some(target.1))
        .nth(nth)
        .ok_or_else(|| "could not find that monitor for recording".to_string())
}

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
    let (idx, mon_rect, monitor) = {
        let shots = state.capture.lock().unwrap();
        let idx = shots
            .iter()
            .position(|s| {
                cx >= s.x as f64
                    && cx < (s.x + s.w as i32) as f64
                    && cy >= s.y as f64
                    && cy < (s.y + s.h as i32) as f64
            })
            .ok_or("region is not on a monitor")?;
        let sizes: Vec<(u32, u32)> = shots.iter().map(|s| (s.w, s.h)).collect();
        let s = &shots[idx];
        (idx, (s.x, s.y, s.w, s.h), pick_monitor(&sizes, idx)?)
    };
    let _ = idx;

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
    let (ex, ey) = (sx + cw, sy + ch);

    let cfg = state.rec.lock().unwrap().cfg.clone();

    // Always record into a temp folder. At Stop the user picks "Save + Copy" (moved into
    // Videos\Lightshot Maxima, shrunk) or "Copy only" (instant, stays temporary).
    clean_temp();
    let dir = temp_dir();
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let safe: String = stamp.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-').collect();
    let path = dir.join(format!("rec-{safe}.mp4")).to_string_lossy().to_string();

    // With ffmpeg present, record near-lossless and shrink afterwards (best size at same look);
    // without it, aim the built-in encoder straight at the chosen size.
    let ffmpeg = find_ffmpeg();
    let bpp = if ffmpeg.is_some() { bits_per_pixel("high") } else { bits_per_pixel(&cfg.quality) };
    let bitrate = ((cw as f64 * ch as f64 * cfg.fps as f64 * bpp) as u32).clamp(1_500_000, 25_000_000);

    let outline = app.get_webview_window("rec-outline").ok_or("outline window missing")?;
    let bar = app.get_webview_window("recbar").ok_or("bar window missing")?;
    let audio = AudioCtl::new(cfg.sys_audio, cfg.mic);

    // make sure the overlay is really gone before the first frame is taken
    if let Some(o) = app.get_webview_window("overlay") {
        let _ = o.hide();
        let _ = o.is_visible(); // returns once the main thread has hidden it
    }
    fx::wait_for_compositor();
    let overlay_gone = pressed.elapsed();

    if *state.sounds.lock().unwrap() {
        sound::play_unrecorded(Cue::Record, &audio);
    }

    // helper windows come up at once (feedback while the capture starts). Outline and bar are
    // excluded from capture, so they never appear in the video.
    let abs_x = min_x + mx + sx as i32;
    let abs_y = min_y + my + sy as i32;
    let _ = outline.set_content_protected(true);
    let _ = outline.set_ignore_cursor_events(true);
    let _ = outline.set_position(PhysicalPosition::new(abs_x - OUTLINE_PAD, abs_y - OUTLINE_PAD));
    let _ = outline.set_size(PhysicalSize::new(cw + 2 * OUTLINE_PAD as u32, ch + 2 * OUTLINE_PAD as u32));
    let _ = outline.show();
    // read after the move: the region's monitor may be scaled differently
    let sf = outline.scale_factor().unwrap_or(1.0);
    let (bw, bh) = ((BAR_W * sf) as i32, (BAR_H * sf) as i32);

    // click and highlight effects: NOT content-protected, so they are part of the video. Shown before
    // the bar, which has to stay above it.
    if let Some(w) = app.get_webview_window("rec-fx") {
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
    let mut bar_y = abs_y + ch as i32 + gap; // below the region
    if bar_y + bh > mon_abs_y + mh as i32 {
        bar_y = abs_y - bh - gap; // else above
        if bar_y < mon_abs_y {
            bar_y = abs_y + ch as i32 - bh - gap; // else inside, bottom
        }
    }
    let _ = bar.set_content_protected(true);
    let _ = bar.set_position(PhysicalPosition::new(bar_x, bar_y));
    let _ = bar.set_size(PhysicalSize::new(bw as u32, bh as u32));
    let _ = bar.show();
    let b = bar.clone();
    let _ = app.run_on_main_thread(move || fx::raise(&b)); // keeps the bar above the effects window
    let _ = app.emit_to("recbar", "rec-show", ());
    let _ = app.emit_to("rec-outline", "rec-anim", true);

    let out: SharedOut = Arc::new(Mutex::new(VideoOut::waiting(cfg.fps, (cw, ch))));
    let settings = Settings::new(
        monitor,
        if cfg.cursor { CursorCaptureSettings::WithCursor } else { CursorCaptureSettings::WithoutCursor },
        DrawBorderSettings::WithoutBorder,
        SecondaryWindowSettings::Default,
        MinimumUpdateIntervalSettings::Custom(Duration::from_millis(1000 / cfg.fps.max(1) as u64)),
        DirtyRegionSettings::Default,
        ColorFormat::Bgra8,
        Flags {
            sx,
            sy,
            ex,
            ey,
            out: out.clone(),
            audio: audio.clone(),
        },
    );
    let control = RecHandler::start_free_threaded(settings).map_err(|e| e.to_string())?;
    let capture_started = pressed.elapsed();
    let a = app.clone();
    let encoder_thread = spawn_encoder(out.clone(), path.clone(), (cw, ch), cfg.fps, bitrate, move |msg| {
        log(&a, &msg);
        let _ = a.emit_to("recbar", "rec-stop", ()); // the bar then shows why
    });

    // mouse effects, and the Esc Esc cancel: lives exactly as long as the recording
    let mouse = Some(MouseWatch::start(
        app.clone(),
        Area { x: abs_x, y: abs_y, w: cw as i32, h: ch as i32 },
        Area { x: bar_x, y: bar_y, w: bw, h: bh },
        cfg.ripple,
    ));
    let audio_thread = start_audio(audio.clone(), out.clone());

    state.rec.lock().unwrap().recorder = Some(Recorder {
        control,
        out,
        path,
        w: cw,
        h: ch,
        fps: cfg.fps,
        clip: cfg.clip,
        quality: cfg.quality,
        ffmpeg,
        audio,
        audio_thread,
        encoder_thread,
        mouse,
    });
    log(
        app,
        &format!(
            "recording started: {cw}x{ch} fps={} bitrate={bitrate} overlay gone {overlay_gone:?}, capturing {capture_started:?}",
            cfg.fps
        ),
    );
    let _ = app.emit_to("recbar", "rec-started", ());
    Ok(())
}

/// async + spawn_blocking: stopping, finishing the MP4 and the ffmpeg pass can take a few seconds
/// and must not freeze the app's event loop.
#[tauri::command]
pub async fn stop_recording(app: AppHandle, keep: Option<bool>) -> Result<RecInfo, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        let rec = state.rec.lock().unwrap().recorder.take().ok_or("not recording")?;
        // None (hotkey stop) falls back to the Settings default
        let keep = keep.unwrap_or_else(|| state.rec.lock().unwrap().cfg.keep);
        let duration_ms = rec.audio.clock.active(Instant::now()).as_millis() as u64; // pauses excluded
        end_effects(&app, rec.mouse);
        let failed = (rec.audio.sys_failed.load(Relaxed), rec.audio.mic_failed.load(Relaxed));
        let sounds = *state.sounds.lock().unwrap();
        let (thumbs, stats) = end_recording(rec.control, rec.audio_thread, rec.encoder_thread, sounds)?;
        log(&app, &format!("audio: {stats:?} device failed (system, mic): {failed:?}"));

        // "Copy only" is instant: the temp file is used as is. "Save + Copy" moves it into the
        // Videos folder (shrunk when ffmpeg is there).
        let mut path = rec.path.clone();
        let mut shrunk = false;
        let mut warning = None;
        if keep {
            let chosen = state.save_dir.lock().unwrap().clone();
            // without a Documents folder, the temp folder stands in as the default
            let default = saved::default_main(&app).unwrap_or_else(|_| temp_dir());
            let result = save_video(&rec.path, chosen.as_deref(), &default, rec.ffmpeg.as_deref(), &rec.quality, |m| log(&app, m));
            path = result.path;
            shrunk = result.shrunk;
            warning = result.warning;
            // announced by the toast once the bar has saved everything else (the frame strip)
            saved::begin(&app, path.clone().into(), warning.clone());
        }
        let size_kb = std::fs::metadata(&path).map(|m| m.len() / 1024).unwrap_or(0);
        log(&app, &format!("recording stopped: keep={keep} {} KB, shrunk={shrunk}, thumbs={}", size_kb, thumbs.len()));

        let infos = thumbs.iter().map(|t| ThumbInfo { t_ms: t.t_ms, w: t.w, h: t.h }).collect();
        state.rec.lock().unwrap().thumbs = thumbs;
        Ok(RecInfo {
            path,
            duration_ms,
            fps: rec.fps,
            w: rec.w,
            h: rec.h,
            clip: rec.clip,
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

/// Every way a recording ends goes through here, once (stop and cancel both take the recorder first).
/// The end sound plays only after capture and sound track are closed, so it can never be in the file.
fn end_recording(
    control: CaptureControl<RecHandler, Err>,
    audio_thread: AudioThread,
    encoder_thread: JoinHandle<()>,
    with_sound: bool,
) -> Result<(Vec<Thumb>, AudioStats), String> {
    // on failure too: by the time this returns, the audio thread has been stopped or dropped
    let result = finish_capture(control, audio_thread, encoder_thread);
    if with_sound {
        sound::play(Cue::End);
    }
    result
}

/// Ends highlight mode and the effects window, and lets the red outline ease out.
fn end_effects(app: &AppHandle, mouse: Option<MouseWatch>) {
    drop(mouse); // ends the polling thread and highlight mode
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
        let rec = state.rec.lock().unwrap().recorder.take().ok_or("not recording")?;
        end_effects(&app, rec.mouse);
        let sounds = *state.sounds.lock().unwrap();
        let finished = end_recording(rec.control, rec.audio_thread, rec.encoder_thread, sounds);
        let removed = remove_recording(&rec.path);
        log(&app, &format!("recording cancelled: closed={} removed={removed}", finished.is_ok()));
        if removed {
            Ok(())
        } else {
            Err("the temporary file could not be deleted (it is removed within a day)".to_string())
        }
    })
    .await
    .map_err(|e| e.to_string())?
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

#[tauri::command]
pub fn ffmpeg_available() -> bool {
    find_ffmpeg().is_some()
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

/// Put a file on the clipboard the way Explorer's Copy does (paste into chats, mail, upload fields).
#[tauri::command]
pub fn copy_file(path: String) -> Result<(), String> {
    let _clip = clipboard_win::Clipboard::new_attempts(10).map_err(|e| e.to_string())?;
    clipboard_win::raw::empty().map_err(|e| e.to_string())?;
    clipboard_win::raw::set_file_list(&[path]).map_err(|e| e.to_string())
}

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
    let ctl = st.recorder.as_ref().map(|r| &r.audio);
    RecAudio {
        sys: st.cfg.sys_audio,
        mic: st.cfg.mic,
        sys_failed: ctl.is_some_and(|c| c.sys_failed.load(Relaxed)),
        mic_failed: ctl.is_some_and(|c| c.mic_failed.load(Relaxed)),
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
            if is_mic { &r.audio.mic_on } else { &r.audio.sys_on }.store(on, Relaxed);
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
        rec.out
            .lock()
            .unwrap()
            .set_paused(paused, &rec.audio, Instant::now())
            .map_err(|e| e.to_string())?;
        if let Some(m) = &rec.mouse {
            m.set_paused(paused);
        }
    }
    let _ = app.emit_to("rec-outline", "rec-paused", paused);
    Ok(())
}

/// Arm or cancel highlight mode (the next drag over the region draws a box into the video).
/// Returns whether it is now armed.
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

/// Real-hardware checks of the recording pipeline (screen, sound devices, ffmpeg on PATH), so they only
/// run on request: `cargo test --release -- --ignored --nocapture --test-threads=1`
#[cfg(test)]
mod tests {
    use super::*;

    fn probe(path: &str) -> (f64, f64) {
        let run = |stream: &str| {
            let o = std::process::Command::new("ffprobe")
                .args(["-v", "error", "-select_streams", stream, "-show_entries", "stream=codec_name,duration"])
                .args(["-of", "csv=p=0", path])
                .output()
                .expect("ffprobe on PATH");
            let s = String::from_utf8_lossy(&o.stdout).trim().to_string();
            println!("  {stream}: {s}");
            s.split(',').nth(1).and_then(|d| d.parse::<f64>().ok()).unwrap_or_else(|| panic!("no {stream} stream"))
        };
        (run("v:0"), run("a:0"))
    }

    fn check(path: &str, secs: f64) {
        let (v, a) = probe(path);
        assert!((a - secs).abs() < 0.15, "audio {a}s, expected {secs}s");
        assert!((v - a).abs() < 0.2, "video {v}s vs audio {a}s");
    }

    fn out(name: &str) -> String {
        let dir = temp_dir();
        std::fs::create_dir_all(&dir).unwrap();
        dir.join(name).to_string_lossy().to_string()
    }

    /// Whole pipeline on the primary monitor, including mute toggles and the ffmpeg shrink pass.
    #[test]
    #[ignore]
    fn real_capture_has_synced_audio() {
        let path = out("test-real.mp4");
        let audio = AudioCtl::new(true, false);
        let video: SharedOut = Arc::new(Mutex::new(VideoOut::waiting(30, (320, 240))));
        let settings = Settings::new(
            Monitor::primary().unwrap(),
            CursorCaptureSettings::WithoutCursor,
            DrawBorderSettings::WithoutBorder,
            SecondaryWindowSettings::Default,
            MinimumUpdateIntervalSettings::Custom(Duration::from_millis(33)),
            DirtyRegionSettings::Default,
            ColorFormat::Bgra8,
            Flags {
                sx: 0,
                sy: 0,
                ex: 320,
                ey: 240,
                out: video.clone(),
                audio: audio.clone(),
            },
        );
        let control = RecHandler::start_free_threaded(settings).unwrap();
        let maker = spawn_encoder(video.clone(), path.clone(), (320, 240), 30, 1_500_000, |e| panic!("{e}"));
        let thread = start_audio(audio.clone(), video);
        while audio.clock.started().is_none() {
            std::thread::sleep(Duration::from_millis(5));
        }
        let t0 = audio.clock.started().unwrap();
        std::thread::sleep(Duration::from_secs(3));
        audio.sys_on.store(false, Relaxed); // mute everything for a while
        std::thread::sleep(Duration::from_secs(2));
        audio.sys_on.store(true, Relaxed);
        std::thread::sleep(Duration::from_secs(3));
        let secs = t0.elapsed().as_secs_f64();
        let stopping = Instant::now();
        let (thumbs, stats) = finish_capture(control, thread, maker).unwrap();
        println!("recorded {secs:.2}s, finish took {:?}, thumbs {}, {stats:?}", stopping.elapsed(), thumbs.len());
        println!("sys device failed: {}", audio.sys_failed.load(Relaxed));
        check(&path, secs);

        let small = out("test-real-shrunk.mp4");
        shrink(&find_ffmpeg().unwrap(), &path, &small, "balanced").unwrap();
        println!("after ffmpeg shrink:");
        check(&small, secs);
        if std::env::var_os("LSM_KEEP_TEST_FILES").is_none() {
            let _ = std::fs::remove_file(path);
            let _ = std::fs::remove_file(small);
        }
    }

    /// Average brightness of the picture at `secs`.
    fn luma(path: &str, secs: f64) -> u8 {
        let o = std::process::Command::new("ffmpeg")
            .args(["-v", "error", "-ss", &format!("{secs}"), "-i", path, "-frames:v", "1"])
            .args(["-vf", "scale=1:1", "-pix_fmt", "gray", "-f", "rawvideo", "-"])
            .output()
            .expect("ffmpeg on PATH");
        o.stdout[0]
    }

    /// Worst case: the screen hardly ever changes, no devices. The picture changes at known moments, so
    /// this also checks that it stays in step with the sound track's timeline.
    #[test]
    #[ignore]
    fn still_screen_stays_in_sync_and_does_not_hang() {
        let path = out("test-still.mp4");
        let (w, h) = (320u32, 240u32);
        let enc = VideoEncoder::new(
            VideoSettingsBuilder::new(w, h).sub_type(VideoSettingsSubType::H264).bitrate(1_500_000).frame_rate(30),
            AudioSettingsBuilder::new().sample_rate(audio::RATE).channel_count(audio::CHANNELS).bitrate(160_000),
            ContainerSettingsBuilder::default(),
            &path,
        )
        .unwrap();
        let mut v = VideoOut::new(30, (w, h));
        v.encoder = Some(enc);
        let video: SharedOut = Arc::new(Mutex::new(v));
        let picture = |level: u8| vec![level; (w * h * 4) as usize];
        let first = 123_456_789i64;
        let ctl = AudioCtl::new(false, false);
        video.lock().unwrap().screen(&mut picture(20), first, &ctl).unwrap();
        let t0 = Instant::now();
        ctl.clock.start(t0);
        let mut thread = start_audio(ctl.clone(), video.clone());
        // two changes after long still pauses
        let mut changes = Vec::new();
        for (wait, level) in [(12u64, 230u8), (5, 100)] {
            std::thread::sleep(Duration::from_secs(wait));
            let at = t0.elapsed();
            video.lock().unwrap().screen(&mut picture(level), first + ticks(at), &ctl).unwrap();
            changes.push(at.as_secs_f64());
        }
        std::thread::sleep(Duration::from_secs(6));
        let end = Instant::now();
        let stats = thread.stop(end);
        video.lock().unwrap().finish(ctl.clock.active(end)).unwrap();
        let secs = (end - t0).as_secs_f64();
        println!("still screen {secs:.2}s, finish took {:?}, {stats:?}", end.elapsed());
        check(&path, secs);
        let near = |t: f64| [luma(&path, t - 0.2), luma(&path, t + 0.2)];
        let (a, b) = (near(changes[0]), near(changes[1]));
        println!("picture around {:.2}s: {a:?}, around {:.2}s: {b:?}", changes[0], changes[1]);
        assert!(a[0] < 60 && a[1] > 180, "first change is not where it belongs");
        assert!(b[0] > 180 && b[1] > 60 && b[1] < 140, "second change is not where it belongs");
        let _ = std::fs::remove_file(path);
    }

    /// Quiet test tone through the default output (it ends up in the loopback capture).
    fn beep(freq: f32, secs: f32) {
        let n = (audio::RATE as f32 * secs) as usize;
        let tone: Vec<f32> = (0..n)
            .map(|i| {
                let t = i as f32 / audio::RATE as f32;
                (t * freq * std::f32::consts::TAU).sin() * 0.12 * (t / 0.01).min(1.0) * ((secs - t) / 0.01).min(1.0)
            })
            .collect();
        sound::render(&tone).unwrap();
    }

    /// A pause of several seconds must be absent from picture and sound, which stay in step after it.
    /// Timeline (recorded time): picture 20 at 0, 230 at 2, [pause 4 -> wall 10: two pictures change
    /// meanwhile and a tone plays], resume: 160 appears at 4, 60 at 6, stop at 8. Tones: 1000 Hz at
    /// ~1 s, 3000 Hz during the pause (must be missing), 1500 Hz at ~5 s. The analysis is in Python.
    #[test]
    #[ignore]
    fn pause_is_cut_from_both_tracks() {
        let path = out("test-pause.mp4");
        let (w, h) = (320u32, 240u32);
        let enc = VideoEncoder::new(
            VideoSettingsBuilder::new(w, h).sub_type(VideoSettingsSubType::H264).bitrate(1_500_000).frame_rate(30),
            AudioSettingsBuilder::new().sample_rate(audio::RATE).channel_count(audio::CHANNELS).bitrate(160_000),
            ContainerSettingsBuilder::default(),
            &path,
        )
        .unwrap();
        let mut v = VideoOut::new(30, (w, h));
        v.encoder = Some(enc);
        let video: SharedOut = Arc::new(Mutex::new(v));
        let picture = |level: u8| vec![level; (w * h * 4) as usize];
        let first = 987_654_321i64;
        let ctl = AudioCtl::new(true, false);
        let cur = |wall: Instant, level: u8| {
            let ts = first + ticks(wall.saturating_duration_since(ctl.clock.started().unwrap_or(wall)));
            video.lock().unwrap().screen(&mut picture(level), ts, &ctl).unwrap();
        };
        let t0 = Instant::now();
        video.lock().unwrap().screen(&mut picture(20), first, &ctl).unwrap();
        ctl.clock.start(t0);
        let mut thread = start_audio(ctl.clone(), video.clone());
        let at = |secs: f64| t0 + Duration::from_secs_f64(secs);
        let wait = |secs: f64| {
            let d = at(secs).saturating_duration_since(Instant::now());
            std::thread::sleep(d);
        };
        wait(0.8);
        beep(1000.0, 0.4);
        wait(2.0);
        cur(Instant::now(), 230);
        wait(4.0);
        video.lock().unwrap().set_paused(true, &ctl, Instant::now()).unwrap();
        wait(5.0);
        cur(Instant::now(), 100); // changes during the pause...
        wait(6.0);
        beep(3000.0, 0.5); // ...and so does the sound
        wait(7.5);
        cur(Instant::now(), 160); // ...ending on a picture that then stays
        wait(10.0);
        video.lock().unwrap().set_paused(false, &ctl, Instant::now()).unwrap();
        let resumed = Instant::now();
        // recorded time now = 4.0 s
        std::thread::sleep(Duration::from_millis(800));
        beep(1500.0, 0.4); // recorded time ~4.8 s
        std::thread::sleep(Duration::from_millis(800));
        cur(Instant::now(), 60); // recorded time ~6.0 s
        std::thread::sleep(Duration::from_millis(2000));
        let end = Instant::now();
        let stats = thread.stop(end);
        let active = ctl.clock.active(end);
        video.lock().unwrap().finish(active).unwrap();
        println!(
            "recorded {:.2}s (wall {:.2}s, resumed at wall {:.2}s) {stats:?}",
            active.as_secs_f64(),
            (end - t0).as_secs_f64(),
            (resumed - t0).as_secs_f64()
        );
        check(&path, active.as_secs_f64());
        assert!((active.as_secs_f64() - (end - t0).as_secs_f64() + 6.0).abs() < 0.05, "pause was not cut by its length");
    }

    /// Hotkey stop while the question is open: the file ends where the pause began.
    #[test]
    #[ignore]
    fn stopping_while_paused_ends_at_the_pause() {
        let path = out("test-stoppaused.mp4");
        let (w, h) = (320u32, 240u32);
        let enc = VideoEncoder::new(
            VideoSettingsBuilder::new(w, h).sub_type(VideoSettingsSubType::H264).bitrate(1_500_000).frame_rate(30),
            AudioSettingsBuilder::new().sample_rate(audio::RATE).channel_count(audio::CHANNELS).bitrate(160_000),
            ContainerSettingsBuilder::default(),
            &path,
        )
        .unwrap();
        let mut v = VideoOut::new(30, (w, h));
        v.encoder = Some(enc);
        let video: SharedOut = Arc::new(Mutex::new(v));
        let ctl = AudioCtl::new(false, false);
        let first = 5_000_000i64;
        video.lock().unwrap().screen(&mut vec![80u8; (w * h * 4) as usize], first, &ctl).unwrap();
        let t0 = Instant::now();
        ctl.clock.start(t0);
        let mut thread = start_audio(ctl.clone(), video.clone());
        std::thread::sleep(Duration::from_secs(3));
        video.lock().unwrap().set_paused(true, &ctl, Instant::now()).unwrap();
        // the screen changes while paused: that picture must not end up in the file
        video.lock().unwrap().screen(&mut vec![250u8; (w * h * 4) as usize], first + 40_000_000, &ctl).unwrap();
        std::thread::sleep(Duration::from_secs(3));
        let end = Instant::now();
        thread.stop(end);
        video.lock().unwrap().finish(ctl.clock.active(end)).unwrap();
        let secs = ctl.clock.active(end).as_secs_f64();
        println!("stopped while paused: recorded {secs:.2}s of {:.2}s wall", (end - t0).as_secs_f64());
        assert!((secs - 3.0).abs() < 0.1);
        check(&path, secs);
        assert!(luma(&path, secs - 0.1) < 120, "the picture from the pause is in the file");
        let _ = std::fs::remove_file(path);
    }

    /// Stopping before the encoder exists (it takes ~0.7 s) must still give a valid file.
    #[test]
    #[ignore]
    fn stop_right_away_still_gives_a_file() {
        let path = out("test-early.mp4");
        let audio = AudioCtl::new(true, false);
        let video: SharedOut = Arc::new(Mutex::new(VideoOut::waiting(30, (320, 240))));
        let settings = Settings::new(
            Monitor::primary().unwrap(),
            CursorCaptureSettings::WithoutCursor,
            DrawBorderSettings::WithoutBorder,
            SecondaryWindowSettings::Default,
            MinimumUpdateIntervalSettings::Custom(Duration::from_millis(33)),
            DirtyRegionSettings::Default,
            ColorFormat::Bgra8,
            Flags { sx: 0, sy: 0, ex: 320, ey: 240, out: video.clone(), audio: audio.clone() },
        );
        let control = RecHandler::start_free_threaded(settings).unwrap();
        let maker = spawn_encoder(video.clone(), path.clone(), (320, 240), 30, 1_500_000, |e| panic!("{e}"));
        let thread = start_audio(audio.clone(), video);
        while audio.clock.started().is_none() {
            std::thread::sleep(Duration::from_millis(2));
        }
        std::thread::sleep(Duration::from_millis(250));
        let t = Instant::now();
        finish_capture(control, thread, maker).unwrap();
        println!("stopped 250 ms in, finish took {:?}", t.elapsed());
        let (v, a) = probe(&path);
        assert!(v > 0.1 && a > 0.1, "video {v}s audio {a}s");
        let _ = std::fs::remove_file(path);
    }

    /// Records the way start_recording does (sound first, capture right behind it). With `gated` the
    /// sound track must not contain the chime. Python compares the two files against the chime itself.
    fn record_with_chime(name: &str, gated: bool, after_start: bool) {
        let path = out(name);
        let audio = AudioCtl::new(true, false);
        let video: SharedOut = Arc::new(Mutex::new(VideoOut::waiting(30, (320, 240))));
        let pressed = Instant::now();
        let chime = |audio: &Arc<AudioCtl>| {
            if gated {
                sound::play_unrecorded(Cue::Record, audio);
            } else {
                sound::play(Cue::Record);
            }
        };
        if !after_start {
            chime(&audio); // as in the app: the sound goes first and the capture starts right behind it
        }
        let settings = Settings::new(
            Monitor::primary().unwrap(),
            CursorCaptureSettings::WithoutCursor,
            DrawBorderSettings::WithoutBorder,
            SecondaryWindowSettings::Default,
            MinimumUpdateIntervalSettings::Custom(Duration::from_millis(33)),
            DirtyRegionSettings::Default,
            ColorFormat::Bgra8,
            Flags { sx: 0, sy: 0, ex: 320, ey: 240, out: video.clone(), audio: audio.clone() },
        );
        let control = RecHandler::start_free_threaded(settings).unwrap();
        let maker = spawn_encoder(video.clone(), path.clone(), (320, 240), 30, 1_500_000, |e| panic!("{e}"));
        let thread = start_audio(audio.clone(), video);
        while audio.clock.started().is_none() {
            std::thread::sleep(Duration::from_millis(2));
        }
        println!("{name}: first frame {:?} after the key press", pressed.elapsed());
        if after_start {
            // the hard case: the sound is still playing when the recording has already begun
            std::thread::sleep(Duration::from_millis(40));
            chime(&audio);
        }
        std::thread::sleep(Duration::from_millis(2500));
        finish_capture(control, thread, maker).unwrap();
        let tpl: Vec<u8> = sound::samples(Cue::Record).iter().flat_map(|v| v.to_le_bytes()).collect();
        std::fs::write(out("test-chime-template.f32"), tpl).unwrap();
    }

    #[test]
    #[ignore]
    fn chime_is_kept_out_of_the_recording() {
        for (name, gated, after) in [
            ("test-chime-control.mp4", false, true),
            ("test-chime-gated.mp4", true, true),
            ("test-chime-prod.mp4", true, false),
        ] {
            record_with_chime(name, gated, after);
            std::thread::sleep(Duration::from_millis(1500));
        }
    }

    /// Records system sound and ends the recording through the app's own path. The control also plays
    /// the end sound while still recording, to show the check can see it. Python compares the files.
    #[test]
    #[ignore]
    fn end_sound_is_not_in_the_recording() {
        for (name, control_run) in [("test-end-control.mp4", true), ("test-end.mp4", false)] {
            let path = out(name);
            let audio = AudioCtl::new(true, false);
            let video: SharedOut = Arc::new(Mutex::new(VideoOut::waiting(30, (320, 240))));
            let settings = Settings::new(
                Monitor::primary().unwrap(),
                CursorCaptureSettings::WithoutCursor,
                DrawBorderSettings::WithoutBorder,
                SecondaryWindowSettings::Default,
                MinimumUpdateIntervalSettings::Custom(Duration::from_millis(33)),
                DirtyRegionSettings::Default,
                ColorFormat::Bgra8,
                Flags { sx: 0, sy: 0, ex: 320, ey: 240, out: video.clone(), audio: audio.clone() },
            );
            let control = RecHandler::start_free_threaded(settings).unwrap();
            let maker = spawn_encoder(video.clone(), path.clone(), (320, 240), 30, 1_500_000, |e| panic!("{e}"));
            let thread = start_audio(audio.clone(), video);
            std::thread::sleep(Duration::from_millis(2000));
            if control_run {
                sound::play(Cue::End);
                std::thread::sleep(Duration::from_millis(800));
            }
            end_recording(control, thread, maker, !control_run).unwrap();
            std::thread::sleep(Duration::from_millis(1200)); // let the sound finish
        }
        let tpl: Vec<u8> = sound::samples(Cue::End).iter().flat_map(|v| v.to_le_bytes()).collect();
        std::fs::write(out("test-end-template.f32"), tpl).unwrap();
    }

    /// Saving through ffmpeg into a folder with spaces, a comma and non-ASCII characters; then the
    /// fallback and the "nothing works" case.
    #[test]
    #[ignore]
    fn saving_a_recording_never_loses_or_overwrites_it() {
        let root = std::env::temp_dir().join(format!("lsm save, ünïcode বাংলা {}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let make = |name: &str| {
            let p = root.join(name).to_string_lossy().to_string();
            let ok = std::process::Command::new("ffmpeg")
                .args(["-v", "error", "-y", "-f", "lavfi", "-i", "testsrc=size=320x240:rate=30:duration=1"])
                .args(["-f", "lavfi", "-i", "sine=duration=1", "-c:v", "libx264", "-c:a", "aac", "-shortest", &p])
                .status()
                .unwrap();
            assert!(ok.success());
            p
        };
        let ff = find_ffmpeg().unwrap();
        let (chosen, default) = (root.join("My, folder ছবি"), root.join("default"));
        let mut notes = Vec::new();
        let a = save_video(&make("rec-1.mp4"), Some(&chosen), &default, Some(&ff), "balanced", |m| notes.push(m.to_string()));
        assert!(a.shrunk && a.warning.is_none() && a.path.starts_with(&*chosen.join("Videos").to_string_lossy()), "{notes:?}");
        probe(&a.path);
        let first_bytes = std::fs::read(&a.path).unwrap();
        let src = make("rec-1.mp4");
        let b = save_video(&src, Some(&chosen), &default, None, "balanced", |_| {});
        assert!(b.path.ends_with("rec-1 (2).mp4") && !std::path::Path::new(&src).exists());
        assert_eq!(std::fs::read(&a.path).unwrap(), first_bytes, "the first file was overwritten");
        // chosen folder unusable (a file is in the way): default folder, with a warning
        std::fs::write(root.join("blocker"), b"x").unwrap();
        let bad = root.join("blocker").join("sub");
        let c = save_video(&make("rec-2.mp4"), Some(&bad), &default, Some(&ff), "balanced", |_| {});
        assert!(c.path.starts_with(&*default.join("Videos").to_string_lossy()) && c.warning.unwrap().contains("default folder"));
        // nothing works: the recording stays, renamed so the clean-up keeps it
        let d = save_video(&make("rec-3.mp4"), Some(&bad), &bad, Some(&ff), "balanced", |_| {});
        assert!(d.path.ends_with("unsaved-rec-3.mp4") && std::path::Path::new(&d.path).is_file());
        assert!(d.warning.unwrap().contains("temporary folder"));
        std::fs::remove_dir_all(root).unwrap();
    }

    /// A magenta always-on-top window stands in for the overlay. Hidden the way the app hides it (hide,
    /// wait for the compositor, then start capturing), the very first captured frame must not show it.
    /// Control: the same capture started while it is visible does show it. Briefly flashes a small
    /// window in the top-left corner of the primary monitor.
    #[test]
    #[ignore]
    fn first_frame_after_hide_has_no_overlay() {
        use windows::{
            core::w,
            Win32::{
                Foundation::{HWND, LPARAM, LRESULT, WPARAM},
                Graphics::Gdi::CreateSolidBrush,
                System::LibraryLoader::GetModuleHandleW,
                UI::WindowsAndMessaging::*,
            },
        };
        unsafe extern "system" fn proc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
            unsafe { DefWindowProcW(h, m, w, l) }
        }
        let pump = |ms: u64| {
            let end = Instant::now() + Duration::from_millis(ms);
            while Instant::now() < end {
                let mut msg = MSG::default();
                while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
                    unsafe {
                        let _ = TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                }
                std::thread::sleep(Duration::from_millis(2));
            }
        };
        let magenta = |thumb: &Thumb| {
            let n = thumb.rgba.len() / 4;
            (0..n).filter(|i| thumb.rgba[i * 4] > 200 && thumb.rgba[i * 4 + 1] < 60 && thumb.rgba[i * 4 + 2] > 200).count() * 100 / n
        };
        // first captured picture of a 200x200 region at the top-left, with the window state `visible`
        let first_frame = |visible: bool| -> usize {
            let class = w!("LsmTestOverlay");
            unsafe {
                let inst = GetModuleHandleW(None).unwrap();
                let wc = WNDCLASSW {
                    lpfnWndProc: Some(proc),
                    hInstance: inst.into(),
                    lpszClassName: class,
                    hbrBackground: CreateSolidBrush(windows::Win32::Foundation::COLORREF(0x00FF00FF)), // magenta
                    ..Default::default()
                };
                RegisterClassW(&wc);
                let hwnd = CreateWindowExW(
                    WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                    class,
                    w!(""),
                    WS_POPUP,
                    0,
                    0,
                    200,
                    200,
                    None,
                    None,
                    Some(inst.into()),
                    None,
                )
                .unwrap();
                // like the app: no show/hide animation
                let on = 1i32;
                let _ = windows::Win32::Graphics::Dwm::DwmSetWindowAttribute(
                    hwnd,
                    windows::Win32::Graphics::Dwm::DWMWA_TRANSITIONS_FORCEDISABLED,
                    &on as *const i32 as *const _,
                    4,
                );
                let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                pump(400);
                if !visible {
                    let _ = ShowWindow(hwnd, SW_HIDE);
                    fx::wait_for_compositor();
                }
                let audio = AudioCtl::new(false, false);
                let video: SharedOut = Arc::new(Mutex::new(VideoOut::waiting(30, (200, 200))));
                let settings = Settings::new(
                    Monitor::primary().unwrap(),
                    CursorCaptureSettings::WithoutCursor,
                    DrawBorderSettings::WithoutBorder,
                    SecondaryWindowSettings::Default,
                    MinimumUpdateIntervalSettings::Custom(Duration::from_millis(33)),
                    DirtyRegionSettings::Default,
                    ColorFormat::Bgra8,
                    Flags { sx: 0, sy: 0, ex: 200, ey: 200, out: video.clone(), audio: audio.clone() },
                );
                let control = RecHandler::start_free_threaded(settings).unwrap();
                while audio.clock.started().is_none() {
                    pump(2);
                }
                pump(120);
                let _ = control.stop();
                let _ = DestroyWindow(hwnd);
                let out = video.lock().unwrap();
                let first = out.thumbs.first().expect("a first frame");
                magenta(first)
            }
        };
        let hidden = first_frame(false);
        let shown = first_frame(true);
        println!("magenta share of the first frame: overlay hidden {hidden}%, overlay left visible {shown}%");
        assert!(shown > 80, "the check cannot see the window");
        assert_eq!(hidden, 0, "the overlay is in the first frame");
    }

    /// Opens the default microphone and only counts what arrives: nothing is saved.
    #[test]
    #[ignore]
    fn microphone_delivers() {
        let ctl = AudioCtl::new(false, true);
        ctl.clock.start(Instant::now());
        let mut thread = AudioThread::spawn(ctl.clone(), |_| true);
        std::thread::sleep(Duration::from_secs(2));
        let failed = ctl.mic_failed.load(Relaxed);
        let stats = thread.stop(Instant::now());
        println!("mic failed to open: {failed}, mic frames {} of {}", stats.mic_frames, stats.frames);
    }
}
