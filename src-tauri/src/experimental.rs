//! Settings of the experimental screenshot features (stored in config.json with the others).
use std::{fs, path::PathBuf};

use tauri::{AppHandle, State};

const DEFAULT_RESET_SECS: u64 = 60;

#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Experimental {
    /// "Correct" / "Wrong" labels
    pub verdict: bool,
    /// image name labels
    pub names: bool,
    /// the image names start over this long after the last exported one
    pub reset_secs: u64,
}

impl Default for Experimental {
    fn default() -> Self {
        Self { verdict: false, names: false, reset_secs: DEFAULT_RESET_SECS }
    }
}

impl Experimental {
    fn checked(mut self) -> Self {
        self.reset_secs = self.reset_secs.clamp(5, 24 * 60 * 60);
        self
    }
}

/// From the "experimental" entry of the config file; everything is off if it is missing or unreadable.
fn parse(config: &str) -> Experimental {
    serde_json::from_str::<serde_json::Value>(config)
        .ok()
        .and_then(|v| v.get("experimental").cloned())
        .and_then(|v| serde_json::from_value::<Experimental>(v).ok())
        .unwrap_or_default()
        .checked()
}

pub fn load(config: Option<PathBuf>) -> Experimental {
    config.and_then(|p| fs::read_to_string(p).ok()).map(|s| parse(&s)).unwrap_or_default()
}

#[tauri::command]
pub fn get_experimental(state: State<crate::AppState>) -> Experimental {
    *state.experimental.lock().unwrap()
}

#[tauri::command]
pub fn set_experimental(
    app: AppHandle,
    state: State<crate::AppState>,
    verdict: bool,
    names: bool,
    reset_secs: u64,
) {
    *state.experimental.lock().unwrap() = Experimental { verdict, names, reset_secs }.checked();
    crate::save_config(&app);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn off_by_default() {
        let off = Experimental { verdict: false, names: false, reset_secs: 60 };
        assert_eq!(parse(r#"{"hotkey":"Ctrl+Q"}"#), off);
        assert_eq!(parse("not json"), off);
        assert_eq!(load(None), off);
    }

    #[test]
    fn saved_values_come_back() {
        let on = Experimental { verdict: true, names: true, reset_secs: 300 };
        let config = serde_json::json!({ "experimental": on }).to_string();
        assert!(config.contains(r#""resetSecs":300"#));
        assert_eq!(parse(&config), on);
    }

    #[test]
    fn partial_and_out_of_range_values() {
        let v = parse(r#"{"experimental":{"names":true,"resetSecs":0}}"#);
        assert_eq!(v, Experimental { verdict: false, names: true, reset_secs: 5 });
    }
}
