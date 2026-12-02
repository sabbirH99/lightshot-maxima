import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { save } from "@tauri-apps/plugin-dialog";
import { Ann, Kind, Pt, Rect, ZMAX, ZMIN, drawAnnotations, kindFromMods, lensGeom, normRect } from "./annotate";
import { Label, LabelType, Verdict, drawLabel, labelOffsets, measureLabel, toggleLabel, undoTarget, unit } from "./annotate";
import { afterExport, loadNameState, offerNow, saveNameState } from "./imageName";
import { EXPERIMENTAL_OFF, Experimental, loadExperimental } from "./experimental";
import LabelEdit from "./LabelEdit";
import { icons } from "./icons";
import Help from "./Help";
import { nextPaint } from "./ui";

type Handle = "n" | "s" | "e" | "w" | "ne" | "nw" | "se" | "sw";
type Mode = "idle" | "selecting" | "drawing" | "resizing" | "moving" | "lensmove" | "labelmove";

const CURSORS: Record<Handle, string> = {
  n: "ns-resize",
  s: "ns-resize",
  e: "ew-resize",
  w: "ew-resize",
  ne: "nesw-resize",
  sw: "nesw-resize",
  nw: "nwse-resize",
  se: "nwse-resize",
};

function handlePoints(r: Rect): [Handle, Pt][] {
  const { x, y, w, h } = r;
  return [
    ["nw", { x, y }],
    ["n", { x: x + w / 2, y }],
    ["ne", { x: x + w, y }],
    ["e", { x: x + w, y: y + h / 2 }],
    ["se", { x: x + w, y: y + h }],
    ["s", { x: x + w / 2, y: y + h }],
    ["sw", { x, y: y + h }],
    ["w", { x, y: y + h / 2 }],
  ];
}

// toolbar tools: what a plain drag inside the region draws (held modifier keys still override)
const TOOLS: [Kind, string][] = [
  ["rect", "Rectangle (Drag)"],
  ["arrow", "Arrow (Shift+drag)"],
  ["ellipse", "Ellipse (Ctrl+drag)"],
  ["pen", "Pen (Alt+drag)"],
  ["lens", "Magnifier lens (Ctrl+Shift+drag)"],
  ["pin", "Number pin (Click)"],
];

const VERDICT_BUTTONS: [Verdict, string, JSX.Element][] = [
  ["correct", "Correct label (C)", icons.check],
  ["wrong", "Wrong label (W)", icons.cross],
];
// experimental label keys
const LABEL_KEYS: Record<string, LabelType> = { c: "correct", w: "wrong", i: "name" };

/** One screenshot per monitor; wr/wb = right/bottom edge of the area above the taskbar. */
type MonitorShot = Rect & { active: boolean; wr: number; wb: number };

// the region of the last session, restored with a right double-click outside the current one
const LAST_SEL = "lsm.lastSel";

function rememberSel(r: Rect) {
  try {
    localStorage.setItem(LAST_SEL, JSON.stringify(r));
  } catch {
    /* storage unavailable: nothing to restore next time */
  }
}

/** The remembered region, fitted into a screenshot of W x H (monitors may have changed). */
function lastSel(W: number, H: number): Rect | null {
  try {
    const r = JSON.parse(localStorage.getItem(LAST_SEL) ?? "null") as Rect | null;
    if (!r || ![r.x, r.y, r.w, r.h].every(Number.isFinite) || r.w < 1 || r.h < 1) return null;
    const w = Math.min(r.w, W);
    const h = Math.min(r.h, H);
    return { x: Math.min(Math.max(r.x, 0), W - w), y: Math.min(Math.max(r.y, 0), H - h), w, h };
  } catch {
    return null;
  }
}

type Mods = { shiftKey: boolean; ctrlKey: boolean; altKey: boolean; metaKey: boolean };

/** The tool the held modifier keys stand for, or null when none is held. They override the picked tool,
 * both for what a drag draws and for what the toolbar highlights. */
const heldKind = (e: Mods): Kind | null =>
  e.shiftKey || e.ctrlKey || e.altKey || e.metaKey ? kindFromMods(e) : null;

export default function Overlay() {
  // three stacked layers: bg = untouched screenshot (drawn once), dim = CSS veil, fg = bright region + marks
  const bgRef = useRef<HTMLCanvasElement>(null);
  const dimRef = useRef<HTMLDivElement>(null);
  const canvasRef = useRef<HTMLCanvasElement>(null);
  const pending = useRef(false);
  const [err, setErr] = useState("");
  const [box, setBox] = useState<Rect | null>(null); // selection in CSS px (toolbar placement)
  const [ready, setReady] = useState(false);
  const [hudMon, setHudMon] = useState<MonitorShot | null>(null); // monitor the lone help button sits on
  const [tool, setTool] = useState<Kind>("rect");
  const [held, setHeld] = useState<Kind | null>(null); // from the modifier keys down right now
  const [drawing, setDrawing] = useState<Kind | null>(null); // the mark being dragged
  const lit = drawing ?? held ?? tool; // toolbar highlight = what a drag draws (or is drawing)
  const syncMods = (e: Mods) => setHeld(heldKind(e));
  const [exp, setExp] = useState<Experimental>(EXPERIMENTAL_OFF); // read again at every capture
  const [onLabels, setOnLabels] = useState<LabelType[]>([]); // lights the label buttons
  const [typed, setTyped] = useState<string | null>(null); // a label's words while they are being typed
  const [dragging, setDragging] = useState(false); // the help button must not catch a drag passing over it
  const tbRef = useRef<HTMLDivElement>(null);
  const [tbPos, setTbPos] = useState<{ left: number; top: number } | null>(null);
  const rightClick = useRef<{ t: number; x: number; y: number } | null>(null);
  const rootRef = useRef<HTMLDivElement>(null);
  const startingRec = useRef(false);

  // Invisible = the window shows the live screen. Done before it is hidden, so that the picture the
  // window keeps (and may flash when shown again) is empty, never an old screenshot.
  const blank = (on: boolean) => {
    if (rootRef.current) rootRef.current.style.opacity = on ? "0" : "";
  };

  const st = useRef({
    img: null as HTMLCanvasElement | null,
    animating: false,
    sel: null as Rect | null,
    anns: [] as Ann[],
    tool: "rect" as Kind,
    cur: null as Ann | null,
    exp: EXPERIMENTAL_OFF as Experimental,
    labels: [] as Label[], // in the order they were added, the last one on top
    editing: null as { label: Label; orig: string } | null, // its words are being typed
    moved: null as Label | null, // the label being dragged
    grab: { x: 0, y: 0 } as Pt, // where it was when the drag started
    grabbed: false, // that drag has left the click tolerance
    commitClick: false, // the current (multi) click began by ending an edit
    endKey: "", // the Enter / Esc that ended an edit, while it is still held down
    mode: "idle" as Mode,
    start: { x: 0, y: 0 } as Pt,
    orig: null as Rect | null,
    handle: null as Handle | null,
    origAnns: [] as Ann[],
    lens: null as Ann | null,
    lensOrig: null as { a: Pt; b: Pt } | null,
    mons: [] as MonitorShot[],
    space: false,
    kx: 1,
    ky: 1,
    S: 1,
  });

  const syncBox = () => {
    const s = st.current;
    setBox(
      s.sel && s.sel.w > 0 && s.sel.h > 0
        ? { x: s.sel.x / s.kx, y: s.sel.y / s.ky, w: s.sel.w / s.kx, h: s.sel.h / s.ky }
        : null
    );
  };

  // mouse moves fire far faster than the screen refreshes: paint at most once per frame
  const redraw = () => {
    if (pending.current) return;
    pending.current = true;
    requestAnimationFrame(() => {
      pending.current = false;
      paint();
    });
  };

  const paint = () => {
    const c = canvasRef.current;
    const s = st.current;
    if (!c || !s.img || s.animating) return;
    const ctx = c.getContext("2d")!;
    const { img, sel, S } = s;
    ctx.clearRect(0, 0, c.width, c.height);
    if (!sel || sel.w <= 0 || sel.h <= 0) return;

    ctx.drawImage(img, sel.x, sel.y, sel.w, sel.h, sel.x, sel.y, sel.w, sel.h);
    ctx.save();
    ctx.beginPath();
    ctx.rect(sel.x, sel.y, sel.w, sel.h);
    ctx.clip();
    drawAnnotations(ctx, s.cur ? [...s.anns, s.cur] : s.anns, S, sel, img);
    // while one is typed, the text box stands in for it
    for (const l of s.labels) if (l !== s.editing?.label) drawLabel(ctx, l, sel, S);
    ctx.restore();

    // keep border, handles and label inside the monitor holding the region (no bleed onto a neighbour)
    const cxm = sel.x + sel.w / 2;
    const cym = sel.y + sel.h / 2;
    const mon = s.mons.find((m) => cxm >= m.x && cxm < m.x + m.w && cym >= m.y && cym < m.y + m.h);
    ctx.save();
    if (mon) {
      ctx.beginPath();
      ctx.rect(mon.x, mon.y, mon.w, mon.h);
      ctx.clip();
    }
    ctx.strokeStyle = "#4da3ff";
    ctx.lineWidth = 1.5 * S;
    ctx.strokeRect(sel.x, sel.y, sel.w, sel.h);
    for (const [, p] of handlePoints(sel)) {
      const hs = 7 * S;
      ctx.fillStyle = "#fff";
      ctx.fillRect(p.x - hs / 2, p.y - hs / 2, hs, hs);
      ctx.strokeRect(p.x - hs / 2, p.y - hs / 2, hs, hs);
    }
    // size label
    const label = `${Math.round(sel.w)} × ${Math.round(sel.h)}`;
    ctx.font = `600 ${12 * S}px system-ui, sans-serif`;
    const tw = ctx.measureText(label).width + 10 * S;
    let ly = sel.y > 24 * S ? sel.y - 22 * S : sel.y + 4 * S;
    if (ly > sel.y) {
      // inside the region it must not cover a label: step below any label it would sit on
      for (const l of s.labels) {
        const b = measureLabel(ctx, l, sel, S);
        if (b.x < sel.x + tw && b.y < ly + 18 * S && b.y + b.h > ly) ly = b.y + b.h + 4 * S;
      }
      ctx.font = `600 ${12 * S}px system-ui, sans-serif`;
    }
    ctx.fillStyle = "rgba(20,20,20,0.85)";
    ctx.fillRect(sel.x, ly, tw, 18 * S);
    ctx.fillStyle = "#fff";
    ctx.textAlign = "left";
    ctx.textBaseline = "middle";
    ctx.fillText(label, sel.x + 5 * S, ly + 9.5 * S);
    ctx.restore();
  };

  const toImg = (e: { clientX: number; clientY: number }): Pt => ({
    x: e.clientX * st.current.kx,
    y: e.clientY * st.current.ky,
  });

  const hit = (p: Pt): Handle | null => {
    const s = st.current;
    if (!s.sel) return null;
    const r = 9 * s.S;
    for (const [h, hp] of handlePoints(s.sel)) {
      if (Math.abs(p.x - hp.x) <= r && Math.abs(p.y - hp.y) <= r) return h;
    }
    return null;
  };

  const inside = (p: Pt) => {
    const sel = st.current.sel;
    return !!sel && p.x >= sel.x && p.x <= sel.x + sel.w && p.y >= sel.y && p.y <= sel.y + sel.h;
  };

  /** Where a label is right now (image px). */
  const labelRect = (l: Label) => {
    const s = st.current;
    const c = canvasRef.current;
    return c && s.sel ? measureLabel(c.getContext("2d")!, l, s.sel, s.S) : null;
  };

  /** The topmost label under a point. */
  const labelAt = (p: Pt) =>
    [...st.current.labels].reverse().find((l) => {
      const b = labelRect(l);
      return !!b && p.x >= b.x && p.x <= b.x + b.w && p.y >= b.y && p.y <= b.y + b.h;
    }) ?? null;

  const setLabels = (list: Label[]) => {
    st.current.labels = list;
    setOnLabels(list.map((l) => l.type));
  };

  const clearLabels = () => {
    st.current.editing = null;
    st.current.moved = null;
    setTyped(null);
    setLabels([]);
  };

  /** Ends typing, if a label is being typed: keeps the words, or puts the earlier ones back. */
  const endEdit = (keep: boolean, key = "") => {
    const s = st.current;
    if (!s.editing) return;
    const { label, orig } = s.editing;
    label.text = keep ? label.text.trim() || label.word : orig;
    s.editing = null;
    s.endKey = key;
    setTyped(null);
    redraw();
  };

  const startEdit = (label: Label) => {
    const s = st.current;
    s.editing = { label, orig: label.text };
    s.space = false;
    setTyped(label.text);
    redraw();
  };

  // the typed words go straight into the label, so Copy and Save always include them
  const typeText = (text: string) => {
    const s = st.current;
    if (!s.editing) return;
    s.editing.label.text = text;
    setTyped(text);
  };

  const toggle = (type: LabelType) => {
    const s = st.current;
    endEdit(true);
    if (!(type === "name" ? s.exp.names : s.exp.verdict)) return;
    if (!s.img || !s.sel || s.sel.w <= 0 || s.sel.h <= 0 || s.mode === "selecting") return;
    const offer =
      type === "name" ? offerNow(loadNameState(), Date.now(), s.exp.resetSecs * 1000) : undefined;
    setLabels(toggleLabel(s.labels, type, s.anns.length, s.S, offer));
    redraw();
  };

  /** To be called once the screenshot has really been exported: only then is its image name used up.
   * Takes the name now, because the overlay may be cleared before the export finishes. */
  const nameUse = () => {
    const name = st.current.labels.find((l) => l.type === "name");
    if (!name?.offer) return () => {};
    const { offer, text } = name;
    return () => saveNameState(afterExport(offer, text, Date.now()));
  };

  const pickTool = (k: Kind) => {
    st.current.tool = k;
    setTool(k);
  };

  const closeOverlay = async () => {
    const s = st.current;
    if (s.img && s.sel && s.sel.w > 0 && s.sel.h > 0) rememberSel(s.sel);
    rightClick.current = null;
    setDragging(false);
    setHeld(null);
    setDrawing(null);
    s.img = null;
    s.animating = false;
    s.sel = null;
    s.anns = [];
    s.cur = null;
    clearLabels();
    s.mode = "idle";
    blank(true);
    setBox(null);
    setReady(false);
    await nextPaint();
    await invoke("hide_overlay");
  };

  const exportCanvas = (): HTMLCanvasElement | null => {
    const s = st.current;
    if (!s.img || !s.sel) return null;
    const r = s.sel;
    const c = document.createElement("canvas");
    c.width = Math.max(1, Math.round(r.w));
    c.height = Math.max(1, Math.round(r.h));
    const ctx = c.getContext("2d")!;
    ctx.translate(-r.x, -r.y);
    ctx.drawImage(s.img, 0, 0);
    ctx.beginPath();
    ctx.rect(r.x, r.y, r.w, r.h);
    ctx.clip();
    drawAnnotations(ctx, s.anns, s.S, r, s.img);
    for (const l of s.labels) drawLabel(ctx, l, r, s.S);
    return c;
  };

  // Genie effect: the copied region is sliced into rows that squeeze and stretch into the tray icon.
  const playGenie = async (src: HTMLCanvasElement, at: Pt) => {
    const cv = canvasRef.current;
    const s = st.current;
    if (!cv || !s.img) return;
    const [tx, ty] = await invoke<[number, number]>("get_tray_target");
    s.animating = true; // stop normal painting; the genie owns the fg layer
    const dim = dimRef.current;
    if (dim) {
      // the veil fades out over the whole animation, so the last frame equals the live screen
      dim.style.transition = "opacity 520ms ease-in-out";
      dim.style.opacity = "0";
    }
    // the frozen screenshot itself also cross-fades into the real screen near the end, so even
    // tiny differences between the snapshot and the live screen can never "flick" at hide time
    const bg = bgRef.current;
    if (bg) {
      bg.style.transition = "opacity 180ms linear 320ms";
      bg.style.opacity = "0";
    }
    const ctx = cv.getContext("2d")!;
    const w = src.width;
    const h = src.height;
    const strip = 2;
    const n = Math.ceil(h / strip);
    const down = ty >= at.y + h / 2; // tray below region: bottom rows leave first
    const dur = 520;
    const lerp = (a: number, b: number, t: number) => a + (b - a) * t;
    const eIn = (t: number) => t * t;
    const eIO = (t: number) => (t < 0.5 ? 2 * t * t : 1 - Math.pow(-2 * t + 2, 2) / 2);
    const cx0 = at.x + w / 2;
    const ys = new Float32Array(n + 1);
    const cxs = new Float32Array(n);
    const ws = new Float32Array(n);

    await new Promise<void>((resolve) => {
      const t0 = performance.now();
      const frame = (now: number) => {
        const p = Math.min(1, (now - t0) / dur);
        ctx.globalAlpha = 1;
        ctx.clearRect(0, 0, cv.width, cv.height);
        for (let i = 0; i < n; i++) {
          const v0 = (i + 0.5) / n;
          const v = down ? v0 : 1 - v0;
          const q = Math.min(1, Math.max(0, p * 1.7 - (1 - v) * 0.7));
          ys[i] = lerp(at.y + i * strip, ty, eIn(q));
          cxs[i] = lerp(cx0, tx, eIO(q));
          ws[i] = lerp(w, 6, eIO(q));
        }
        ys[n] = ys[n - 1] + strip;
        ctx.globalAlpha = 1 - Math.max(0, (p - 0.8) / 0.2);
        for (let i = 0; i < n; i++) {
          const sh = Math.min(strip, h - i * strip);
          const dh = Math.max(strip + 1, Math.abs(ys[i + 1] - ys[i]) + 1);
          const dy = ys[i + 1] >= ys[i] ? ys[i] : ys[i + 1];
          ctx.drawImage(src, 0, i * strip, w, sh, cxs[i] - ws[i] / 2, dy, ws[i], dh);
        }
        ctx.globalAlpha = 1;
        if (p < 1) requestAnimationFrame(frame);
        else resolve();
      };
      requestAnimationFrame(frame);
    });
    // let the CSS fades finish, then clear the last strip pixels: the window is fully see-through
    await new Promise((r) => setTimeout(r, 60));
    ctx.clearRect(0, 0, cv.width, cv.height);
  };

  const copy = async () => {
    endEdit(true);
    const c = exportCanvas();
    if (!c) return;
    const useName = nameUse();
    const s = st.current;
    const at = { x: s.sel!.x, y: s.sel!.y };
    const d = c.getContext("2d")!.getImageData(0, 0, c.width, c.height);
    // clipboard write starts right away and keeps running during the animation
    const done = invoke("copy_image", new Uint8Array(d.data.buffer), {
      headers: { width: String(c.width), height: String(c.height) },
    });
    void done.then(useName, () => {}); // a failed copy uses no name (the error still surfaces below)
    if (await invoke<boolean>("get_genie")) {
      setBox(null);
      setReady(false);
      s.mode = "idle";
      await playGenie(c, at);
    }
    await closeOverlay();
    await done;
  };

  const saveFile = async () => {
    endEdit(true);
    const c = exportCanvas();
    if (!c) return;
    const useName = nameUse();
    const blob: Blob | null = await new Promise((res) => c.toBlob(res, "image/png"));
    if (!blob) return;
    const win = getCurrentWindow();
    await win.setAlwaysOnTop(false);
    const stamp = new Date().toISOString().replace(/[:.]/g, "-").slice(0, 19);
    // the dialog opens in the Images folder of the save folder
    const name = `screenshot-${stamp}.png`;
    const suggested = await invoke<string>("screenshot_path", { name }).catch(() => null);
    const path = await save({
      defaultPath: suggested ?? name,
      filters: [{ name: "PNG", extensions: ["png"] }],
    });
    if (!path) {
      await win.setAlwaysOnTop(true);
      return;
    }
    try {
      await invoke("save_image", new Uint8Array(await blob.arrayBuffer()), {
        headers: { path: encodeURIComponent(path) },
      });
    } catch (e) {
      // the screenshot stays open, so another place can be picked
      await win.setAlwaysOnTop(true);
      setErr(`Could not save: ${String(e)}`);
      setTimeout(() => setErr(""), 8000);
      return;
    }
    useName();
    await win.setAlwaysOnTop(true);
    await closeOverlay();
  };

  // Record the selected region as MP4 (the overlay closes; a floating bar controls the recording)
  const record = async () => {
    const s = st.current;
    if (!s.img || !s.sel || startingRec.current) return;
    startingRec.current = true;
    const stamp = new Date().toISOString().replace(/[:.]/g, "-").slice(0, 19);
    try {
      blank(true); // the screen is live again at once; the recording is set up behind it
      await nextPaint();
      await invoke("start_recording", {
        x: s.sel.x,
        y: s.sel.y,
        w: s.sel.w,
        h: s.sel.h,
        stamp,
      });
      await closeOverlay();
    } catch (e) {
      void invoke("log_line", { msg: `start_recording failed: ${String(e)}` });
      blank(false);
      await invoke("show_overlay", { fresh: false }); // bring the selection back, with the reason
      setErr(String(e));
      setTimeout(() => setErr(""), 6000);
    } finally {
      startingRec.current = false;
    }
  };

  const undo = () => {
    const s = st.current;
    const target = undoTarget(s.labels, s.anns.length);
    if (!target) return;
    if (target === "mark") s.anns.pop();
    else {
      endEdit(true);
      setLabels(s.labels.filter((l) => l !== target));
    }
    redraw();
  };

  // ---- capture load ----
  useEffect(() => {
    const load = async () => {
      // one raw screenshot per monitor (no PNG encode/decode), painted straight onto the bg layer
      const [infos, experimental] = await Promise.all([
        invoke<MonitorShot[]>("get_capture_info"),
        loadExperimental(),
      ]);
      const bufs = await Promise.all(
        infos.map((_, i) => invoke<ArrayBuffer>("get_capture", { index: i }))
      );
      const W = Math.max(...infos.map((m) => m.x + m.w));
      const H = Math.max(...infos.map((m) => m.y + m.h));
      const bg = bgRef.current!;
      const c = canvasRef.current!;
      bg.width = W;
      bg.height = H;
      c.width = W;
      c.height = H;
      const bctx = bg.getContext("2d")!;
      bctx.clearRect(0, 0, W, H);
      bufs.forEach((b, i) => {
        const m = infos[i];
        bctx.putImageData(new ImageData(new Uint8ClampedArray(b), m.w, m.h), m.x, m.y);
      });
      c.getContext("2d")!.clearRect(0, 0, W, H);

      const s = st.current;
      s.mons = infos;
      // help bar stays fixed on the monitor where the hotkey was pressed
      setHudMon(infos.find((m) => m.active) ?? infos[0] ?? null);
      s.img = bg;
      s.animating = false;
      s.kx = W / window.innerWidth;
      s.ky = H / window.innerHeight;
      s.S = Math.max(1, s.kx);
      s.sel = null;
      s.anns = [];
      s.cur = null;
      clearLabels();
      s.commitClick = false;
      s.endKey = "";
      s.exp = experimental;
      setExp(experimental);
      s.mode = "idle";
      pickTool("rect");
      setHeld(null); // keys still down show up again with their next repeat or mouse move
      setDrawing(null);
      rightClick.current = null;
      setDragging(false);
      // the veil starts clear (the first frame then equals the live screen) and eases in once shown
      const dim = dimRef.current;
      if (dim) {
        dim.style.transition = "none";
        dim.style.opacity = "0";
      }
      bg.style.transition = "none";
      bg.style.opacity = "1";
      setBox(null);
      setReady(true);
      blank(false);
      // everything is painted: only now show the window, so no black or stale frame is ever visible
      await invoke("show_overlay", { fresh: true });
      await nextPaint();
      if (dim && s.img && !s.animating) {
        dim.style.transition = "opacity 140ms ease-out";
        dim.style.opacity = "1";
      }
    };
    const un = listen("capture-ready", () => void load());
    return () => {
      void un.then((f) => f());
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  // ---- keyboard ----
  useEffect(() => {
    const down = (e: KeyboardEvent) => {
      syncMods(e);
      const s = st.current;
      if (!s.img || startingRec.current) return;
      if (e.key === "Alt") e.preventDefault(); // stop menu-bar focus steal
      if (s.editing) return; // the text box has the keyboard: no shortcuts
      // an Enter / Esc held on from ending an edit must not go on to copy or close
      if (e.repeat && e.key === s.endKey) return;
      if (e.key === "Escape") return void closeOverlay();
      if (e.key === " ") {
        e.preventDefault();
        s.space = true;
        return;
      }
      if (e.key === "Enter") return void copy();
      if (!e.ctrlKey && !e.altKey && !e.metaKey && e.key.toLowerCase() === "r") return void record();
      if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "c") return void copy();
      if (!e.ctrlKey && !e.altKey && !e.metaKey && !e.shiftKey) {
        const type = LABEL_KEYS[e.key.toLowerCase()];
        if (type) {
          if (!e.repeat) toggle(type); // does nothing while that feature is off
          return;
        }
      }
      if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "s") {
        e.preventDefault();
        return void saveFile();
      }
      if (e.key === "+" || e.key === "=" || e.key === "-" || e.key === "_") {
        const lens = [...s.anns].reverse().find((a) => a.kind === "lens");
        if (lens) {
          e.preventDefault();
          const up = e.key === "+" || e.key === "=";
          lens.zoom = Math.min(ZMAX, Math.max(ZMIN, (lens.zoom ?? 2) + (up ? 0.25 : -0.25)));
          redraw();
        }
        return;
      }
      if (((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "z") || e.key === "Backspace" || e.key === "Delete") {
        e.preventDefault();
        undo();
      }
    };
    const up = (e: KeyboardEvent) => {
      syncMods(e);
      if (e.key === st.current.endKey) st.current.endKey = "";
      if (e.key === " ") st.current.space = false;
      if (e.key === "Alt") e.preventDefault();
    };
    window.addEventListener("keydown", down);
    window.addEventListener("keyup", up);
    return () => {
      window.removeEventListener("keydown", down);
      window.removeEventListener("keyup", up);
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  // a button released outside the canvas (or while another window had it) must not leave a drag open
  useEffect(() => {
    const release = () => {
      if (st.current.mode !== "idle") onMouseUp();
      setDragging(false);
    };
    const blur = () => {
      release();
      setHeld(null);
    };
    window.addEventListener("mouseup", release);
    window.addEventListener("blur", blur);
    return () => {
      window.removeEventListener("mouseup", release);
      window.removeEventListener("blur", blur);
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  // block page scroll from the wheel (React wheel handlers are passive)
  useEffect(() => {
    const c = canvasRef.current;
    const stop = (e: WheelEvent) => e.preventDefault();
    c?.addEventListener("wheel", stop, { passive: false });
    return () => c?.removeEventListener("wheel", stop);
  }, []);

  /** There is no dblclick event for the right button: detect it by time and distance. */
  const isRightDouble = (e: React.MouseEvent) => {
    const prev = rightClick.current;
    const t = performance.now();
    const twice = !!prev && t - prev.t < 500 && Math.hypot(e.clientX - prev.x, e.clientY - prev.y) < 6;
    rightClick.current = twice ? null : { t, x: e.clientX, y: e.clientY };
    return twice;
  };

  const restoreLast = () => {
    const s = st.current;
    const r = s.img && lastSel(s.img.width, s.img.height);
    if (!r) return false;
    s.anns = [];
    s.cur = null;
    clearLabels();
    s.sel = r;
    redraw();
    syncBox();
    return true;
  };

  // ---- mouse ----
  const onMouseDown = (e: React.MouseEvent) => {
    const s = st.current;
    if (!s.img) return;
    if (s.editing) {
      // pressing elsewhere only keeps the words: no mark, no undo, no new region
      endEdit(true);
      s.commitClick = true;
      rightClick.current = null;
      return;
    }
    // the rest of a double-click that began by ending an edit must not draw or drop the region either
    if (s.commitClick && e.detail > 1) return;
    s.commitClick = false;
    if (e.button === 2) {
      // outside the region (or with none) a double right-click brings back the previous region
      if (s.mode === "idle" && !(s.sel && inside(toImg(e)))) {
        if (isRightDouble(e) && restoreLast()) return;
      } else rightClick.current = null;
      return void undo();
    }
    if (e.button !== 0) return;
    rightClick.current = null;
    const p = toImg(e);

    if (s.sel && s.space) {
      // Space + drag anywhere: move region together with all its marks
      s.mode = "moving";
      s.start = p;
      s.orig = { ...s.sel };
      s.origAnns = s.anns.map((a) => ({
        ...a,
        a: { ...a.a },
        b: { ...a.b },
        pts: a.pts.map((q) => ({ ...q })),
      }));
      return;
    }

    if (s.sel) {
      const h = hit(p);
      if (h) {
        s.mode = "resizing";
        s.handle = h;
        s.orig = { ...s.sel };
        return;
      }
      const label = heldKind(e) ? null : labelAt(p);
      if (label) {
        // a plain drag on a label moves it (labels are drawn above the marks, so they come first)
        const b = labelRect(label)!;
        s.mode = "labelmove";
        s.moved = label;
        s.start = p;
        s.grab = { x: b.x, y: b.y };
        s.grabbed = false;
        if (canvasRef.current) canvasRef.current.style.cursor = "grabbing";
        return;
      }
      if (inside(p) && !e.shiftKey && !e.ctrlKey && !e.altKey && !e.metaKey) {
        // plain drag on a lens grabs and moves it
        for (let i = s.anns.length - 1; i >= 0; i--) {
          const a = s.anns[i];
          if (a.kind !== "lens") continue;
          const g = lensGeom(a);
          if (Math.hypot(p.x - g.cx, p.y - g.cy) <= g.rad) {
            s.mode = "lensmove";
            s.lens = a;
            s.start = p;
            s.lensOrig = { a: { ...a.a }, b: { ...a.b } };
            return;
          }
        }
      }
      if (inside(p)) {
        s.mode = "drawing";
        // held modifier keys override the tool picked in the toolbar
        const kind = heldKind(e) ?? s.tool;
        setDrawing(kind);
        s.cur = { kind, a: p, b: p, pts: [p], ...(kind === "lens" ? { zoom: 2 } : {}) };
        return;
      }
    }
    // start a fresh selection
    s.anns = [];
    clearLabels();
    s.mode = "selecting";
    s.start = p;
    s.sel = { x: p.x, y: p.y, w: 0, h: 0 };
    redraw();
    syncBox();
  };

  const onMouseMove = (e: React.MouseEvent) => {
    const s = st.current;
    const c = canvasRef.current;
    if (!s.img || !c) return;
    const p = toImg(e);
    const bw = s.img.width;
    const bh = s.img.height;
    const clamp = (q: Pt): Pt => ({
      x: Math.min(Math.max(q.x, 0), bw),
      y: Math.min(Math.max(q.y, 0), bh),
    });

    switch (s.mode) {
      case "selecting": {
        s.sel = normRect(s.start, clamp(p));
        redraw();
        syncBox();
        return;
      }
      case "drawing": {
        if (!s.cur || !s.sel) return;
        const q = clamp(p);
        s.cur.b = q;
        if (s.cur.kind === "pin") s.cur.a = q; // a pin follows the pointer until released
        if (s.cur.kind === "pen") s.cur.pts.push(q);
        redraw();
        return;
      }
      case "labelmove": {
        const l = s.moved;
        const b = l && s.labels.includes(l) ? labelRect(l) : null;
        if (!l || !b || !s.sel) return;
        const dx = p.x - s.start.x;
        const dy = p.y - s.start.y;
        // a few px of slack, so that a double-click does not nudge it
        if (!s.grabbed && Math.hypot(dx, dy) < 3 * s.S) return;
        s.grabbed = true;
        Object.assign(l, labelOffsets(l.type, b, s.sel, s.grab.x + dx, s.grab.y + dy));
        redraw();
        return;
      }
      case "lensmove": {
        if (!s.lens || !s.lensOrig) return;
        const dx = p.x - s.start.x;
        const dy = p.y - s.start.y;
        s.lens.a = { x: s.lensOrig.a.x + dx, y: s.lensOrig.a.y + dy };
        s.lens.b = { x: s.lensOrig.b.x + dx, y: s.lensOrig.b.y + dy };
        redraw();
        return;
      }
      case "resizing": {
        if (!s.orig || !s.handle) return;
        let l = s.orig.x;
        let t = s.orig.y;
        let r = s.orig.x + s.orig.w;
        let b = s.orig.y + s.orig.h;
        const q = clamp(p);
        if (s.handle.includes("w")) l = q.x;
        if (s.handle.includes("e")) r = q.x;
        if (s.handle.includes("n")) t = q.y;
        if (s.handle.includes("s")) b = q.y;
        s.sel = { x: Math.min(l, r), y: Math.min(t, b), w: Math.abs(r - l), h: Math.abs(b - t) };
        redraw();
        syncBox();
        return;
      }
      case "moving": {
        if (!s.orig) return;
        const dx = Math.min(Math.max(p.x - s.start.x, -s.orig.x), bw - s.orig.x - s.orig.w);
        const dy = Math.min(Math.max(p.y - s.start.y, -s.orig.y), bh - s.orig.y - s.orig.h);
        s.sel = { ...s.orig, x: s.orig.x + dx, y: s.orig.y + dy };
        const mv = (q: Pt): Pt => ({ x: q.x + dx, y: q.y + dy });
        s.anns = s.origAnns.map((a) => ({ ...a, a: mv(a.a), b: mv(a.b), pts: a.pts.map(mv) }));
        redraw();
        syncBox();
        return;
      }
      default: {
        const h = hit(p);
        const onLens = s.anns.some((a) => {
          if (a.kind !== "lens") return false;
          const g = lensGeom(a);
          return Math.hypot(p.x - g.cx, p.y - g.cy) <= g.rad;
        });
        const grab = onLens || (!heldKind(e) && !!labelAt(p));
        c.style.cursor = s.space && s.sel ? "move" : h ? CURSORS[h] : grab ? "grab" : "crosshair";
      }
    }
  };

  const onMouseUp = () => {
    const s = st.current;
    if (s.mode === "selecting") {
      if (!s.sel || s.sel.w < 6 || s.sel.h < 6) s.sel = null;
      else s.sel = { x: Math.round(s.sel.x), y: Math.round(s.sel.y), w: Math.round(s.sel.w), h: Math.round(s.sel.h) };
    } else if (s.mode === "drawing" && s.cur) {
      const an = s.cur;
      const dist = Math.hypot(an.b.x - an.a.x, an.b.y - an.a.y);
      if (dist < 6 * s.S) an.kind = "pin"; // plain click = numbered pin
      s.anns.push(an);
      s.cur = null;
    } else if (s.mode === "labelmove") {
      s.moved = null;
      if (canvasRef.current) canvasRef.current.style.cursor = "grab";
    } else if (s.mode === "resizing" && s.sel) {
      s.sel = { x: Math.round(s.sel.x), y: Math.round(s.sel.y), w: Math.round(s.sel.w), h: Math.round(s.sel.h) };
    }
    s.mode = "idle";
    setDrawing(null);
    s.handle = null;
    s.lens = null;
    redraw();
    syncBox();
  };

  // wheel over a lens = change its zoom
  const onWheel = (e: React.WheelEvent) => {
    const s = st.current;
    if (!s.img) return;
    const p = toImg(e);
    for (let i = s.anns.length - 1; i >= 0; i--) {
      const a = s.anns[i];
      if (a.kind !== "lens") continue;
      const g = lensGeom(a);
      if (Math.hypot(p.x - g.cx, p.y - g.cy) <= g.rad) {
        const d = e.deltaY < 0 ? 0.25 : -0.25;
        a.zoom = Math.min(ZMAX, Math.max(ZMIN, (a.zoom ?? 2) + d));
        redraw();
        return;
      }
    }
  };

  // double-click outside the region = select the whole current monitor
  const onDoubleClick = (e: React.MouseEvent) => {
    const s = st.current;
    if (!s.img || s.editing) return;
    const p = toImg(e);
    if (s.sel && inside(p)) {
      // on a label: type its words. Anywhere else inside the region, clicks are pins
      const label = e.button === 0 && !s.space && !heldKind(e) && !hit(p) ? labelAt(p) : null;
      if (label) startEdit(label); // also straight after typing in the other label
      return;
    }
    if (s.commitClick) return; // its first click only ended typing
    const m = s.mons.find((r) => p.x >= r.x && p.x < r.x + r.w && p.y >= r.y && p.y < r.y + r.h);
    if (!m) return;
    s.anns = [];
    s.cur = null;
    clearLabels();
    s.mode = "idle";
    s.sel = { ...m };
    redraw();
    syncBox();
  };

  /** The monitor holding the centre of a region given in CSS px. */
  const monitorOf = (r: Rect) => {
    const s = st.current;
    const cx = (r.x + r.w / 2) * s.kx;
    const cy = (r.y + r.h / 2) * s.ky;
    return s.mons.find((m) => cx >= m.x && cx < m.x + m.w && cy >= m.y && cy < m.y + m.h);
  };

  /** A monitor's usable area (above the taskbar) in CSS px. */
  const cssArea = (m: MonitorShot | undefined) => {
    const { kx, ky } = st.current;
    return m
      ? { left: m.x / kx, top: m.y / ky, right: m.wr / kx, bottom: m.wb / ky }
      : { left: 0, top: 0, right: window.innerWidth, bottom: window.innerHeight };
  };

  // toolbar placement: right-aligned under the region, always fully on the region's monitor
  useLayoutEffect(() => {
    const el = tbRef.current;
    const s = st.current;
    if (!box || !el) return setTbPos(null);
    const w = el.offsetWidth;
    const h = el.offsetHeight;
    const m = monitorOf(box);
    const left = m ? m.x / s.kx : 0;
    const top = m ? m.y / s.ky : 0;
    const right = m ? (m.x + m.w) / s.kx : window.innerWidth;
    const bottom = m ? (m.y + m.h) / s.ky : window.innerHeight;
    const clamp = (v: number, lo: number, hi: number) => Math.max(lo, Math.min(v, hi));
    const below = box.y + box.h + 8;
    const above = box.y - h - 28; // clear of the size label
    setTbPos({
      left: clamp(box.x + box.w - w, left + 8, right - w - 8),
      top:
        below + h <= bottom - 4
          ? Math.max(below, top + 4)
          : above >= top + 4
            ? above
            : clamp(box.y + box.h - h - 8, top + 4, bottom - h - 4), // region fills the screen: inside
    });
  }, [box, ready, exp]);

  // the text box sits exactly where its label is drawn
  const editing = typed !== null ? st.current.editing?.label : undefined;
  const editRect = editing ? labelRect(editing) : null;

  return (
    <div
      ref={rootRef}
      className="overlay"
      onContextMenu={(e) => e.preventDefault()}
      onMouseMoveCapture={syncMods}
      onMouseDownCapture={syncMods}
    >
      <canvas ref={bgRef} className="layer" />
      <div ref={dimRef} className="dim" />
      <canvas
        ref={canvasRef}
        className="layer"
        onMouseDown={(e) => {
          onMouseDown(e);
          setDragging(st.current.mode !== "idle");
        }}
        onMouseMove={onMouseMove}
        onMouseUp={() => {
          onMouseUp();
          setDragging(false);
        }}
        onDoubleClick={onDoubleClick}
        onWheel={onWheel}
      />
      {box && editing && editRect && typed !== null && (
        <LabelEdit
          type={editing.type}
          value={typed}
          word={editing.word}
          left={editRect.x / st.current.kx}
          top={editRect.y / st.current.ky}
          width={editRect.w / st.current.kx}
          unit={(editRect.k * unit(st.current.S)) / st.current.kx}
          onChange={typeText}
          onDone={endEdit}
        />
      )}
      {err && <div className="err">{err}</div>}
      {ready && hudMon && !box && (
        // bottom right of the monitor where the hotkey was pressed, above the taskbar
        <Help
          className={dragging ? "help lone passive" : "help lone"}
          style={{
            right: window.innerWidth - hudMon.wr / st.current.kx + 14,
            bottom: window.innerHeight - hudMon.wb / st.current.ky + 14,
          }}
          area={() => cssArea(hudMon)}
          verdict={exp.verdict}
          names={exp.names}
        />
      )}
      {box && (
        <div
          ref={tbRef}
          className={dragging ? "toolbar passive" : "toolbar"}
          style={tbPos ?? { left: 0, top: 0, visibility: "hidden" }}
          onMouseDown={(e) => {
            e.stopPropagation();
            e.preventDefault(); // no focus: Enter and Space stay overlay shortcuts
            endEdit(true); // a label's text box would not lose focus by itself
          }}
        >
          {TOOLS.map(([k, title]) => (
            <button
              key={k}
              className={lit === k ? "icon on" : "icon"}
              onClick={() => pickTool(k)}
              title={title}
              aria-label={title}
              aria-pressed={lit === k}
            >
              {icons[k]}
            </button>
          ))}
          {(exp.verdict || exp.names) && <span className="sep" />}
          {exp.verdict &&
            VERDICT_BUTTONS.map(([v, title, icon]) => (
              <button
                key={v}
                className={`icon verdict-${v}${onLabels.includes(v) ? " on" : ""}`}
                onClick={() => toggle(v)}
                title={title}
                aria-label={title}
                aria-pressed={onLabels.includes(v)}
              >
                {icon}
              </button>
            ))}
          {exp.names && (
            <button
              className={onLabels.includes("name") ? "icon on" : "icon"}
              onClick={() => toggle("name")}
              title="Image name label (I)"
              aria-label="Image name label (I)"
              aria-pressed={onLabels.includes("name")}
            >
              {icons.tag}
            </button>
          )}
          <span className="sep" />
          <button className="icon" onClick={undo} title="Undo (Ctrl+Z, right-click)" aria-label="Undo">{icons.undo}</button>
          <button className="icon" onClick={() => void saveFile()} title="Save (Ctrl+S)" aria-label="Save">{icons.save}</button>
          <button className="rec" onClick={() => void record()} title="Record video (R)">{icons.record}Rec</button>
          <button className="primary" onClick={() => void copy()} title="Copy (Enter)">Copy</button>
          <button className="icon" onClick={() => void closeOverlay()} title="Close (Esc)" aria-label="Close">{icons.close}</button>
          <Help
            className="help in-bar"
            area={() => cssArea(monitorOf(box))}
            verdict={exp.verdict}
            names={exp.names}
          />
        </div>
      )}
    </div>
  );
}
