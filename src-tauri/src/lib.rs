use std::{borrow::Cow, fs, sync::Mutex};

use tauri::{
    ipc::{InvokeBody, Request, Response},
    menu::{Menu, MenuItem},
    tray::TrayIconBuilder,
    AppHandle, Emitter, Manager, State, WindowEvent,
};
use tauri_plugin_global_shortcut::{GlobalShortcutExt, ShortcutState};

mod audio;
mod clock;
mod experimental;
mod fx;
mod rec;
mod saved;
mod sound;

const DEFAULT_HOTKEY: &str = "Ctrl+Shift+S";

struct Shot {
    x: i32,
    y: i32,
    w: u32,
    h: u32,
    raw: Vec<u8>, // RGBA, handed to the frontend as-is (no PNG round trip)
    active: bool, // monitor under the cursor when the hotkey was pressed
}

#[derive(serde::Serialize)]
struct ShotInfo {
    x: i32,
    y: i32,
    w: u32,
    h: u32,
    active: bool,
    /// right and bottom edge of the area not covered by the taskbar, same coordinates as x/y
    wr: i32,
    wb: i32,
}

/// The area not covered by the taskbar, on the monitor at this screen position.
fn work_area(x: i32, y: i32) -> Option<windows::Win32::Foundation::RECT> {
    use windows::Win32::{
        Foundation::POINT,
        Graphics::Gdi::{GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTONEAREST},
    };
    let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
    unsafe {
        GetMonitorInfoW(MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST), &mut info)
            .as_bool()
            .then_some(info.rcWork)
    }
}

#[derive(Default)]
struct AppState {
    capture: Mutex<Vec<Shot>>,
    hotkey: Mutex<String>,
    genie: Mutex<bool>,
    /// recording sounds (start and end)
    sounds: Mutex<bool>,
    /// when the running capture was asked for, and how long grabbing the screens took (for the log)
    capture_timing: Mutex<Option<(std::time::Instant, std::time::Duration)>>,
    hotkey_error: Mutex<Option<String>>,
    /// virtual-desktop bounds of the last capture: (min_x, min_y, max_x, max_y), physical px
    bounds: Mutex<(i32, i32, i32, i32)>,
    tray: Mutex<Option<tauri::tray::TrayIcon>>,
    rec: Mutex<rec::RecState>,
    /// main save folder picked by the user; None = Documents\Lightshot Maxima
    save_dir: Mutex<Option<std::path::PathBuf>>,
    saved: Mutex<saved::LastSaved>,
    experimental: Mutex<experimental::Experimental>,
}

fn config_path(app: &AppHandle) -> Option<std::path::PathBuf> {
    app.path().app_config_dir().ok().map(|d| d.join("config.json"))
}

fn load_config(app: &AppHandle) -> (String, bool, bool, rec::RecCfg) {
    let v = config_path(app)
        .and_then(|p| fs::read_to_string(p).ok())
        .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok());
    let hotkey = v
        .as_ref()
        .and_then(|v| v.get("hotkey").and_then(|h| h.as_str().map(String::from)))
        .unwrap_or_else(|| DEFAULT_HOTKEY.to_string());
    let genie = v.as_ref().and_then(|v| v.get("genie").and_then(|g| g.as_bool())).unwrap_or(true);
    let sounds = v.as_ref().and_then(|v| v.get("sounds").and_then(|g| g.as_bool())).unwrap_or(true);
    let mut rc = rec::RecCfg::default();
    if let Some(v) = v.as_ref() {
        if let Some(f) = v.get("fps").and_then(|f| f.as_u64()) {
            rc.fps = if f == 60 { 60 } else { 30 };
        }
        if let Some(c) = v.get("cursor").and_then(|c| c.as_bool()) {
            rc.cursor = c;
        }
        // new key name: older configs saved "clip" from when strip was the default, so ignore those
        if let Some(c) = v.get("clipmode").and_then(|c| c.as_str()) {
            rc.clip = if c == "mp4" { "mp4".into() } else { "strip".into() };
        }
        if let Some(q) = v.get("quality").and_then(|q| q.as_str()) {
            rc.quality = rec::norm_quality(q);
        }
        if let Some(k) = v.get("keep").and_then(|k| k.as_bool()) {
            rc.keep = k;
        }
        let flag = |key: &str, default: bool| v.get(key).and_then(|b| b.as_bool()).unwrap_or(default);
        rc.ripple = flag("ripple", rc.ripple);
        rc.sys_audio = flag("sysaudio", rc.sys_audio);
        rc.mic = flag("mic", rc.mic);
    }
    (hotkey, genie, sounds, rc)
}

fn load_folder(app: &AppHandle) -> Option<std::path::PathBuf> {
    let text = fs::read_to_string(config_path(app)?).ok()?;
    let v = serde_json::from_str::<serde_json::Value>(&text).ok()?;
    v.get("folder")?.as_str().filter(|p| !p.is_empty()).map(Into::into)
}

fn save_config(app: &AppHandle) {
    let st = app.state::<AppState>();
    let hotkey = st.hotkey.lock().unwrap().clone();
    let genie = *st.genie.lock().unwrap();
    let sounds = *st.sounds.lock().unwrap();
    let folder = st.save_dir.lock().unwrap().as_ref().map(|p| p.to_string_lossy().to_string());
    let rc = st.rec.lock().unwrap().cfg.clone();
    let exp = *st.experimental.lock().unwrap();
    if let Some(p) = config_path(app) {
        if let Some(dir) = p.parent() {
            let _ = fs::create_dir_all(dir);
        }
        let _ = fs::write(
            p,
            serde_json::json!({
                "hotkey": hotkey, "genie": genie, "sounds": sounds, "folder": folder,
                "fps": rc.fps, "cursor": rc.cursor, "clipmode": rc.clip, "quality": rc.quality, "keep": rc.keep,
                "ripple": rc.ripple, "sysaudio": rc.sys_audio, "mic": rc.mic,
                "experimental": exp
            })
            .to_string(),
        );
    }
}

fn grab(m: &xcap::Monitor) -> Result<Shot, String> {
    let img = m.capture_image().map_err(|e| e.to_string())?;
    let (w, h) = (img.width(), img.height());
    Ok(Shot {
        x: m.x().map_err(|e| e.to_string())?,
        y: m.y().map_err(|e| e.to_string())?,
        w,
        h,
        raw: img.into_raw(),
        active: false,
    })
}


fn do_capture(app: &AppHandle) -> Result<(), String> {
    let overlay = app.get_webview_window("overlay").ok_or("overlay window missing")?;
    if overlay.is_visible().unwrap_or(false) {
        return Ok(());
    }
    let asked = std::time::Instant::now();
    // capture EVERY monitor, one thread each (xcap::Monitor is not Send, so each thread
    // looks its monitor up itself); user picks the region, nothing pre-selected
    let count = xcap::Monitor::all().map_err(|e| e.to_string())?.len();
    let results: Vec<Result<Shot, String>> = std::thread::scope(|sc| {
        let hs: Vec<_> = (0..count)
            .map(|i| {
                sc.spawn(move || {
                    let ms = xcap::Monitor::all().map_err(|e| e.to_string())?;
                    let m = ms.get(i).ok_or("monitor disappeared")?;
                    grab(m)
                })
            })
            .collect();
        hs.into_iter()
            .map(|h| h.join().unwrap_or_else(|_| Err("capture thread panicked".to_string())))
            .collect()
    });
    let mut shots = Vec::new();
    for r in results {
        shots.push(r?);
    }
    if shots.is_empty() {
        return Err("no monitors".into());
    }
    if let Ok(cur) = app.cursor_position() {
        let (cx, cy) = (cur.x as i32, cur.y as i32);
        for s in shots.iter_mut() {
            s.active = cx >= s.x && cx < s.x + s.w as i32 && cy >= s.y && cy < s.y + s.h as i32;
        }
    }
    let min_x = shots.iter().map(|s| s.x).min().unwrap();
    let min_y = shots.iter().map(|s| s.y).min().unwrap();
    let max_x = shots.iter().map(|s| s.x + s.w as i32).max().unwrap();
    let max_y = shots.iter().map(|s| s.y + s.h as i32).max().unwrap();
    for s in shots.iter_mut() {
        s.x -= min_x;
        s.y -= min_y;
    }
    *app.state::<AppState>().capture_timing.lock().unwrap() = Some((asked, asked.elapsed()));
    *app.state::<AppState>().capture.lock().unwrap() = shots;
    *app.state::<AppState>().bounds.lock().unwrap() = (min_x, min_y, max_x, max_y);

    overlay
        .set_position(tauri::PhysicalPosition::new(min_x, min_y))
        .map_err(|e| e.to_string())?;
    overlay
        .set_size(tauri::PhysicalSize::new((max_x - min_x) as u32, (max_y - min_y) as u32))
        .map_err(|e| e.to_string())?;
    // the window is shown by the frontend (show_overlay) once the screenshot is painted
    app.emit_to("overlay", "capture-ready", ()).map_err(|e| e.to_string())?;
    Ok(())
}

/// `fresh`: a new screenshot (not the overlay coming back after an error).
#[tauri::command]
fn show_overlay(app: AppHandle, state: State<AppState>, fresh: bool) {
    if let Some(w) = app.get_webview_window("overlay") {
        let _ = w.show();
        let _ = w.set_focus();
    }
    if !fresh {
        return;
    }
    if let Some((asked, grab)) = state.capture_timing.lock().unwrap().take() {
        rec::log(&app, &format!("overlay shown {:?} after the hotkey (screen grab {grab:?})", asked.elapsed()));
    }
}

fn spawn_capture(app: &AppHandle) {
    let a = app.clone();
    std::thread::spawn(move || {
        if let Err(e) = do_capture(&a) {
            eprintln!("capture failed: {e}");
        }
    });
}

fn register_hotkey(app: &AppHandle, key: &str) -> Result<(), String> {
    let gs = app.global_shortcut();
    let _ = gs.unregister_all();
    gs.on_shortcut(key, |app, _sc, ev| {
        if ev.state() == ShortcutState::Pressed {
            if rec::is_starting(app) {
                // a second press while the recording is coming up: ignore
            } else if rec::is_recording(app) {
                // while recording, the hotkey is the stop key
                let _ = app.emit_to("recbar", "rec-stop", ());
            } else {
                spawn_capture(app);
            }
        }
    })
    .map_err(|e| e.to_string())
}

#[tauri::command]
fn get_capture_info(state: State<AppState>) -> Vec<ShotInfo> {
    let (min_x, min_y, _, _) = *state.bounds.lock().unwrap();
    state
        .capture
        .lock()
        .unwrap()
        .iter()
        .map(|s| {
            let (right, bottom) = (s.x + s.w as i32, s.y + s.h as i32);
            let (wr, wb) = work_area(min_x + s.x + s.w as i32 / 2, min_y + s.y + s.h as i32 / 2)
                .map(|a| ((a.right - min_x).min(right), (a.bottom - min_y).min(bottom)))
                .unwrap_or((right, bottom));
            ShotInfo { x: s.x, y: s.y, w: s.w, h: s.h, active: s.active, wr, wb }
        })
        .collect()
}

#[tauri::command]
fn get_capture(state: State<AppState>, index: usize) -> Result<Response, String> {
    state
        .capture
        .lock()
        .unwrap()
        .get_mut(index)
        .map(|s| Response::new(std::mem::take(&mut s.raw))) // moved out, not copied
        .ok_or_else(|| "no capture".to_string())
}

#[tauri::command]
fn hide_overlay(app: AppHandle, state: State<AppState>) {
    state.capture.lock().unwrap().clear();
    if let Some(w) = app.get_webview_window("overlay") {
        let _ = w.hide();
    }
}

#[tauri::command]
fn get_hotkey(state: State<AppState>) -> String {
    state.hotkey.lock().unwrap().clone()
}

#[tauri::command]
fn set_hotkey(app: AppHandle, state: State<AppState>, key: String) -> Result<(), String> {
    let old = state.hotkey.lock().unwrap().clone();
    if let Err(e) = register_hotkey(&app, &key) {
        let _ = register_hotkey(&app, &old); // restore
        return Err(e);
    }
    *state.hotkey.lock().unwrap() = key;
    *state.hotkey_error.lock().unwrap() = None;
    save_config(&app);
    Ok(())
}

/// Set when the saved hotkey could not be registered at startup (e.g. another app owns it).
#[tauri::command]
fn get_hotkey_error(state: State<AppState>) -> Option<String> {
    state.hotkey_error.lock().unwrap().clone()
}

#[tauri::command]
fn get_genie(state: State<AppState>) -> bool {
    *state.genie.lock().unwrap()
}

#[tauri::command]
fn set_genie(app: AppHandle, state: State<AppState>, on: bool) {
    *state.genie.lock().unwrap() = on;
    save_config(&app);
}

#[tauri::command]
fn get_sounds(state: State<AppState>) -> bool {
    *state.sounds.lock().unwrap()
}

#[tauri::command]
fn set_sounds(app: AppHandle, state: State<AppState>, on: bool) {
    *state.sounds.lock().unwrap() = on;
    save_config(&app);
}

/// Where the "squeeze into tray" animation should land, in overlay (image) pixels.
#[tauri::command]
fn get_tray_target(app: AppHandle, state: State<AppState>) -> (f64, f64) {
    let (min_x, min_y, max_x, max_y) = *state.bounds.lock().unwrap();
    let inside = |x: f64, y: f64| {
        x >= min_x as f64 && x < max_x as f64 && y >= min_y as f64 && y < max_y as f64
    };
    let from_tray = state
        .tray
        .lock()
        .unwrap()
        .as_ref()
        .and_then(|t| t.rect().ok().flatten())
        .and_then(|r| {
            let p = r.position.to_physical::<f64>(1.0);
            let s = r.size.to_physical::<f64>(1.0);
            let c = (p.x + s.width / 2.0, p.y + s.height / 2.0);
            (s.width > 0.0 && inside(c.0, c.1)).then_some(c)
        });
    let (x, y) = from_tray.unwrap_or_else(|| {
        // fallback: bottom-right of the primary monitor, where the Windows tray lives
        match app.primary_monitor() {
            Ok(Some(m)) => (
                m.position().x as f64 + m.size().width as f64 - 90.0,
                m.position().y as f64 + m.size().height as f64 - 16.0,
            ),
            _ => (max_x as f64 - 90.0, max_y as f64 - 16.0),
        }
    });
    (x - min_x as f64, y - min_y as f64)
}

#[tauri::command]
fn trigger_capture(app: AppHandle) {
    // let the settings window hide first so it is not in the shot
    if let Some(m) = app.get_webview_window("main") {
        let _ = m.hide();
    }
    let a = app.clone();
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(250));
        if let Err(e) = do_capture(&a) {
            eprintln!("capture failed: {e}");
        }
    });
}

fn header(req: &Request, name: &str) -> Result<String, String> {
    req.headers()
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(String::from)
        .ok_or_else(|| format!("missing header {name}"))
}

#[tauri::command]
fn copy_image(request: Request) -> Result<(), String> {
    let width: usize = header(&request, "width")?.parse().map_err(|_| "bad width")?;
    let height: usize = header(&request, "height")?.parse().map_err(|_| "bad height")?;
    let InvokeBody::Raw(bytes) = request.body() else {
        return Err("expected raw body".into());
    };
    let mut cb = arboard::Clipboard::new().map_err(|e| e.to_string())?;
    cb.set_image(arboard::ImageData { width, height, bytes: Cow::Borrowed(bytes) })
        .map_err(|e| e.to_string())
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        // a second copy would fight the first one for the hotkey: focus the running one instead
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            if let Some(w) = app.get_webview_window("main") {
                let _ = w.show();
                let _ = w.set_focus();
            }
        }))
        .plugin(tauri_plugin_global_shortcut::Builder::new().build())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_autostart::init(
            tauri_plugin_autostart::MacosLauncher::LaunchAgent,
            Some(vec!["--hidden"]),
        ))
        .manage(AppState::default())
        .invoke_handler(tauri::generate_handler![
            get_capture_info,
            get_capture,
            show_overlay,
            hide_overlay,
            get_hotkey,
            set_hotkey,
            rec::start_recording,
            rec::stop_recording,
            rec::get_thumb,
            rec::finish_recording,
            rec::copy_file,
            rec::ffmpeg_available,
            rec::log_line,
            rec::discard_recording,
            rec::get_rec_settings,
            rec::set_rec_settings,
            rec::get_rec_audio,
            rec::set_rec_audio,
            rec::set_highlight,
            rec::highlight_pointer,
            rec::cancel_recording,
            rec::set_recording_paused,
            get_sounds,
            set_sounds,
            experimental::get_experimental,
            experimental::set_experimental,
            get_hotkey_error,
            get_genie,
            set_genie,
            get_tray_target,
            trigger_capture,
            copy_image,
            saved::save_image,
            saved::save_strip,
            saved::show_saved_toast,
            saved::close_toast,
            saved::reveal_saved,
            saved::get_save_folder,
            saved::choose_save_folder,
            saved::reset_save_folder,
            saved::screenshot_path
        ])
        .on_window_event(|win, ev| {
            if win.label() == "main" {
                if let WindowEvent::CloseRequested { api, .. } = ev {
                    api.prevent_close();
                    let _ = win.hide();
                }
            }
        })
        .setup(|app| {
            let handle = app.handle().clone();

            // launched by Windows at login: stay quietly in the tray
            if std::env::args().any(|a| a == "--hidden") {
                if let Some(w) = app.get_webview_window("main") {
                    let _ = w.hide();
                }
            }

            for label in ["overlay", "rec-outline", "rec-fx", "recbar", "toast"] {
                if let Some(w) = app.get_webview_window(label) {
                    fx::no_transitions(&w);
                }
            }
            std::thread::spawn(rec::find_ffmpeg); // looked up once, before the first recording

            let (key, genie, sounds, rec_cfg) = load_config(&handle);
            *app.state::<AppState>().sounds.lock().unwrap() = sounds;
            *app.state::<AppState>().save_dir.lock().unwrap() = load_folder(&handle);
            app.state::<AppState>().rec.lock().unwrap().cfg = rec_cfg;
            *app.state::<AppState>().experimental.lock().unwrap() = experimental::load(config_path(&handle));
            *app.state::<AppState>().hotkey.lock().unwrap() = key.clone();
            *app.state::<AppState>().genie.lock().unwrap() = genie;
            if let Err(e) = register_hotkey(&handle, &key) {
                eprintln!("hotkey {key} failed: {e}");
                *app.state::<AppState>().hotkey_error.lock().unwrap() =
                    Some(format!("Hotkey {key} could not be registered: {e}. Another app may be using it. Pick a different one."));
            }

            let cap = MenuItem::with_id(app, "capture", "Capture", true, None::<&str>)?;
            let set = MenuItem::with_id(app, "settings", "Settings", true, None::<&str>)?;
            let quit = MenuItem::with_id(app, "quit", "Quit", true, None::<&str>)?;
            let menu = Menu::with_items(app, &[&cap, &set, &quit])?;
            let tray = TrayIconBuilder::new()
                .icon(app.default_window_icon().unwrap().clone())
                .tooltip("Lightshot Maxima")
                .menu(&menu)
                .on_menu_event(|app, ev| match ev.id.as_ref() {
                    "capture" => spawn_capture(app),
                    "settings" => {
                        if let Some(w) = app.get_webview_window("main") {
                            let _ = w.show();
                            let _ = w.set_focus();
                        }
                    }
                    "quit" => app.exit(0),
                    _ => {}
                })
                .build(app)?;
            *app.state::<AppState>().tray.lock().unwrap() = Some(tray);
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("error while running app");
}
