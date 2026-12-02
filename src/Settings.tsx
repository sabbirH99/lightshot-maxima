import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { getVersion } from "@tauri-apps/api/app";
import { enable, disable, isEnabled } from "@tauri-apps/plugin-autostart";
import { EXPERIMENTAL_OFF, Experimental, RESET_CHOICES, loadExperimental } from "./experimental";

const MODS = ["Control", "Shift", "Alt", "Meta"];

function toAccelerator(e: React.KeyboardEvent): string | null {
  if (MODS.includes(e.key)) return null;
  let key = e.code;
  if (key.startsWith("Key")) key = key.slice(3);
  else if (key.startsWith("Digit")) key = key.slice(5);
  const parts: string[] = [];
  if (e.ctrlKey) parts.push("Ctrl");
  if (e.altKey) parts.push("Alt");
  if (e.shiftKey) parts.push("Shift");
  if (e.metaKey) parts.push("Super");
  parts.push(key);
  return parts.join("+");
}

type RecCfg = {
  fps: number;
  cursor: boolean;
  clip: string;
  quality: string;
  keep: boolean;
  ripple: boolean;
  sysaudio: boolean;
  mic: boolean;
};
type Page = "home" | "recording" | "shortcuts";
type Folder = { path: string; is_default: boolean; problem: string | null };

/* ---------- small building blocks ---------- */

const Key = ({ k }: { k: string }) => <kbd className="key">{k}</kbd>;

function Toggle(props: {
  checked: boolean;
  onChange: (v: boolean) => void;
  title: string;
  desc?: string;
}) {
  return (
    <label className="row toggle">
      <span className="row-text">
        <span className="row-title">{props.title}</span>
        {props.desc && <span className="row-desc">{props.desc}</span>}
      </span>
      <input type="checkbox" checked={props.checked} onChange={(e) => props.onChange(e.target.checked)} />
      <span className="switch" aria-hidden="true" />
    </label>
  );
}

function Segmented<T extends string | number>(props: {
  title: string;
  desc?: string;
  value: T;
  options: { value: T; label: string }[];
  onChange: (v: T) => void;
}) {
  return (
    <div className="row">
      <span className="row-text">
        <span className="row-title">{props.title}</span>
        {props.desc && <span className="row-desc">{props.desc}</span>}
      </span>
      <div className="seg">
        {props.options.map((o) => (
          <button
            key={String(o.value)}
            className={o.value === props.value ? "on" : ""}
            onClick={() => props.onChange(o.value)}
          >
            {o.label}
          </button>
        ))}
      </div>
    </div>
  );
}

const Icon = {
  home: (
    <svg viewBox="0 0 24 24"><path d="M3 11.5 12 4l9 7.5M5.5 10v9.5h13V10" /></svg>
  ),
  rec: (
    <svg viewBox="0 0 24 24"><rect x="3" y="6" width="13" height="12" rx="2.5" /><path d="m16 10.5 5-3v9l-5-3" /></svg>
  ),
  keys: (
    <svg viewBox="0 0 24 24"><rect x="2.5" y="6" width="19" height="12" rx="2.5" /><path d="M6.5 10h.01M10 10h.01M13.5 10h.01M17 10h.01M7 14h10" /></svg>
  ),
  cam: (
    <svg viewBox="0 0 24 24"><path d="M4 8h3l1.5-2h7L17 8h3v11H4z" /><circle cx="12" cy="13.5" r="3.5" /></svg>
  ),
};

/* ---------- pages ---------- */

export default function Settings() {
  const [page, setPage] = useState<Page>("home");
  const [hotkey, setHotkey] = useState("");
  const [recording, setRecording] = useState(false);
  const [msg, setMsg] = useState<{ ok: boolean; text: string } | null>(null);
  const [genie, setGenie] = useState(true);
  const [sounds, setSounds] = useState(true);
  const [version, setVersion] = useState("");
  const [folder, setFolder] = useState<Folder | null>(null);
  const [autostart, setAutostart] = useState(false);
  const [rec, setRec] = useState<RecCfg>({
    fps: 30,
    cursor: true,
    clip: "mp4",
    quality: "balanced",
    keep: true,
    ripple: true,
    sysaudio: true,
    mic: false,
  });
  const [ffmpeg, setFfmpeg] = useState<boolean | null>(null);
  const [exp, setExp] = useState<Experimental>(EXPERIMENTAL_OFF);

  // At launch this window can ask before the app has finished loading its saved settings
  // (the hotkey then comes back empty). Retry briefly until the values are there.
  const load = (attempt = 0) => {
    invoke<string>("get_hotkey")
      .then((h) => {
        if (!h && attempt < 15) {
          setTimeout(() => load(attempt + 1), 300);
          return;
        }
        setHotkey(h);
        if (!h) void invoke("log_line", { msg: "settings: get_hotkey still empty after retries" });
        // read the rest only once the app is ready, so none of it is a stale default
        void isEnabled().then(setAutostart).catch(() => {});
        void invoke<string | null>("get_hotkey_error").then((e) => e && setMsg({ ok: false, text: e }));
        void invoke<boolean>("get_genie").then(setGenie);
        void invoke<boolean>("get_sounds").then(setSounds);
        void loadExperimental().then(setExp);
        void invoke<Folder>("get_save_folder").then(setFolder).catch(() => {});
        void getVersion().then(setVersion).catch(() => {});
        void invoke<RecCfg>("get_rec_settings").then(setRec);
        void invoke<boolean>("ffmpeg_available").then(setFfmpeg);
      })
      .catch((e) => setMsg({ ok: false, text: `Could not read the hotkey: ${e}` }));
  };

  useEffect(() => {
    load();
    // the window can stay hidden in the tray for days: refresh whenever it is shown again
    const un = getCurrentWindow().onFocusChanged(({ payload }) => payload && load());
    // eslint-disable-next-line react-hooks/exhaustive-deps
    return () => {
      void un.then((f) => f());
    };
  }, []);

  const updateRec = (patch: Partial<RecCfg>) => {
    const next = { ...rec, ...patch };
    setRec(next);
    void invoke("set_rec_settings", { ...next });
  };

  const updateExp = (patch: Partial<Experimental>) => {
    const next = { ...exp, ...patch };
    setExp(next);
    void invoke("set_experimental", { ...next }).catch((e) =>
      setMsg({ ok: false, text: `Could not save the setting: ${e}` })
    );
  };

  const toggleAutostart = async (on: boolean) => {
    try {
      if (on) await enable();
      else await disable();
      setAutostart(on);
    } catch (err) {
      setMsg({ ok: false, text: `Could not change the startup setting: ${err}` });
    }
  };

  const toggleGenie = (on: boolean) => {
    setGenie(on);
    void invoke("set_genie", { on });
  };

  const toggleSounds = (on: boolean) => {
    setSounds(on);
    void invoke("set_sounds", { on });
  };

  const changeFolder = (command: "choose_save_folder" | "reset_save_folder") =>
    void invoke<Folder>(command)
      .then(setFolder)
      .catch((e) => setMsg({ ok: false, text: String(e) }));

  const onKey = async (e: React.KeyboardEvent) => {
    e.preventDefault();
    const acc = toAccelerator(e);
    if (!acc) return;
    setRecording(false);
    (e.target as HTMLElement).blur();
    try {
      await invoke("set_hotkey", { key: acc });
      setHotkey(acc);
      setMsg({ ok: true, text: "Hotkey saved." });
    } catch (err) {
      setMsg({ ok: false, text: `Could not use that hotkey: ${err}` });
    }
  };

  const parts = hotkey ? hotkey.split("+") : [];

  const nav: { id: Page; label: string; icon: JSX.Element }[] = [
    { id: "home", label: "Home", icon: Icon.home },
    { id: "recording", label: "Recording", icon: Icon.rec },
    { id: "shortcuts", label: "Shortcuts", icon: Icon.keys },
  ];

  return (
    <div className="app">
      <aside className="side">
        <div className="brand">
          <span className="logo">{Icon.cam}</span>
          <span>
            <b>Lightshot</b>
            <small>Maxima</small>
          </span>
        </div>
        <nav>
          {nav.map((n) => (
            <button key={n.id} className={page === n.id ? "on" : ""} onClick={() => setPage(n.id)}>
              {n.icon}
              {n.label}
            </button>
          ))}
        </nav>
        <div className="side-foot">
          <span className="live" /> Running in the tray
          {version && <span className="ver">v{version}</span>}
        </div>
        <div className="credit">© 2026 Sabbir Hossain</div>
      </aside>

      <main className="content">
        {msg && (
          <div className={`toast ${msg.ok ? "ok" : "bad"}`} onClick={() => setMsg(null)}>
            {msg.text}
          </div>
        )}

        {page === "home" && (
          <>
            <section className="hero">
              <button className="orb" onClick={() => void invoke("trigger_capture")} title="Capture now">
                <span className="ring" />
                <span className="ring r2" />
                <span className="orb-core">{Icon.cam}</span>
              </button>
              <div className="hero-text">
                <h1>Ready to capture</h1>
                <p>Press your hotkey anywhere on Windows, or click the button.</p>
                <div className="hotkey">
                  {recording ? (
                    <span className="press">Press the new combo…</span>
                  ) : parts.length ? (
                    parts.map((p, i) => <Key key={i} k={p} />)
                  ) : (
                    <span className="press">No hotkey set</span>
                  )}
                  <input
                    className="hk-input"
                    readOnly
                    aria-label="Change hotkey"
                    onFocus={() => setRecording(true)}
                    onBlur={() => setRecording(false)}
                    onKeyDown={onKey}
                  />
                  <span className="hk-btn">{recording ? "Listening" : "Change"}</span>
                </div>
              </div>
            </section>

            <section className="card">
              <Toggle
                title="Start with Windows"
                desc="Launches quietly in the tray when you sign in."
                checked={autostart}
                onChange={(v) => void toggleAutostart(v)}
              />
              <Toggle
                title="Genie effect"
                desc="A copied shot squeezes into the tray icon, like on a Mac."
                checked={genie}
                onChange={toggleGenie}
              />
              <Toggle
                title="Recording sounds"
                desc="A soft sound when a recording starts and when it ends. It is never part of the video."
                checked={sounds}
                onChange={toggleSounds}
              />
            </section>

            <section className="card">
              <div className="row folder">
                <span className="row-text">
                  <span className="row-title">Save folder</span>
                  <span className="folder-path" title={folder?.path}>{folder?.path ?? "…"}</span>
                  <span className="row-desc">
                    The app keeps two folders inside it: <b>Images</b> (screenshots, frame strips) and <b>Videos</b>.
                  </span>
                  {folder?.problem && (
                    <span className="row-desc bad">
                      This folder cannot be used right now ({folder.problem}). Files go to the default folder until it works.
                    </span>
                  )}
                </span>
                <span className="folder-actions">
                  <button className="btn" onClick={() => changeFolder("choose_save_folder")}>Change…</button>
                  <button className="btn quiet" disabled={folder?.is_default ?? true} onClick={() => changeFolder("reset_save_folder")}>
                    Reset to default
                  </button>
                </span>
              </div>
            </section>

            <h2 className="section-title">Experimental</h2>
            <p className="section-sub">
              New screenshot features that are still being tried out. A change applies from the next screenshot.
            </p>
            <section className="card">
              <Toggle
                title="Correct / Wrong labels"
                desc="A green or red label on a screenshot, from the toolbar or with C and W."
                checked={exp.verdict}
                onChange={(v) => updateExp({ verdict: v })}
              />
              <Toggle
                title="Image name labels"
                desc="Names screenshots Image A, Image B, Image C and so on, from the toolbar or with I."
                checked={exp.names}
                onChange={(v) => updateExp({ names: v })}
              />
              <Segmented
                title="Start again at Image A after"
                desc="Time since the last copied or saved screenshot that had an image name."
                value={exp.resetSecs}
                options={RESET_CHOICES}
                onChange={(v) => updateExp({ resetSecs: v })}
              />
            </section>

            <section className="chips">
              <span className={`chip ${ffmpeg ? "good" : "warn"}`}>
                <i /> {ffmpeg === null ? "Checking ffmpeg…" : ffmpeg ? "ffmpeg ready: small videos" : "ffmpeg not found"}
              </span>
              <span className="chip good">
                <i /> {rec.fps} fps · {rec.quality}
              </span>
              <span className="chip">
                <i /> {rec.keep ? "Hotkey stop: Save + Copy" : "Hotkey stop: Copy only"}
              </span>
            </section>
          </>
        )}

        {page === "recording" && (
          <>
            <h1 className="page-title">Video recording</h1>
            <p className="page-sub">Select a region, press <Key k="R" />, stop with the bar or your hotkey.</p>

            <section className="card">
              <Segmented
                title="Frame rate"
                desc="60 for fast animations, 30 for smaller files."
                value={rec.fps}
                options={[{ value: 30, label: "30 fps" }, { value: 60, label: "60 fps" }]}
                onChange={(v) => updateRec({ fps: v })}
              />
              <Segmented
                title="Video size"
                desc={ffmpeg ? "Shrunk by ffmpeg after you choose Save + Copy." : "Install ffmpeg for much smaller files."}
                value={rec.quality}
                options={[
                  { value: "small", label: "Small" },
                  { value: "balanced", label: "Balanced" },
                  { value: "high", label: "High" },
                ]}
                onChange={(v) => updateRec({ quality: v })}
              />
              <Toggle
                title="Show mouse cursor"
                desc="Draw the pointer in the video."
                checked={rec.cursor}
                onChange={(v) => updateRec({ cursor: v })}
              />
              <Toggle
                title="Show clicks"
                desc="A small ripple in the video at every mouse click."
                checked={rec.ripple}
                onChange={(v) => updateRec({ ripple: v })}
              />
            </section>

            <section className="card">
              <Toggle
                title="Record system sound"
                desc="What you hear. Can be muted from the recording bar."
                checked={rec.sysaudio}
                onChange={(v) => updateRec({ sysaudio: v })}
              />
              <Toggle
                title="Record microphone"
                desc="Your default microphone. Can be muted from the recording bar."
                checked={rec.mic}
                onChange={(v) => updateRec({ mic: v })}
              />
            </section>

            <section className="card">
              <Segmented
                title="Clipboard gets"
                desc="Video pastes as a file. Strip is one image of frames, for image-only apps."
                value={rec.clip}
                options={[{ value: "mp4", label: "Video" }, { value: "strip", label: "Frame strip" }]}
                onChange={(v) => updateRec({ clip: v })}
              />
              <Segmented
                title="Stopping with the hotkey"
                desc="The recording bar always shows both buttons."
                value={rec.keep ? "keep" : "copy"}
                options={[{ value: "keep", label: "Save + Copy" }, { value: "copy", label: "Copy only" }]}
                onChange={(v) => updateRec({ keep: v === "keep" })}
              />
            </section>

            <p className="note">
              The recording bar has a pointer / highlight switch. With highlight picked, every drag over the recorded
              area draws a box that shows in the video for about a second; pick the pointer to click the app underneath
              again. The bin button pauses the recording and asks before throwing it away. Pressing Esc twice quickly throws
              it away at once, without asking.
              <br />
              Saved videos go to the <b>Videos</b> folder inside your save folder (see Home). Copy only is instant and
              leaves no file behind. Windows' Win+V history lists only text and images, so a copied video never shows there, but it still pastes.
            </p>
          </>
        )}

        {page === "shortcuts" && (
          <>
            <h1 className="page-title">Shortcuts</h1>
            <p className="page-sub">
              The key you hold while dragging decides the mark. Without a key, the tool picked in the toolbar is used
              (rectangle at first). Experimental shortcuts work after you switch the feature on (Home, Experimental).
            </p>
            <section className="card keys">
              {[
                [["Drag"], "Rectangle (or the tool picked in the toolbar)"],
                [["Shift", "Drag"], "Arrow"],
                [["Ctrl", "Drag"], "Ellipse"],
                [["Alt", "Drag"], "Freehand pen"],
                [["Ctrl", "Shift", "Drag"], "Magnifier lens (glass, 2x by default)"],
                [["Wheel"], "Over a lens: zoom 1.5x to 8x (or + / - for the latest lens)"],
                [["Drag"], "Started on a lens: move that lens"],
                [["Click"], "Pin (2 or more marks get numbers 1, 2, 3 …)"],
                [["Double-click"], "Select the whole monitor under the pointer"],
                [["C"], "Experimental: green Correct label (press again to remove it)"],
                [["W"], "Experimental: red Wrong label (C and W swap it)"],
                [["I"], "Experimental: image name label, Image A, B, C and so on"],
                [["Drag"], "Experimental: started on a label, moves it inside the region"],
                [["Double-click"], "Experimental: on a label, edit its text (Enter keeps it, Esc cancels the edit)"],
                [["Space", "Drag"], "Move the region and its marks"],
                [["Right-click"], "Undo the last mark or label (or Ctrl+Z)"],
                [["Right double-click"], "Outside the region: bring back the last region"],
                [["Enter"], "Copy to clipboard"],
                [["Ctrl", "S"], "Save as PNG"],
                [["R"], "Record the region as a video"],
                [["Esc"], "Close"],
                [["Esc", "Esc"], "While recording: press twice quickly to throw it away (nothing saved or copied)"],
              ].map(([ks, what], i) => (
                <div className="krow" key={i}>
                  <span className="kcol">{(ks as string[]).map((k, j) => <Key key={j} k={k} />)}</span>
                  <span className="kdesc">{what as string}</span>
                </div>
              ))}
            </section>
          </>
        )}
      </main>
    </div>
  );
}
