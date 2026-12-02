import { useRef } from "react";

const HELP: [string, string][] = [
  ["Drag", "select, then rectangle"],
  ["Shift / Ctrl / Alt", "arrow / ellipse / pen"],
  ["Ctrl+Shift", "lens (wheel, + - zoom)"],
  ["Click", "number pin"],
  ["Double-click", "full screen"],
  ["Right double-click", "last region"],
  ["Space+drag", "move region"],
  ["Right-click, Ctrl+Z", "undo"],
  ["Enter / Ctrl+S", "copy / save"],
  ["R / Esc", "record / close"],
  ["Esc Esc", "recording: discard"],
];

/** Extra rows for the experimental labels that are switched on, listed after "Click". */
function rows(verdict?: boolean, names?: boolean): [string, string][] {
  const extra: [string, string][] = [];
  if (verdict) extra.push(["C / W", "correct / wrong label"]);
  if (names) extra.push(["I", "image name label"]);
  if (extra.length) extra.push(["Double-click label", "edit its text"]);
  const at = HELP.findIndex(([k]) => k === "Click") + 1;
  return [...HELP.slice(0, at), ...extra, ...HELP.slice(at)];
}

type Area = { left: number; top: number; right: number; bottom: number };

/** The "?" button: hovering shows the shortcuts. The list opens above (or else below) the button,
 * right-aligned with it, and is kept inside `area` (the monitor it is on). */
export default function Help(props: {
  className: string;
  style?: React.CSSProperties;
  area: () => Area;
  verdict?: boolean;
  names?: boolean;
}) {
  const tip = useRef<HTMLDListElement>(null);

  const place = (e: React.MouseEvent<HTMLElement>) => {
    const t = tip.current;
    if (!t) return;
    const btn = e.currentTarget.getBoundingClientRect();
    const a = props.area();
    const w = t.offsetWidth;
    const h = t.offsetHeight;
    const clamp = (v: number, lo: number, hi: number) => Math.max(lo, Math.min(v, hi));
    const above = btn.top - h - 10;
    const below = btn.bottom + 10;
    const y = above >= a.top + 4 ? above : below + h <= a.bottom - 4 ? below : clamp(above, a.top + 4, a.bottom - h - 4);
    const x = clamp(btn.right - w, a.left + 8, a.right - w - 8);
    t.style.left = `${x - btn.left}px`;
    t.style.top = `${y - btn.top}px`;
  };

  return (
    <div
      className={props.className}
      style={props.style}
      onMouseEnter={place}
      onMouseDown={(e) => e.preventDefault()}
    >
      <span className="help-btn" aria-label="Shortcuts">?</span>
      <dl ref={tip} className="help-tip">
        {rows(props.verdict, props.names).map(([k, v]) => (
          <div key={k}>
            <dt>{k}</dt>
            <dd>{v}</dd>
          </div>
        ))}
      </dl>
    </div>
  );
}
