//! The recording clock: time since the first video frame with paused stretches cut out. Picture,
//! sound, thumbnails and the reported duration all read it, so a pause is absent from every one of
//! them and they stay in step.

use std::{
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};

#[derive(Default)]
struct Pauses {
    since: Option<Instant>,
    total: Duration,
}

#[derive(Default)]
pub struct RecClock {
    /// moment of the first video frame
    start: OnceLock<Instant>,
    pauses: Mutex<Pauses>,
}

impl RecClock {
    /// Starts the clock; only the first call counts.
    pub fn start(&self, at: Instant) {
        self.start.get_or_init(|| at);
    }

    pub fn started(&self) -> Option<Instant> {
        self.start.get().copied()
    }

    /// Pause or resume at the moment `at`. Repeating the current state changes nothing.
    pub fn set_paused(&self, paused: bool, at: Instant) {
        let mut p = self.pauses.lock().unwrap();
        if paused {
            p.since.get_or_insert(at);
        } else if let Some(since) = p.since.take() {
            // a pause from before the first frame takes nothing away from the recording
            if let Some(t0) = self.started() {
                p.total += at.saturating_duration_since(since.max(t0));
            }
        }
    }

    pub fn paused(&self) -> bool {
        self.pauses.lock().unwrap().since.is_some()
    }

    /// Length of all finished pauses.
    pub fn paused_total(&self) -> Duration {
        self.pauses.lock().unwrap().total
    }

    /// Recorded time at the moment `at`; it stands still during a pause.
    pub fn active(&self, at: Instant) -> Duration {
        let Some(t0) = self.started() else { return Duration::ZERO };
        let p = self.pauses.lock().unwrap();
        let at = p.since.map_or(at, |since| since.min(at));
        at.saturating_duration_since(t0).saturating_sub(p.total)
    }
}
