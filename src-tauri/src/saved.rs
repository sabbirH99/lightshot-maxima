//! Where saved files go, and the "saved" toast that shows them in Explorer.
//!
//! The user picks one main folder (default: Documents\Lightshot Maxima). Inside it the app keeps
//! `Images` (screenshots, frame strips) and `Videos` (recordings), created whenever needed. If the
//! chosen folder cannot be used, the default one takes over and the user is told.

use std::{
    fs,
    path::{Path, PathBuf},
};

use serde::Serialize;
use tauri::{ipc::InvokeBody, ipc::Request, AppHandle, Emitter, Manager, PhysicalPosition, PhysicalSize, State};
use tauri_plugin_dialog::DialogExt;
#[cfg(windows)]
use windows::{
    core::{HSTRING, PCWSTR},
    Win32::{
        Foundation::HWND,
        System::Com::{CoInitializeEx, CoTaskMemFree, CoUninitialize, COINIT_APARTMENTTHREADED},
        UI::{
            Shell::{Common::ITEMIDLIST, SHOpenFolderAndSelectItems, SHParseDisplayName, ShellExecuteW},
            WindowsAndMessaging::{
                AllowSetForegroundWindow, SetWindowPos, ShowWindow, ASFW_ANY, HWND_TOPMOST, SWP_NOACTIVATE, SWP_NOMOVE,
                SWP_NOSIZE, SWP_SHOWWINDOW, SW_HIDE, SW_SHOWNORMAL,
            },
        },
    },
};

use super::AppState;

#[derive(Clone, Copy)]
pub enum Kind {
    Images,
    Videos,
}

impl Kind {
    fn sub(self) -> &'static str {
        match self {
            Kind::Images => "Images",
            Kind::Videos => "Videos",
        }
    }
}

// ---------------------------------------------------------------- folders

/// `main\Images` or `main\Videos`, created if missing and checked to be writable.
pub fn ensure(main: &Path, kind: Kind) -> Result<PathBuf, String> {
    if !main.is_absolute() {
        return Err("not a full path".into());
    }
    let dir = main.join(kind.sub());
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    // folder permissions cannot be read reliably: writing a file is the test
    let probe = dir.join(format!(".lsm-write-test-{}", std::process::id()));
    fs::OpenOptions::new().write(true).create_new(true).open(&probe).map_err(|e| e.to_string())?;
    let _ = fs::remove_file(probe);
    Ok(dir)
}

/// The folder to save into: the chosen one, or the default (with a warning) if that cannot be used.
pub fn pick_dir(chosen: Option<&Path>, default: &Path, kind: Kind) -> Result<(PathBuf, Option<String>), String> {
    let mut warning = None;
    if let Some(main) = chosen {
        match ensure(main, kind) {
            Ok(dir) => return Ok((dir, None)),
            Err(e) => {
                warning = Some(format!("Your save folder could not be used ({e}). Saved in the default folder instead."))
            }
        }
    }
    ensure(default, kind).map(|dir| (dir, warning))
}

/// Creates a new empty file called `name` in `dir`, or "name (2)" and so on: nothing is overwritten.
pub fn reserve(dir: &Path, name: &str) -> Result<PathBuf, String> {
    let (stem, ext) = name.rsplit_once('.').map_or((name, String::new()), |(s, e)| (s, format!(".{e}")));
    for n in 1..1000 {
        let file = if n == 1 { format!("{stem}{ext}") } else { format!("{stem} ({n}){ext}") };
        let path = dir.join(file);
        match fs::OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(_) => return Ok(path),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e.to_string()),
        }
    }
    Err("too many files with that name".into())
}

pub fn default_main(app: &AppHandle) -> Result<PathBuf, String> {
    // Tauri asks Windows, so a Documents folder moved into OneDrive is followed
    app.path().document_dir().map(|d| d.join("Lightshot Maxima")).map_err(|e| e.to_string())
}

fn chosen(app: &AppHandle) -> Option<PathBuf> {
    app.state::<AppState>().save_dir.lock().unwrap().clone()
}

pub fn dir_for(app: &AppHandle, kind: Kind) -> Result<(PathBuf, Option<String>), String> {
    pick_dir(chosen(app).as_deref(), &default_main(app)?, kind)
}

#[derive(Serialize)]
pub struct FolderInfo {
    path: String,
    is_default: bool,
    /// why the chosen folder cannot be used right now
    problem: Option<String>,
}

fn folder_info(app: &AppHandle) -> Result<FolderInfo, String> {
    let custom = chosen(app);
    let problem = custom.as_deref().and_then(|m| {
        ensure(m, Kind::Images).and(ensure(m, Kind::Videos)).err()
    });
    let path = match &custom {
        Some(p) => p.clone(),
        None => default_main(app)?,
    };
    Ok(FolderInfo { path: path.to_string_lossy().into(), is_default: custom.is_none(), problem })
}

#[tauri::command]
pub fn get_save_folder(app: AppHandle) -> Result<FolderInfo, String> {
    folder_info(&app)
}

/// The folder picker runs here, so the page never hands a path to the app.
#[tauri::command]
pub async fn choose_save_folder(app: AppHandle) -> Result<FolderInfo, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let default = default_main(&app)?;
        let mut dialog = app.dialog().file().set_title("Folder for saved images and videos");
        if let Some(window) = app.get_webview_window("main") {
            dialog = dialog.set_parent(&window);
        }
        let start = chosen(&app).filter(|p| p.is_dir()).unwrap_or_else(|| default.clone());
        let Some(picked) = dialog.set_directory(start).blocking_pick_folder() else {
            return folder_info(&app); // closed without choosing
        };
        let main = picked.into_path().map_err(|e| e.to_string())?;
        // create both subfolders now; a folder that cannot be written to is refused
        ensure(&main, Kind::Images)
            .and(ensure(&main, Kind::Videos))
            .map_err(|e| format!("That folder cannot be used: {e}"))?;
        *app.state::<AppState>().save_dir.lock().unwrap() = (main != default).then_some(main);
        super::save_config(&app);
        folder_info(&app)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub fn reset_save_folder(app: AppHandle) -> Result<FolderInfo, String> {
    *app.state::<AppState>().save_dir.lock().unwrap() = None;
    super::save_config(&app);
    let default = default_main(&app)?;
    let _ = ensure(&default, Kind::Images).and(ensure(&default, Kind::Videos));
    folder_info(&app)
}

/// Where the screenshot save dialog opens: `Images`, with a name that is still free.
#[tauri::command]
pub fn screenshot_path(app: AppHandle, name: String) -> Result<String, String> {
    let name: String = name.chars().filter(|c| c.is_ascii_alphanumeric() || "-_.".contains(*c)).collect();
    let (dir, warning) = dir_for(&app, Kind::Images)?;
    app.state::<AppState>().saved.lock().unwrap().dialog_warning = warning;
    let free = reserve(&dir, &name)?;
    let _ = fs::remove_file(&free); // only the name was wanted
    Ok(free.to_string_lossy().into())
}

// ---------------------------------------------------------------- what was saved

/// The files of the latest save: the only ones the toast can show in Explorer.
#[derive(Default)]
pub struct LastSaved {
    files: Vec<PathBuf>,
    warning: Option<String>,
    /// fallback notice from opening the screenshot dialog
    dialog_warning: Option<String>,
    toast_id: u64,
}

pub fn begin(app: &AppHandle, file: PathBuf, warning: Option<String>) {
    let state = app.state::<AppState>();
    let mut s = state.saved.lock().unwrap();
    s.files = vec![file];
    s.warning = warning;
}

fn also(app: &AppHandle, file: PathBuf, warning: Option<String>) {
    let state = app.state::<AppState>();
    let mut s = state.saved.lock().unwrap();
    s.files.push(file);
    s.warning = s.warning.take().or(warning);
}

fn body<'a>(request: &'a Request) -> Result<&'a [u8], String> {
    match request.body() {
        InvokeBody::Raw(bytes) => Ok(bytes),
        _ => Err("expected raw body".into()),
    }
}

/// A screenshot saved to the place picked in the save dialog.
#[tauri::command]
pub fn save_image(app: AppHandle, request: Request) -> Result<(), String> {
    let path = urlencoding::decode(&super::header(&request, "path")?)
        .map_err(|e| e.to_string())?
        .into_owned();
    fs::write(&path, body(&request)?).map_err(|e| e.to_string())?;
    let warning = app.state::<AppState>().saved.lock().unwrap().dialog_warning.take();
    begin(&app, PathBuf::from(path), warning);
    show_toast(&app);
    Ok(())
}

/// The frame-strip image of the recording that was just saved: same name, in `Images`.
#[tauri::command]
pub fn save_strip(app: AppHandle, request: Request) -> Result<(), String> {
    let video = app.state::<AppState>().saved.lock().unwrap().files.first().cloned().ok_or("no saved recording")?;
    let stem = video.file_stem().ok_or("bad name")?.to_string_lossy().to_string();
    let (dir, warning) = dir_for(&app, Kind::Images)?;
    let path = reserve(&dir, &format!("{stem}.png"))?;
    if let Err(e) = fs::write(&path, body(&request)?) {
        let _ = fs::remove_file(&path);
        return Err(e.to_string());
    }
    also(&app, path, warning);
    Ok(())
}

// ---------------------------------------------------------------- toast

const TOAST_W: f64 = 360.0; // logical px (keep tauri.conf.json in step)
const TOAST_H: f64 = 84.0;

#[derive(Clone, Serialize)]
pub struct Toast {
    id: u64,
    name: String,
    note: String,
    warning: Option<String>,
}

fn toast_content(s: &LastSaved) -> Option<Toast> {
    let first = s.files.first()?;
    let name = first.file_name()?.to_string_lossy().to_string();
    let folder = first.parent().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().to_string());
    let mut note = format!("Saved in {}", folder.unwrap_or_else(|| "folder".into()));
    if s.files.len() > 1 {
        note.push_str(" (frame strip in Images)");
    }
    Some(Toast { id: s.toast_id, name, note, warning: s.warning.clone() })
}

/// Shows (or replaces) the toast for the latest save. Silent; it never takes the focus and, being
/// excluded from capture, never appears in a recording or screenshot.
pub fn show_toast(app: &AppHandle) {
    let toast = {
        let state = app.state::<AppState>();
        let mut s = state.saved.lock().unwrap();
        s.toast_id += 1;
        toast_content(&s)
    };
    let Some(toast) = toast else { return };
    let a = app.clone();
    let _ = app.run_on_main_thread(move || {
        let Some(w) = a.get_webview_window("toast") else { return };
        let _ = w.set_content_protected(true);
        let at = a.cursor_position().map(|p| (p.x as i32, p.y as i32)).unwrap_or((0, 0));
        let Some(area) = super::work_area(&a, at.0, at.1) else { return };
        // move onto that monitor first: its display scaling then applies
        let _ = w.set_position(PhysicalPosition::new(area.left, area.top));
        let sf = w.scale_factor().unwrap_or(1.0);
        let (tw, th, gap) = ((TOAST_W * sf) as i32, (TOAST_H * sf) as i32, (12.0 * sf) as i32);
        let _ = w.set_size(PhysicalSize::new(tw as u32, th as u32));
        let _ = w.set_position(PhysicalPosition::new(area.right - tw - gap, area.bottom - th - gap));
        let _ = a.emit_to("toast", "toast", toast);
        // Tauri's show() would activate the window, so it is shown directly
        #[cfg(windows)]
        if let Ok(h) = w.hwnd() {
            unsafe {
                let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW;
                let _ = SetWindowPos(HWND(h.0 as _), Some(HWND_TOPMOST), 0, 0, 0, 0, flags);
            }
        }
        // the toast window is configured unfocusable, so show() does not steal the focus here
        #[cfg(not(windows))]
        {
            let _ = w.set_always_on_top(true);
            let _ = w.show();
        }
    });
}

#[tauri::command]
pub fn show_saved_toast(app: AppHandle) {
    show_toast(&app);
}

/// Main thread only (a synchronous command).
#[tauri::command]
pub fn close_toast(app: AppHandle, state: State<AppState>, id: u64) {
    if state.saved.lock().unwrap().toast_id != id {
        return; // a newer toast has taken its place
    }
    #[cfg(windows)]
    if let Some(Ok(h)) = app.get_webview_window("toast").map(|w| w.hwnd()) {
        unsafe {
            let _ = ShowWindow(HWND(h.0 as _), SW_HIDE);
        }
    }
    #[cfg(not(windows))]
    if let Some(w) = app.get_webview_window("toast") {
        let _ = w.hide();
    }
}

// ---------------------------------------------------------------- Explorer

/// Windows' own id for a path; works with any characters a file name can have.
#[cfg(windows)]
fn shell_id(path: &Path) -> Option<*mut ITEMIDLIST> {
    let mut id = std::ptr::null_mut();
    unsafe { SHParseDisplayName(&HSTRING::from(path.as_os_str()), None, &mut id, 0, None) }.ok()?;
    (!id.is_null()).then_some(id)
}

/// Finder: opens the folder with the file selected, or just the folder when the file is gone.
#[cfg(not(windows))]
fn reveal(path: &Path) -> Result<(), String> {
    let mut cmd = std::process::Command::new("open");
    if path.is_file() {
        cmd.arg("-R").arg(path);
    } else {
        let dir = path.parent().filter(|d| d.is_dir()).ok_or("the folder is gone")?;
        cmd.arg(dir);
    }
    cmd.status().map_err(|e| e.to_string())?.success().then_some(()).ok_or_else(|| "could not open Finder".to_string())
}

#[cfg(windows)]
fn reveal(path: &Path) -> Result<(), String> {
    let com = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok();
    let result = (|| {
        if path.is_file() {
            let id = shell_id(path).ok_or("Windows could not find the file")?;
            // opens the folder with this one file selected
            let done = unsafe { SHOpenFolderAndSelectItems(id, None, 0) };
            unsafe { CoTaskMemFree(Some(id as *const _)) };
            return done.map_err(|e| e.to_string());
        }
        // the file is gone: open the folder it was in
        let dir = path.parent().filter(|d| d.is_dir()).ok_or("the folder is gone")?;
        let dir = HSTRING::from(dir.as_os_str());
        let open = HSTRING::from("open");
        let r = unsafe { ShellExecuteW(None, &open, &dir, PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL) };
        (r.0 as usize > 32).then_some(()).ok_or_else(|| "could not open the folder".to_string())
    })();
    if com {
        unsafe { CoUninitialize() };
    }
    result
}

/// A click on the toast. It takes no path: only the file that toast announced can be shown.
#[tauri::command]
pub fn reveal_saved(app: AppHandle, state: State<AppState>, id: u64) {
    let file = {
        let s = state.saved.lock().unwrap();
        (s.toast_id == id).then(|| s.files.first().cloned()).flatten()
    };
    let Some(file) = file else { return };
    // the click was on our window: let Explorer come to the front
    #[cfg(windows)]
    unsafe {
        let _ = AllowSetForegroundWindow(ASFW_ANY);
    }
    std::thread::spawn(move || {
        if let Err(e) = reveal(&file) {
            super::rec::log(&app, &format!("show in folder failed: {e}"));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fresh folder whose name has spaces, a comma and non-ASCII characters.
    fn sandbox(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("lsm test, ünïcode বাংলা 日本 {tag} {}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn subfolders_are_created_and_recreated() {
        let root = sandbox("create");
        let main = root.join("My Folder");
        let (videos, warning) = pick_dir(Some(&main), &root.join("default"), Kind::Videos).unwrap();
        assert!(videos == main.join("Videos") && videos.is_dir() && warning.is_none());
        let (images, _) = pick_dir(Some(&main), &root.join("default"), Kind::Images).unwrap();
        assert!(images == main.join("Images") && images.is_dir());
        fs::remove_dir_all(&main).unwrap();
        assert!(pick_dir(Some(&main), &root.join("default"), Kind::Videos).unwrap().0.is_dir());
        assert!(!root.join("default").exists(), "the default folder is only made when used");
        assert_eq!(fs::read_dir(main.join("Videos")).unwrap().count(), 0, "the write test leaves nothing behind");
        // a folder the user picked that is itself called Videos is still the main folder
        let odd = root.join("Videos");
        assert_eq!(pick_dir(Some(&odd), &root, Kind::Videos).unwrap().0, odd.join("Videos"));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn an_unusable_folder_falls_back_to_the_default_and_says_so() {
        let root = sandbox("fallback");
        let file = root.join("not a folder");
        fs::write(&file, b"x").unwrap();
        // a path through a file, a relative path, and a drive that does not exist
        let missing_drive = (b'D'..=b'Z')
            .map(|c| PathBuf::from(format!("{}:\\lsm", c as char)))
            .find(|p| !Path::new(&p.to_string_lossy()[..3]).exists())
            .unwrap();
        for bad in [file.join("inside"), PathBuf::from("relative\\folder"), missing_drive] {
            let (dir, warning) = pick_dir(Some(&bad), &root.join("default"), Kind::Videos).unwrap();
            assert_eq!(dir, root.join("default").join("Videos"), "{bad:?}");
            assert!(warning.unwrap().contains("could not be used"), "{bad:?}");
        }
        assert!(pick_dir(Some(&file.join("a")), &file.join("b"), Kind::Videos).is_err());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn nothing_is_overwritten() {
        let root = sandbox("names");
        fs::write(root.join("rec, one.mp4"), b"keep me").unwrap();
        let second = reserve(&root, "rec, one.mp4").unwrap();
        let third = reserve(&root, "rec, one.mp4").unwrap();
        assert_eq!(second.file_name().unwrap(), "rec, one (2).mp4");
        assert_eq!(third.file_name().unwrap(), "rec, one (3).mp4");
        assert_eq!(fs::read(root.join("rec, one.mp4")).unwrap(), b"keep me");
        fs::remove_dir_all(root).unwrap();
    }

    /// Only asks Windows to resolve the path; no Explorer window is opened.
    #[test]
    fn windows_resolves_awkward_paths_for_explorer() {
        let root = sandbox("shell");
        let file = root.join("clip, with (2) spaces & ünïcode ছবি.mp4");
        fs::write(&file, b"x").unwrap();
        let com = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok();
        let id = shell_id(&file).expect("shell id");
        unsafe { CoTaskMemFree(Some(id as *const _)) };
        assert!(shell_id(&root.join("gone.mp4")).is_none());
        if com {
            unsafe { CoUninitialize() };
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn toast_names_the_recording_first() {
        let mut s = LastSaved { files: vec![PathBuf::from(r"C:\a\Videos\rec-1.mp4")], ..Default::default() };
        let t = toast_content(&s).unwrap();
        assert!(t.name == "rec-1.mp4" && t.note == "Saved in Videos" && t.warning.is_none());
        s.files.push(PathBuf::from(r"C:\a\Images\rec-1.png"));
        assert_eq!(toast_content(&s).unwrap().note, "Saved in Videos (frame strip in Images)");
        assert!(toast_content(&LastSaved::default()).is_none());
    }
}
