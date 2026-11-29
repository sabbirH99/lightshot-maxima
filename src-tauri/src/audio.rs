//! Recording audio: system sound (WASAPI loopback) + microphone, mixed into one gapless PCM stream.
//!
//! The encoder ignores audio timestamps and counts samples instead, so this thread emits exactly as
//! many samples as wall-clock time has passed since the first video frame. Whatever a device does not
//! deliver (muted, missing, or loopback while nothing plays) is written as silence.

use std::{
    collections::VecDeque,
    sync::{
        atomic::{AtomicBool, Ordering::Relaxed},
        Arc, Mutex,
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

use windows::{
    core::Result as WinResult,
    Win32::{
        Media::Audio::{
            eCapture, eConsole, eRender, IAudioCaptureClient, IAudioClient, IMMDevice, IMMDeviceEnumerator,
            MMDeviceEnumerator, AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED,
            AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM, AUDCLNT_STREAMFLAGS_LOOPBACK,
            AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, WAVEFORMATEX, WAVE_FORMAT_PCM,
        },
        System::Com::{CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL, COINIT_MULTITHREADED},
    },
};

use super::clock::RecClock;

pub const RATE: u32 = 48_000;
pub const CHANNELS: u32 = 2;
const CH: usize = CHANNELS as usize;
const LAG: u64 = RATE as u64 / 10; // emit 100 ms behind real time so device packets have arrived
const MIN_CHUNK: u64 = RATE as u64 / 50; // 20 ms
const MAX_CHUNK: u64 = RATE as u64 / 10;
const MAX_EXCESS: usize = (RATE as usize * 15 / 100) * CH; // 150 ms: device clock running fast

/// Shared between the recording commands, the video callback and the audio thread.
#[derive(Default)]
pub struct AudioCtl {
    pub sys_on: AtomicBool,
    pub mic_on: AtomicBool,
    /// the source is switched on but its device cannot be opened
    pub sys_failed: AtomicBool,
    pub mic_failed: AtomicBool,
    /// audio sample 0 is its start; nothing is written for paused stretches
    pub clock: RecClock,
    /// the sound track is silent before this moment (while an interface sound plays)
    quiet: Mutex<Option<Instant>>,
    stop: AtomicBool,
    end: Mutex<Option<Instant>>,
}

impl AudioCtl {
    pub fn new(sys_on: bool, mic_on: bool) -> Arc<Self> {
        let c = Self::default();
        c.sys_on.store(sys_on, Relaxed);
        c.mic_on.store(mic_on, Relaxed);
        Arc::new(c)
    }

    pub fn quiet_until(&self, t: Instant) {
        *self.quiet.lock().unwrap() = Some(t);
    }
}

/// What actually reached the mix, for the log and for tests.
#[derive(Default, Debug)]
pub struct AudioStats {
    pub frames: u64,
    pub sys_frames: u64,
    pub mic_frames: u64,
    pub sys_peak: u16,
}

pub struct AudioThread {
    ctl: Arc<AudioCtl>,
    thread: Option<JoinHandle<AudioStats>>,
}

impl AudioThread {
    /// `sink` receives interleaved 16-bit stereo 48 kHz PCM; returning false ends the thread.
    pub fn spawn(ctl: Arc<AudioCtl>, sink: impl FnMut(&[u8]) -> bool + Send + 'static) -> Self {
        let c = ctl.clone();
        let thread = std::thread::spawn(move || run(&c, sink));
        Self { ctl, thread: Some(thread) }
    }

    /// Writes everything up to `end`, then stops.
    pub fn stop(&mut self, end: Instant) -> AudioStats {
        if let Some(t) = self.thread.take() {
            *self.ctl.end.lock().unwrap() = Some(end);
            self.ctl.stop.store(true, Relaxed);
            return t.join().unwrap_or_default();
        }
        AudioStats::default()
    }
}

impl Drop for AudioThread {
    fn drop(&mut self) {
        self.stop(Instant::now());
    }
}

struct Stream {
    client: IAudioClient,
    capture: IAudioCaptureClient,
    id: String,
}

impl Drop for Stream {
    fn drop(&mut self) {
        unsafe {
            let _ = self.client.Stop();
        }
    }
}

/// # Safety
/// COM must be initialised on the calling thread.
pub unsafe fn default_device(loopback: bool) -> WinResult<(IMMDevice, String)> {
    unsafe {
        let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let dev = en.GetDefaultAudioEndpoint(if loopback { eRender } else { eCapture }, eConsole)?;
        let raw = dev.GetId()?;
        let id = raw.to_string().unwrap_or_default();
        CoTaskMemFree(Some(raw.0 as *const _));
        Ok((dev, id))
    }
}

/// Opens a shared-mode stream in our one format: 48 kHz, 16-bit, stereo.
///
/// # Safety
/// `client` must be a freshly activated audio client.
pub unsafe fn initialize(client: &IAudioClient, extra_flags: u32) -> WinResult<()> {
    unsafe {
        let fmt = WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_PCM as u16,
            nChannels: CHANNELS as u16,
            nSamplesPerSec: RATE,
            nAvgBytesPerSec: RATE * CHANNELS * 2,
            nBlockAlign: (CHANNELS * 2) as u16,
            wBitsPerSample: 16,
            cbSize: 0,
        };
        // Windows converts whatever the device runs at into our one format
        let flags = AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY | extra_flags;
        client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 5_000_000, 0, &fmt, None) // 500 ms buffer
    }
}

fn open(loopback: bool) -> WinResult<Stream> {
    unsafe {
        let (dev, id) = default_device(loopback)?;
        let client: IAudioClient = dev.Activate(CLSCTX_ALL, None)?;
        initialize(&client, if loopback { AUDCLNT_STREAMFLAGS_LOOPBACK } else { 0 })?;
        let capture: IAudioCaptureClient = client.GetService()?;
        client.Start()?;
        Ok(Stream { client, capture, id })
    }
}

impl Stream {
    /// Appends every packet waiting in the device buffer.
    fn read(&self, out: &mut Vec<i16>) -> WinResult<()> {
        unsafe {
            while self.capture.GetNextPacketSize()? > 0 {
                let mut data = std::ptr::null_mut();
                let mut frames = 0u32;
                let mut flags = 0u32;
                self.capture.GetBuffer(&mut data, &mut frames, &mut flags, None, None)?;
                let n = frames as usize * CH;
                if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null() {
                    out.resize(out.len() + n, 0);
                } else {
                    let bytes = std::slice::from_raw_parts(data as *const u8, n * 2);
                    out.extend(bytes.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]])));
                }
                self.capture.ReleaseBuffer(frames)?;
            }
            Ok(())
        }
    }
}

struct Source {
    loopback: bool,
    stream: Option<Stream>,
    fifo: VecDeque<i16>,
    tmp: Vec<i16>,
    next_check: Instant,
    /// the recording is (or was just) paused: what the device delivers is thrown away
    was_paused: bool,
    realign: bool,
}

impl Source {
    fn new(loopback: bool) -> Self {
        Self {
            loopback,
            stream: None,
            fifo: VecDeque::new(),
            tmp: Vec::new(),
            next_check: Instant::now(),
            was_paused: false,
            realign: false,
        }
    }

    /// Opens/closes the device to match the mute button and moves new packets into the queue.
    /// `due` = samples of wall-clock time not yet written to the file.
    fn service(&mut self, on: bool, failed: &AtomicBool, due: usize, paused: bool) {
        // one extra round after a pause: the device still holds a bit captured during it
        let discard = paused || self.was_paused;
        self.realign |= discard;
        self.was_paused = paused;
        if !on {
            // closed while muted, so Windows does not show the microphone as in use
            self.stream = None;
            self.fifo.clear();
            self.next_check = Instant::now();
            failed.store(false, Relaxed);
            return;
        }
        if Instant::now() >= self.next_check {
            self.next_check = Instant::now() + Duration::from_millis(1500);
            // follow the default device (headphones plugged in, etc.)
            if let Some(s) = &self.stream {
                if unsafe { default_device(self.loopback) }.is_ok_and(|(_, id)| id != s.id) {
                    self.stream = None;
                }
            }
            if self.stream.is_none() {
                self.stream = open(self.loopback).ok();
                failed.store(self.stream.is_none(), Relaxed);
            }
        }
        let Some(stream) = &self.stream else { return };
        self.tmp.clear();
        if stream.read(&mut self.tmp).is_err() {
            self.stream = None; // device gone: reopen on the next check
            failed.store(true, Relaxed);
        }
        if discard || self.tmp.is_empty() {
            return;
        }
        // after a gap or a pause, place the newest packet at "now"
        if (self.fifo.is_empty() || self.realign) && self.fifo.len() + self.tmp.len() < due {
            self.fifo.resize(due - self.tmp.len(), 0);
        }
        self.realign = false;
        self.fifo.extend(self.tmp.iter().copied());
        if self.fifo.len() > due + MAX_EXCESS {
            let drop = (self.fifo.len() - due) / CH * CH;
            self.fifo.drain(..drop);
        }
    }

    /// Adds up to `mix.len()` samples into the mix; returns the frames taken and their peak.
    fn mix_into(&mut self, mix: &mut [i16]) -> (u64, u16) {
        let n = mix.len().min(self.fifo.len());
        let mut peak = 0u16;
        for (m, s) in mix.iter_mut().zip(self.fifo.drain(..n)) {
            peak = peak.max(s.unsigned_abs());
            *m = m.saturating_add(s);
        }
        ((n / CH) as u64, peak)
    }
}

fn frames_in(d: Duration) -> u64 {
    (d.as_nanos() * RATE as u128 / 1_000_000_000) as u64
}

fn run(ctl: &AudioCtl, mut sink: impl FnMut(&[u8]) -> bool) -> AudioStats {
    // without COM the devices just fail to open and the track stays silent
    let com = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
    let mut stats = AudioStats::default();
    {
        let mut sys = Source::new(true);
        let mut mic = Source::new(false);
        let mut mix: Vec<i16> = Vec::new();
        let mut bytes: Vec<u8> = Vec::new();
        'main: loop {
            let stopping = ctl.stop.load(Relaxed);
            let now = if stopping { ctl.end.lock().unwrap().unwrap_or_else(Instant::now) } else { Instant::now() };
            let started = ctl.clock.started().is_some();
            let paused = ctl.clock.paused();
            let elapsed = frames_in(ctl.clock.active(now)); // stands still during a pause
            let due = elapsed.saturating_sub(stats.frames) as usize * CH;

            sys.service(ctl.sys_on.load(Relaxed), &ctl.sys_failed, due, paused);
            mic.service(ctl.mic_on.load(Relaxed), &ctl.mic_failed, due, paused);

            if started {
                let target = if stopping { elapsed } else { elapsed.saturating_sub(LAG) };
                while target > stats.frames && (stopping || target - stats.frames >= MIN_CHUNK) {
                    let n = (target - stats.frames).min(MAX_CHUNK);
                    mix.clear();
                    mix.resize(n as usize * CH, 0);
                    let (f, peak) = sys.mix_into(&mut mix);
                    stats.sys_frames += f;
                    stats.sys_peak = stats.sys_peak.max(peak);
                    stats.mic_frames += mic.mix_into(&mut mix).0;
                    if let Some(until) = *ctl.quiet.lock().unwrap() {
                        let silent = frames_in(ctl.clock.active(until)).saturating_sub(stats.frames);
                        let silent = (silent.min(n) as usize) * CH;
                        mix[..silent].fill(0);
                    }
                    bytes.clear();
                    bytes.extend(mix.iter().flat_map(|s| s.to_le_bytes()));
                    if !sink(&bytes) {
                        break 'main;
                    }
                    stats.frames += n;
                }
            } else {
                // nothing recorded yet: throw away what arrived early
                sys.fifo.clear();
                mic.fifo.clear();
            }
            if stopping {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    if com {
        unsafe { CoUninitialize() };
    }
    stats
}
