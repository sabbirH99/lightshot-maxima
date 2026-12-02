// Dev-only: lets the Settings UI render in a plain browser (no Tauri) for visual checks.
// Never imported in release builds (guarded by import.meta.env.DEV in main.tsx).
export {};

const state: Record<string, unknown> = {
  get_hotkey: "Ctrl+Q",
  get_hotkey_error: null,
  get_genie: true,
  get_sounds: true,
  get_save_folder: { path: "C:\\Users\\you\\Documents\\Lightshot Maxima", is_default: true, problem: null },
  "plugin:app|version": "0.3.0",
  get_experimental: { verdict: false, names: false, resetSecs: 60 },
  ffmpeg_available: true,
  get_rec_settings: {
    fps: 30,
    cursor: true,
    clip: "mp4",
    quality: "balanced",
    keep: true,
    ripple: true,
    sysaudio: true,
    mic: false,
  },
};

(window as unknown as Record<string, unknown>).__TAURI_INTERNALS__ = {
  metadata: {
    currentWindow: { label: new URLSearchParams(location.search).get("view") ?? "main" },
    currentWebview: { windowLabel: "main", label: "main" },
  },
  transformCallback: () => 1,
  unregisterCallback: () => {},
  convertFileSrc: (s: string) => s,
  invoke: async (cmd: string) => {
    if (cmd === "plugin:autostart|is_enabled") return true;
    if (cmd.startsWith("plugin:event|")) return 1;
    return cmd in state ? state[cmd] : null;
  },
};
