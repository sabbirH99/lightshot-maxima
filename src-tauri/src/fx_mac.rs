//! macOS twin of fx.rs: input watched during a recording (click ripples, highlight mode, Esc Esc) and
//! the helper-window plumbing. Same public surface as the Windows module, so rec_mac.rs reads like rec.rs.
//!
//! The `rec-fx` window covers the recorded region, is click-through, and is part of the video. A thread
//! polls the mouse and tells it what to draw. Highlight mode makes the window catch the mouse instead.
//! Buttons and Esc are read with CGEventSource state, which needs no Accessibility permission.

use std::{
    sync::{
        atomic::{AtomicBool, Ordering::SeqCst},
        Arc, Mutex,
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

use tauri::{AppHandle, Emitter, Manager, WebviewWindow};

const MIN_DRAG: i32 = 8; // physical px: anything shorter is a plain click
const DOUBLE_TAP: Duration = Duration::from_millis(500);
const KEY_ESCAPE: u16 = 53;

#[derive(Default)]
struct DoubleTap {
    was_down: bool,
    first: Option<Instant>,
}

impl DoubleTap {
    fn feed(&mut self, held: bool, now: Instant) -> bool {
        let pressed = !self.was_down && held;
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

/// macOS has no window-transition switch to flip (the helper windows appear without animation).
pub fn no_transitions(_w: &WebviewWindow) {}

/// Returns once the screen shows what the windows look like now.
pub fn wait_for_compositor() {
    std::thread::sleep(Duration::from_millis(60));
}

/// Raise a window above the other always-on-top windows without giving it focus.
pub fn raise(w: &WebviewWindow) {
    let _ = w.set_always_on_top(true);
}

/// Highlight mode: the effects window stops being click-through so drags draw boxes. Main thread only.
pub fn set_blocking(app: &AppHandle, block: bool) {
    if let Some(w) = app.get_webview_window("rec-fx") {
        let _ = w.set_ignore_cursor_events(!block);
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

type Pt = (i32, i32);

impl Area {
    fn contains(&self, p: Pt) -> bool {
        p.0 >= self.x && p.0 < self.x + self.w && p.1 >= self.y && p.1 < self.y + self.h
    }

    /// Position as fractions of the area (clamped), so display scaling does not matter.
    fn fraction(&self, p: Pt) -> (f64, f64) {
        let f = |v: i32, len: i32| (v as f64 / len.max(1) as f64).clamp(0.0, 1.0);
        (f(p.0 - self.x, self.w), f(p.1 - self.y, self.h))
    }
}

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

struct Drag {
    button: usize,
    from: Pt,
    to: Pt,
    moved: bool,
}

#[derive(Default)]
struct Shared {
    armed: AtomicBool,
    stop: AtomicBool,
    paused: AtomicBool,
    seen: Mutex<Option<Instant>>,
}

fn disarm(app: &AppHandle, shared: &Arc<Shared>) {
    if !shared.armed.swap(false, SeqCst) {
        return;
    }
    let (a, s) = (app.clone(), shared.clone());
    let _ = app.run_on_main_thread(move || {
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

    pub fn arm(&self, on: bool) {
        self.shared.armed.store(on, SeqCst);
        set_blocking(&self.app, on);
        send(&self.app, FxEvent { kind: if on { "arm" } else { "cancel" }, ..Default::default() });
    }

    /// Safety net: if highlight mode is on but the thread never sees a press, switch it off rather than
    /// leave an invisible layer blocking the region.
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
        self.shared.armed.store(false, SeqCst);
        let a = self.app.clone();
        let _ = self.app.run_on_main_thread(move || set_blocking(&a, false));
        send(&self.app, FxEvent { kind: "cancel", ..Default::default() });
    }
}

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGEventSourceButtonState(state_id: i32, button: u32) -> bool;
    fn CGEventSourceKeyState(state_id: i32, key: u16) -> bool;
}

const COMBINED_SESSION_STATE: i32 = 0; // kCGEventSourceStateCombinedSessionState

/// 0 = left, 1 = right
fn button_down(button: u32) -> bool {
    unsafe { CGEventSourceButtonState(COMBINED_SESSION_STATE, button) }
}

fn esc_down() -> bool {
    unsafe { CGEventSourceKeyState(COMBINED_SESSION_STATE, KEY_ESCAPE) }
}

fn poll(app: &AppHandle, region: Area, bar: Area, ripple: bool, shared: &Arc<Shared>) {
    let names = ["left", "right"];
    let read = |i: usize| button_down(i as u32);
    let mut was_down = [read(0), read(1)];
    let mut drag: Option<Drag> = None;
    let mut esc = DoubleTap { was_down: esc_down(), first: None };
    let mut tick = 0u32;
    while !shared.stop.load(SeqCst) {
        std::thread::sleep(Duration::from_millis(8));
        tick = tick.wrapping_add(1);
        let mut down = [false; 2];
        let mut pressed = None;
        for i in 0..2 {
            let held = read(i);
            down[i] = held;
            if !was_down[i] && held {
                pressed = Some(i);
            }
            was_down[i] = held;
        }
        if esc.feed(esc_down(), Instant::now()) {
            let _ = app.emit_to("recbar", "rec-cancel", ());
        }
        let armed = shared.armed.load(SeqCst);
        if !armed {
            drag = None;
        } else {
            if pressed.is_some() {
                *shared.seen.lock().unwrap() = Some(Instant::now());
            }
            if tick % 32 == 0 {
                let a = app.clone();
                let _ = app.run_on_main_thread(move || {
                    if let Some(w) = a.get_webview_window("recbar") {
                        raise(&w);
                    }
                });
            }
        }
        // physical px in the same space as the regions (Tauri's own cursor position)
        let Ok(c) = app.cursor_position() else { continue };
        let p: Pt = (c.x as i32, c.y as i32);
        let hit = |p: Pt| region.contains(p) && !bar.contains(p);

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
        let far = (p.0 - d.from.0).abs().max((p.1 - d.from.1).abs()) >= MIN_DRAG;
        let changed = p != d.to;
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
        send(app, event(if d.moved { "dragend" } else { "miss" }));
        drag = None;
    }
}
