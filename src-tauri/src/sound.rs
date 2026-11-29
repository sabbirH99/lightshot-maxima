//! The two soft recording sounds (start and end), synthesised here and played through WASAPI (no files, and no webview
//! autoplay rules). Playing them ourselves tells us when they are over, which lets a recording stay
//! silent for exactly that long, so they never end up in its sound track.

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use windows::{
    core::Result as WinResult,
    Win32::{
        Media::Audio::{IAudioClient, IAudioRenderClient},
        System::Com::{CoInitializeEx, CoUninitialize, CLSCTX_ALL, COINIT_MULTITHREADED},
    },
};

use super::audio::{self, AudioCtl, CHANNELS, RATE};

#[derive(Clone, Copy)]
pub enum Cue {
    /// recording start: two gentle rising notes
    Record,
    /// recording over: the mirror image, two falling notes with a softer, longer tail
    End,
}

/// Room for the sound to travel through the audio engine into the loopback capture.
const TAIL_GUARD: Duration = Duration::from_millis(120);
/// Upper limit of the silence if playback never reports back.
const MAX_QUIET: Duration = Duration::from_millis(1500);

/// A sine note with a soft attack and a quick fade, sliding from `f0` to `f1`.
fn note(out: &mut Vec<f32>, f0: f32, f1: f32, ms: u32, decay_ms: f32, level: f32) {
    let n = (RATE * ms / 1000) as usize;
    let mut phase = 0.0f32;
    for i in 0..n {
        let t = i as f32 / RATE as f32;
        let k = i as f32 / n as f32;
        phase += std::f32::consts::TAU * (f0 + (f1 - f0) * k) / RATE as f32;
        let attack = (t / 0.006).min(1.0);
        let release = ((n - i) as f32 / (RATE as f32 * 0.012)).min(1.0); // ends at zero: no click
        out.push(phase.sin() * level * attack * release * (-t * 1000.0 / decay_ms).exp());
    }
}

/// Mono samples of a cue.
pub fn samples(cue: Cue) -> Vec<f32> {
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

/// Plays mono samples on the default device and returns when the audio engine has taken all of them.
pub fn render(mono: &[f32]) -> WinResult<()> {
    let pcm: Vec<i16> = mono
        .iter()
        .flat_map(|v| [(v * 32767.0) as i16; CHANNELS as usize])
        .collect();
    unsafe {
        let (device, _) = audio::default_device(true)?;
        let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
        audio::initialize(&client, 0)?;
        let out: IAudioRenderClient = client.GetService()?;
        let frames = (pcm.len() / CHANNELS as usize).min(client.GetBufferSize()? as usize) as u32;
        let buf = out.GetBuffer(frames)?;
        std::ptr::copy_nonoverlapping(pcm.as_ptr() as *const u8, buf, (frames * CHANNELS * 2) as usize);
        out.ReleaseBuffer(frames, 0)?;
        client.Start()?;
        let t = Instant::now();
        while client.GetCurrentPadding()? > 0 && t.elapsed() < Duration::from_secs(1) {
            std::thread::sleep(Duration::from_millis(5));
        }
        std::thread::sleep(Duration::from_millis(60)); // let the tail leave the device
        client.Stop()?;
    }
    Ok(())
}

fn spawn(cue: Cue, over: impl FnOnce() + Send + 'static) {
    std::thread::spawn(move || {
        let com = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
        let _ = render(&samples(cue)); // no output device: stay silent
        over();
        if com {
            unsafe { CoUninitialize() };
        }
    });
}

pub fn play(cue: Cue) {
    spawn(cue, || {});
}

/// Plays a cue while a recording is starting: its sound track stays silent until the cue is over
/// (the microphone too, which would otherwise hear it from the speakers). Does not block.
pub fn play_unrecorded(cue: Cue, recording: &Arc<AudioCtl>) {
    recording.quiet_until(Instant::now() + MAX_QUIET);
    let ctl = recording.clone();
    spawn(cue, move || ctl.quiet_until(Instant::now() + TAIL_GUARD));
}
