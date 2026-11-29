//! Input watched during a recording (mouse effects, Esc Esc) and the effects drawn into it. The `rec-fx` window covers the recorded region and, unlike
//! the other helper windows, is NOT excluded from capture. It is click-through (it gets no mouse
//! events), so a thread polls the mouse while recording and tells it what to draw.
//!
//! Highlight mode (switched on from the recording bar) is the one exception: while it is on, the window
//! is not click-through, so drags draw boxes instead of reaching the app underneath. It stays on until
//! switched off from the bar or the recording ends (Esc Esc cancels the whole recording).

use std::{
    sync::{
        atomic::{AtomicBool, Ordering::SeqCst},
        Arc, Mutex,
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

use tauri::{AppHandle, Emitter, Manager, WebviewWindow};
use windows::Win32::{
    Foundation::{HWND, POINT},
    Graphics::Dwm::{DwmFlush, DwmSetWindowAttribute, DWMWA_TRANSITIONS_FORCEDISABLED},
    UI::{
        Input::KeyboardAndMouse::{GetAsyncKeyState, VK_ESCAPE, VK_LBUTTON, VK_RBUTTON},
        WindowsAndMessaging::{
            GetCursorPos, GetSystemMetrics, GetWindowLongPtrW, SetWindowLongPtrW, SetWindowPos, GWL_EXSTYLE,
            HWND_TOPMOST, SM_SWAPBUTTON, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
            SWP_NOZORDER, WS_EX_LAYERED, WS_EX_TRANSPARENT,
        },
    },
};

const MIN_DRAG: i32 = 8; // physical px: anything shorter is a plain click
const DOUBLE_TAP: Duration = Duration::from_millis(500);

/// Two separate presses of a key in quick succession. The key has to come up in between, so holding
/// it (auto-repeat) never counts.
#[derive(Default)]
struct DoubleTap {
    was_down: bool,
    first: Option<Instant>,
}

impl DoubleTap {
    /// `held`: the key is down now; `since`: it was pressed since the last look (catches short taps).
    fn feed(&mut self, held: bool, since: bool, now: Instant) -> bool {
        let pressed = !self.was_down && (held || since);
        self.was_down = held;
        if !pressed {
            return false;
        }
        match self.first.take() {
            Some(first) if now.duration_since(first) <= DOUBLE_TAP => true,
            _ => {
                self.first = Some(now);
                false
            }
        }
    }
}

// Tauri's own set_ignore_cursor_events / set_always_on_top are not usable on a visible helper window:
// the first re-shows (and so focuses) the window, the second does nothing if the flag is already set.
fn hwnd(w: &WebviewWindow) -> Option<HWND> {
    w.hwnd().ok().map(|h| HWND(h.0 as _))
}

/// Switch off Windows' own fade/zoom when the window is shown or hidden: our windows must appear and
/// vanish at once (and be gone from the very next frame when a recording starts).
pub fn no_transitions(w: &WebviewWindow) {
    if let Some(h) = hwnd(w) {
        let on = 1i32; // BOOL
        unsafe {
            let _ = DwmSetWindowAttribute(h, DWMWA_TRANSITIONS_FORCEDISABLED, &on as *const i32 as *const _, 4);
        }
    }
}

/// Returns once the screen shows what the windows look like now (two composed frames).
pub fn wait_for_compositor() {
    for _ in 0..2 {
        if unsafe { DwmFlush() }.is_err() {
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

/// Raise a window above the other always-on-top windows without giving it focus.
pub fn raise(w: &WebviewWindow) {
    if let Some(h) = hwnd(w) {
        unsafe {
            let _ = SetWindowPos(h, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
        }
    }
}

/// `true`: rec-fx takes the mouse. `false`: click-through. Main thread only.
pub fn set_blocking(app: &AppHandle, block: bool) {
    let Some(h) = app.get_webview_window("rec-fx").as_ref().and_then(hwnd) else { return };
    unsafe {
        let ex = GetWindowLongPtrW(h, GWL_EXSTYLE);
        let through = (WS_EX_TRANSPARENT.0 | WS_EX_LAYERED.0) as isize;
        SetWindowLongPtrW(h, GWL_EXSTYLE, if block { ex & !through } else { ex | through });
        let _ = SetWindowPos(
            h,
            None,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
        );
    }
    // the recording bar must stay clickable even when it lies inside the region
    if let Some(bar) = app.get_webview_window("recbar") {
        raise(&bar);
    }
}

/// A rectangle in physical screen pixels.
#[derive(Clone, Copy)]
pub struct Area {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Area {
    fn contains(&self, p: POINT) -> bool {
        p.x >= self.x && p.x < self.x + self.w && p.y >= self.y && p.y < self.y + self.h
    }

    /// Position as fractions of the area (clamped), so display scaling does not matter.
    fn fraction(&self, p: POINT) -> (f64, f64) {
        let f = |v: i32, len: i32| (v as f64 / len.max(1) as f64).clamp(0.0, 1.0);
        (f(p.x - self.x, self.w), f(p.y - self.y, self.h))
    }
}

/// Event for the `rec-fx` window. `kind`: "click", "arm", "drag", "dragend", "miss" (a press that drew
/// nothing; the mode stays on) or "cancel" (the mode is off).
/// (x, y) is the click or drag start, (x2, y2) the drag end.
#[derive(Clone, Default, serde::Serialize)]
struct FxEvent {
    kind: &'static str,
    button: &'static str,
    x: f64,
    y: f64,
    x2: f64,
    y2: f64,
}

fn send(app: &AppHandle, ev: FxEvent) {
    let _ = app.emit_to("rec-fx", "fx", ev);
}

fn cursor() -> Option<POINT> {
    let mut p = POINT::default();
    unsafe { GetCursorPos(&mut p) }.ok().map(|_| p)
}

struct Drag {
    button: usize,
    from: POINT,
    to: POINT,
    moved: bool,
}

/// State the commands and the polling thread share.
#[derive(Default)]
struct Shared {
    armed: AtomicBool,
    stop: AtomicBool,
    /// recording paused: no ripples, no highlight mode
    paused: AtomicBool,
    /// last time the polling thread noticed a mouse press while highlight mode was on
    seen: Mutex<Option<Instant>>,
}

/// Leaves highlight mode from a background thread and tells both windows.
fn disarm(app: &AppHandle, shared: &Arc<Shared>) {
    if !shared.armed.swap(false, SeqCst) {
        return;
    }
    let (a, s) = (app.clone(), shared.clone());
    let _ = app.run_on_main_thread(move || {
        // unless it was switched on again in the meantime
        if !s.armed.load(SeqCst) {
            set_blocking(&a, false);
        }
    });
    send(app, FxEvent { kind: "cancel", ..Default::default() });
    let _ = app.emit_to("recbar", "rec-highlight", false);
}

/// Polls the mouse until dropped.
pub struct MouseWatch {
    app: AppHandle,
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

impl MouseWatch {
    /// `bar` = the recording bar: it is not in the video, so presses on it do nothing here.
    pub fn start(app: AppHandle, region: Area, bar: Area, ripple: bool) -> Self {
        let shared = Arc::new(Shared::default());
        let (s, a) = (shared.clone(), app.clone());
        let thread = std::thread::spawn(move || poll(&a, region, bar, ripple, &s));
        Self { app, shared, thread: Some(thread) }
    }

    /// Main thread only. Pausing leaves highlight mode.
    pub fn set_paused(&self, paused: bool) {
        self.shared.paused.store(paused, SeqCst);
        if paused && self.shared.armed.load(SeqCst) {
            self.arm(false);
            let _ = self.app.emit_to("recbar", "rec-highlight", false);
        }
    }

    pub fn paused(&self) -> bool {
        self.shared.paused.load(SeqCst)
    }

    /// Turns highlight mode on or off. Main thread only.
    pub fn arm(&self, on: bool) {
        self.shared.armed.store(on, SeqCst);
        set_blocking(&self.app, on);
        send(&self.app, FxEvent { kind: if on { "arm" } else { "cancel" }, ..Default::default() });
    }

    /// Safety net: Windows hides the mouse from `GetAsyncKeyState` while an administrator app has the
    /// focus. The effects window then still receives (and blocks) clicks, but nothing could be drawn.
    /// So when that window reports a press the thread never saw, highlight mode is switched off rather
    /// than left blocking the region.
    pub fn check_seen(&self) {
        let (app, shared) = (self.app.clone(), self.shared.clone());
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(250));
            let seen = shared.seen.lock().unwrap().is_some_and(|t| t.elapsed() < Duration::from_millis(800));
            if !seen {
                disarm(&app, &shared);
            }
        });
    }
}

impl Drop for MouseWatch {
    fn drop(&mut self) {
        self.shared.stop.store(true, SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        // stopping always leaves highlight mode
        self.shared.armed.store(false, SeqCst);
        let a = self.app.clone();
        let _ = self.app.run_on_main_thread(move || set_blocking(&a, false));
        send(&self.app, FxEvent { kind: "cancel", ..Default::default() });
    }
}

/// (held now, pressed since the last call)
fn key(vk: u16) -> (bool, bool) {
    let s = unsafe { GetAsyncKeyState(vk as i32) } as u16;
    (s & 0x8000 != 0, s & 1 != 0)
}

fn poll(app: &AppHandle, region: Area, bar: Area, ripple: bool, shared: &Arc<Shared>) {
    // GetAsyncKeyState reports physical buttons
    let swapped = unsafe { GetSystemMetrics(SM_SWAPBUTTON) } != 0;
    let names = if swapped { ["right", "left"] } else { ["left", "right"] };
    let read = |i: usize| key(if i == 0 { VK_LBUTTON.0 } else { VK_RBUTTON.0 });
    let mut was_down = [read(0).0, read(1).0];
    let mut drag: Option<Drag> = None;
    // Esc is only watched, never taken: the app being recorded still gets every press
    let mut esc = DoubleTap { was_down: key(VK_ESCAPE.0).0, first: None };
    let mut tick = 0u32;
    while !shared.stop.load(SeqCst) {
        std::thread::sleep(Duration::from_millis(8));
        tick = tick.wrapping_add(1);
        let mut down = [false; 2];
        let mut pressed = None;
        for i in 0..2 {
            let (held, since) = read(i);
            down[i] = held;
            // the second half catches taps shorter than the polling interval
            if !was_down[i] && (held || since) {
                pressed = Some(i);
            }
            was_down[i] = held;
        }
        let (held, since) = key(VK_ESCAPE.0);
        if esc.feed(held, since, Instant::now()) {
            // the bar runs the same discard as its own button, without asking
            let _ = app.emit_to("recbar", "rec-cancel", ());
        }
        let armed = shared.armed.load(SeqCst);
        if !armed {
            drag = None; // switched off from the bar
        } else {
            if pressed.is_some() {
                *shared.seen.lock().unwrap() = Some(Instant::now());
            }
            // nothing may end up on top of the bar: it is the way out
            if tick % 32 == 0 {
                let a = app.clone();
                let _ = app.run_on_main_thread(move || {
                    if let Some(w) = a.get_webview_window("recbar") {
                        raise(&w);
                    }
                });
            }
        }
        let Some(p) = cursor() else { continue };
        let hit = |p: POINT| region.contains(p) && !bar.contains(p);

        if !armed {
            if let Some(i) = pressed {
                if ripple && hit(p) && !shared.paused.load(SeqCst) {
                    let (x, y) = region.fraction(p);
                    send(app, FxEvent { kind: "click", button: names[i], x, y, ..Default::default() });
                }
            }
            continue;
        }

        if drag.is_none() {
            if let Some(button) = pressed.filter(|_| hit(p)) {
                drag = Some(Drag { button, from: p, to: p, moved: false });
            }
        }
        let Some(d) = drag.as_mut() else { continue };
        let left = names[d.button] == "left";
        let far = (p.x - d.from.x).abs().max((p.y - d.from.y).abs()) >= MIN_DRAG;
        let changed = p.x != d.to.x || p.y != d.to.y;
        d.to = p;
        d.moved |= left && far;
        let event = |kind| {
            let (x, y) = region.fraction(d.from);
            let (x2, y2) = region.fraction(d.to);
            FxEvent { kind, button: names[d.button], x, y, x2, y2 }
        };
        if down[d.button] {
            if d.moved && changed {
                send(app, event("drag"));
            }
            continue;
        }
        // released: the mode stays on for the next box
        send(app, event(if d.moved { "dragend" } else { "miss" }));
        drag = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Feeds one poll per entry: (milliseconds, held, pressed-since-last-poll). Returns when it fired.
    fn run(polls: &[(u64, bool, bool)]) -> Vec<u64> {
        let start = Instant::now();
        let mut tap = DoubleTap::default();
        polls
            .iter()
            .filter(|(ms, held, since)| tap.feed(*held, *since, start + Duration::from_millis(*ms)))
            .map(|(ms, ..)| *ms)
            .collect()
    }

    #[test]
    fn one_press_does_nothing() {
        assert!(run(&[(0, true, true), (80, false, false), (2000, false, false)]).is_empty());
    }

    #[test]
    fn two_quick_presses_fire_once() {
        assert_eq!(run(&[(0, true, true), (80, false, false), (300, true, true), (380, false, false)]), [300]);
        // taps shorter than the polling interval
        assert_eq!(run(&[(0, false, true), (8, false, false), (200, false, true)]), [200]);
    }

    #[test]
    fn slow_presses_do_not_fire_but_the_second_starts_a_new_pair() {
        let slow = [(0, true, true), (60, false, false), (700, true, true), (760, false, false)];
        assert!(run(&slow).is_empty());
        let then_quick = [(0, true, true), (60, false, false), (700, true, true), (760, false, false), (900, true, true)];
        assert_eq!(run(&then_quick), [900]);
    }

    #[test]
    fn holding_the_key_never_fires_even_with_auto_repeat() {
        let mut held: Vec<(u64, bool, bool)> = (0..200).map(|i| (i * 8, true, i % 4 == 0)).collect();
        held.push((1600, false, false));
        assert!(run(&held).is_empty());
    }
}
