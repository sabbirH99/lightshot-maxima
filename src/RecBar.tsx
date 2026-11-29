import { useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { icons } from "./icons";
import { nextPaint, sleep } from "./ui";

type Audio = { sys: boolean; mic: boolean; sys_failed: boolean; mic_failed: boolean };

type Thumb = { t_ms: number; w: number; h: number };
type RecInfo = {
  path: string;
  duration_ms: number;
  fps: number;
  w: number;
  h: number;
  clip: "strip" | "mp4";
  size_kb: number;
  shrunk: boolean;
  keep: boolean;
  warning: string | null;
  thumbs: Thumb[];
};

const MAX_SECONDS = 120; // safety stop
const MAX_FRAMES = 16; // frames in the strip
const COLS = 4;

const fmt = (ms: number) => {
  const s = Math.floor(ms / 1000);
  return `${String(Math.floor(s / 60)).padStart(2, "0")}:${String(s % 60).padStart(2, "0")}`;
};

/** One PNG: evenly spaced frames in a grid, each labelled with its time. Readable by AI chats. */
async function buildStrip(info: RecInfo): Promise<HTMLCanvasElement | null> {
  if (!info.thumbs.length) return null;
  const last = info.thumbs[info.thumbs.length - 1].t_ms;
  const total = Math.max(last, info.duration_ms);
  const n = Math.min(MAX_FRAMES, Math.max(4, Math.round(total / 500)));
  const picks: { idx: number; t: number }[] = [];
  for (let i = 0; i < n; i++) {
    const t = n === 1 ? 0 : (total * i) / (n - 1);
    // latest sampled frame at or before time t (screens only deliver frames when pixels change)
    let idx = 0;
    info.thumbs.forEach((th, k) => {
      if (th.t_ms <= t + 1) idx = k;
    });
    picks.push({ idx, t });
  }
  const tw = info.thumbs[0].w;
  const th = info.thumbs[0].h;
  const label = 22;
  const pad = 8;
  const head = 30;
  const cols = Math.min(COLS, picks.length);
  const rows = Math.ceil(picks.length / cols);
  const W = cols * (tw + pad) + pad;
  const H = head + rows * (th + label + pad) + pad;
  const cv = document.createElement("canvas");
  cv.width = W;
  cv.height = H;
  const ctx = cv.getContext("2d")!;
  ctx.fillStyle = "#111";
  ctx.fillRect(0, 0, W, H);
  ctx.fillStyle = "#fff";
  ctx.font = "600 14px system-ui, sans-serif";
  ctx.textBaseline = "middle";
  ctx.fillText(
    `Screen recording · ${(info.duration_ms / 1000).toFixed(1)}s · ${info.w}×${info.h} · ${picks.length} frames`,
    pad,
    head / 2
  );

  const tmp = document.createElement("canvas");
  for (let i = 0; i < picks.length; i++) {
    const { idx, t } = picks[i];
    const th0 = info.thumbs[idx];
    const buf = await invoke<ArrayBuffer>("get_thumb", { index: idx });
    tmp.width = th0.w;
    tmp.height = th0.h;
    tmp.getContext("2d")!.putImageData(new ImageData(new Uint8ClampedArray(buf), th0.w, th0.h), 0, 0);
    const x = pad + (i % cols) * (tw + pad);
    const y = head + Math.floor(i / cols) * (th + label + pad);
    ctx.drawImage(tmp, x, y);
    ctx.fillStyle = "#ff3b30";
    ctx.fillText(`${(t / 1000).toFixed(1)}s`, x + 2, y + th + label / 2 + 1);
  }
  return cv;
}

export default function RecBar() {
  const [elapsed, setElapsed] = useState(0);
  const [phase, setPhase] = useState<"idle" | "starting" | "recording" | "saving" | "done" | "error">("idle");
  const [shown, setShown] = useState(false); // eased in
  const [asking, setAsking] = useState(false); // "Discard recording?" is open: the recording is paused
  const [msg, setMsg] = useState("");
  const [audio, setAudio] = useState<Audio>({ sys: true, mic: false, sys_failed: false, mic_failed: false });
  const [highlight, setHighlight] = useState(false); // on: drags over the region draw boxes into the video
  const busy = useRef(false);
  const session = useRef(0); // a new recording can start while the last one's message is still up
  // recorded time = now - t0 - finished pauses - the current one
  const clock = useRef({ t0: 0, pausedTotal: 0, pausedAt: null as number | null });

  const recorded = () => {
    const c = clock.current;
    const now = performance.now();
    return c.t0 ? now - c.t0 - c.pausedTotal - (c.pausedAt === null ? 0 : now - c.pausedAt) : 0;
  };

  /** Pause or resume the recording; paused time is not part of the video or the timer. */
  const setPaused = async (on: boolean) => {
    const c = clock.current;
    if (on === (c.pausedAt !== null)) return;
    if (on) c.pausedAt = performance.now();
    else {
      c.pausedTotal += performance.now() - c.pausedAt!;
      c.pausedAt = null;
    }
    setElapsed(recorded());
    await invoke("set_recording_paused", { paused: on });
  };

  const readAudio = () => void invoke<Audio>("get_rec_audio").then(setAudio);

  const toggleAudio = (source: "sys" | "mic") => {
    const on = !audio[source];
    setAudio((a) => ({ ...a, [source]: on, [`${source}_failed`]: false }));
    void invoke("set_rec_audio", { source, on });
  };

  const pickHighlight = (on: boolean) => void invoke<boolean>("set_highlight", { on }).then(setHighlight);

  /** Fades the bar out, then closes the helper windows (unless a new recording has taken them). */
  const leave = async (id: number) => {
    if (id !== session.current) return;
    setShown(false);
    await sleep(180);
    if (id !== session.current) return;
    await invoke("finish_recording");
    setPhase("idle");
    busy.current = false;
  };

  const fail = async (id: number, what: string, e: unknown) => {
    void invoke("log_line", { msg: `${what} failed: ${String(e)}` });
    if (id !== session.current) return;
    setMsg(`Failed: ${String(e)}`);
    setPhase("error");
    setShown(true);
    await sleep(8000); // stay long enough to read
  };

  // keep: true = "Save + Copy", false = "Copy only" (instant, nothing kept), undefined = Settings default
  const stop = async (keep?: boolean) => {
    if (busy.current) return;
    busy.current = true;
    const id = session.current;
    const show = (text: string) => id === session.current && setMsg(text);
    setAsking(false);
    setHighlight(false);
    setPhase("saving");
    let saved = false; // something was written to the save folder: announce it
    try {
      const info = await invoke<RecInfo>("stop_recording", { keep });
      saved = info.keep;
      // the frame strip is only built when the clipboard is set to the strip image
      const strip = info.clip === "strip" ? await buildStrip(info) : null;
      const mb = (info.size_kb / 1024).toFixed(1);
      // "save + copy" keeps the MP4 (and the strip PNG); "copy only" leaves no files behind
      if (strip && info.keep) {
        const blob: Blob | null = await new Promise((res) => strip.toBlob(res, "image/png"));
        if (blob) {
          // the video is safe already: a strip that cannot be saved must not stop the copy
          await invoke("save_strip", new Uint8Array(await blob.arrayBuffer())).catch(
            (e) => void invoke("log_line", { msg: `frame strip not saved: ${String(e)}` })
          );
        }
      }
      if (info.clip === "mp4" || !strip) {
        await invoke("copy_file", { path: info.path });
        show(info.keep ? `Video copied · saved (${mb} MB)` : `Video copied (${mb} MB, not kept)`);
      } else {
        const d = strip.getContext("2d")!.getImageData(0, 0, strip.width, strip.height);
        await invoke("copy_image", new Uint8Array(d.data.buffer), {
          headers: { width: String(strip.width), height: String(strip.height) },
        });
        if (!info.keep) await invoke("discard_recording", { path: info.path });
        show(info.keep ? `Strip copied · MP4 saved (${mb} MB)` : "Strip copied (nothing saved)");
      }
      void invoke("log_line", { msg: `clipboard ok: clip=${info.clip} keep=${info.keep} size=${mb}MB` });
      if (id === session.current) setPhase("done");
      if (saved) void invoke("show_saved_toast");
      saved = false;
      await sleep(1400);
    } catch (e) {
      if (saved) void invoke("show_saved_toast"); // the file is there even if copying failed
      await fail(id, "stop/copy", e);
    }
    await leave(id);
  };

  /** The bin: pause, and ask in the bar before anything is thrown away. */
  const askDiscard = () => {
    if (busy.current) return;
    if (highlight) pickHighlight(false); // the screen behaves normally while the question is open
    setHighlight(false);
    setAsking(true);
    void setPaused(true).catch((e) => void invoke("log_line", { msg: `pause failed: ${String(e)}` }));
  };

  const resume = () => {
    setAsking(false);
    void setPaused(false).catch((e) => void invoke("log_line", { msg: `resume failed: ${String(e)}` }));
  };

  // throws the recording away: nothing saved or copied, the clipboard is left alone
  const discard = async () => {
    if (busy.current) return;
    busy.current = true;
    const id = session.current;
    setAsking(false);
    setPhase("saving");
    setMsg("Discarding…");
    setShown(false);
    try {
      await invoke("cancel_recording");
    } catch (e) {
      await fail(id, "discard", e);
    }
    await leave(id);
  };

  // the listeners below are set up once: they reach the current functions through this
  const stopRef = useRef(stop);
  stopRef.current = stop;
  const discardRef = useRef(discard);
  discardRef.current = discard;

  useEffect(() => {
    const reset = () => {
      setElapsed(0);
      setAsking(false);
      setHighlight(false);
      setMsg("");
      clock.current = { t0: 0, pausedTotal: 0, pausedAt: null };
    };
    const subs = [
      // the window has just appeared; the capture is being set up
      listen("rec-show", () => {
        session.current += 1;
        busy.current = false;
        reset();
        setPhase("starting");
        readAudio();
        // paint the invisible resting state once, then ease in
        void nextPaint().then(() => setShown(true));
      }),
      listen("rec-started", () => {
        if (busy.current) return; // already being cancelled
        clock.current = { t0: performance.now(), pausedTotal: 0, pausedAt: null };
        setPhase("recording");
      }),
      listen("rec-reset", () => {
        session.current += 1;
        reset();
        setShown(false);
        setPhase("idle");
      }),
      listen<boolean>("rec-highlight", (e) => setHighlight(e.payload)), // switched off by the app
      // Esc pressed twice: throws the recording away at once, also while paused or while asking
      listen("rec-cancel", () => void discardRef.current()),
      // hotkey: stops at once with the Settings default, also while the question is open
      listen("rec-stop", () => void stopRef.current(undefined)),
    ];
    return () => subs.forEach((u) => void u.then((f) => f()));
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  useEffect(() => {
    if (phase !== "recording") return;
    const id = setInterval(() => {
      const ms = recorded(); // pauses excluded, for the safety stop too
      setElapsed(ms);
      readAudio(); // picks up a device that failed or came back
      if (ms >= MAX_SECONDS * 1000) void stopRef.current(undefined);
    }, 250);
    return () => clearInterval(id);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [phase]);

  const audioButton = (source: "sys" | "mic", name: string) => {
    const on = audio[source];
    const failed = on && audio[`${source}_failed`];
    const title = failed
      ? `${name}: no device available`
      : on
        ? `${name} is recorded (click to mute)`
        : `${name} is muted (click to unmute)`;
    const icon = source === "sys" ? (on ? icons.sound : icons.soundOff) : on ? icons.mic : icons.micOff;
    return (
      <button
        className={`tgl${on ? "" : " muted"}${failed ? " failed" : ""}`}
        onClick={() => toggleAudio(source)}
        title={title}
        aria-label={title}
        aria-pressed={on}
      >
        {icon}
      </button>
    );
  };

  const live = phase === "recording";
  const pickButton = (on: boolean, name: string, title: string) => (
    <button
      className={highlight === on ? (on ? "on marker" : "on") : ""}
      onClick={() => pickHighlight(on)}
      disabled={!live}
      title={title}
      aria-label={name}
      aria-pressed={highlight === on}
    >
      {on ? icons.highlight : icons.pointer}
    </button>
  );

  return (
    <div className={shown ? "recbar in" : "recbar"}>
      {(phase === "starting" || live) && (
        <>
          <span className="clock">
            <span className={asking || !live ? "dot still" : "dot"} />
            <span className="time">{fmt(elapsed)}</span>
          </span>
          {asking ? (
            <>
              <button className="danger" onClick={() => void discard()}>Discard</button>
              <span className="ask">Discard recording?</span>
              <button className="ghost resume" onClick={resume}>Resume recording</button>
            </>
          ) : (
            <>
              <button disabled={!live} onClick={() => void stop(true)} title="Stop, save the video in your Videos folder and copy it">
                {icons.stop}Save + Copy
              </button>
              <button className="ghost" disabled={!live} onClick={() => void stop(false)} title="Stop and copy only: instant, nothing is saved">
                Copy only
              </button>
              <span className="sep" />
              {audioButton("sys", "System sound")}
              {audioButton("mic", "Microphone")}
              <span className="sep" />
              <span className="pick" role="group" aria-label="Mouse">
                {pickButton(false, "Pointer", "Pointer: clicks go to the app underneath")}
                {pickButton(true, "Highlight", "Highlight: every drag draws a box into the video (pick the pointer to stop)")}
              </span>
              <button
                className="discard"
                disabled={!live}
                onClick={askDiscard}
                title="Cancel recording (asks first). Esc Esc cancels at once, without asking"
                aria-label="Cancel recording"
              >
                {icons.trash}
              </button>
            </>
          )}
        </>
      )}
      {phase === "saving" && <span className="status">{msg || "Saving…"}</span>}
      {(phase === "done" || phase === "error") && <span className="status">{msg}</span>}
    </div>
  );
}
