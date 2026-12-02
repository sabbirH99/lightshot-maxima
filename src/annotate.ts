import { Offer, offerText } from "./imageName";

export type Pt = { x: number; y: number };
export type Rect = { x: number; y: number; w: number; h: number };
export type Kind = "rect" | "ellipse" | "arrow" | "pen" | "pin" | "lens";
export type Ann = { kind: Kind; a: Pt; b: Pt; pts: Pt[]; zoom?: number };
export const ZMIN = 1.5;
export const ZMAX = 8;

/** Lens circle: centered between a and b, diameter = longer side of the drag. */
export function lensGeom(an: Ann) {
  const r = normRect(an.a, an.b);
  return { cx: r.x + r.w / 2, cy: r.y + r.h / 2, rad: Math.max(r.w, r.h) / 2 };
}

export const COLOR = "#ff3b30";

/** Keyboard + mouse combo: modifier held at mouse-down picks the shape. */
export function kindFromMods(e: {
  shiftKey: boolean;
  ctrlKey: boolean;
  altKey: boolean;
  metaKey: boolean;
}): Kind {
  if (e.altKey) return "pen";
  if (e.shiftKey && (e.ctrlKey || e.metaKey)) return "lens";
  if (e.shiftKey) return "arrow";
  if (e.ctrlKey || e.metaKey) return "ellipse";
  return "rect";
}

export function normRect(a: Pt, b: Pt): Rect {
  return {
    x: Math.min(a.x, b.x),
    y: Math.min(a.y, b.y),
    w: Math.abs(a.x - b.x),
    h: Math.abs(a.y - b.y),
  };
}

function badgeAnchor(an: Ann): Pt {
  switch (an.kind) {
    case "rect": {
      const r = normRect(an.a, an.b);
      return { x: r.x, y: r.y };
    }
    case "ellipse": {
      const r = normRect(an.a, an.b);
      const k = Math.SQRT1_2;
      return { x: r.x + r.w / 2 - (r.w / 2) * k, y: r.y + r.h / 2 - (r.h / 2) * k };
    }
    case "pen":
      return an.pts[0] ?? an.a;
    case "lens": {
      const g = lensGeom(an);
      return { x: g.cx - g.rad * Math.SQRT1_2, y: g.cy - g.rad * Math.SQRT1_2 };
    }
    default:
      return an.a;
  }
}

function drawBadge(ctx: CanvasRenderingContext2D, p: Pt, n: number, S: number, bounds: Rect) {
  const r = 11 * S;
  // keep the badge fully inside the capture so it is never cropped
  const cx = Math.min(Math.max(p.x, bounds.x + r), bounds.x + bounds.w - r);
  const cy = Math.min(Math.max(p.y, bounds.y + r), bounds.y + bounds.h - r);
  ctx.save();
  ctx.shadowColor = "rgba(0,0,0,0.5)";
  ctx.shadowBlur = 4 * S;
  ctx.fillStyle = COLOR;
  ctx.beginPath();
  ctx.arc(cx, cy, r, 0, Math.PI * 2);
  ctx.fill();
  ctx.shadowColor = "transparent";
  ctx.lineWidth = 2 * S;
  ctx.strokeStyle = "#ffffff";
  ctx.stroke();
  ctx.fillStyle = "#ffffff";
  ctx.font = `700 ${(n > 9 ? 11 : 13) * S}px system-ui, sans-serif`;
  ctx.textAlign = "center";
  ctx.textBaseline = "middle";
  ctx.fillText(String(n), cx, cy + 0.5 * S);
  ctx.restore();
}

function drawShape(ctx: CanvasRenderingContext2D, an: Ann, S: number) {
  ctx.strokeStyle = COLOR;
  ctx.lineWidth = 3 * S;
  ctx.lineCap = "round";
  ctx.lineJoin = "round";
  switch (an.kind) {
    case "rect": {
      const r = normRect(an.a, an.b);
      ctx.strokeRect(r.x, r.y, r.w, r.h);
      break;
    }
    case "ellipse": {
      const r = normRect(an.a, an.b);
      ctx.beginPath();
      ctx.ellipse(r.x + r.w / 2, r.y + r.h / 2, r.w / 2, r.h / 2, 0, 0, Math.PI * 2);
      ctx.stroke();
      break;
    }
    case "arrow": {
      const { a, b } = an;
      const ang = Math.atan2(b.y - a.y, b.x - a.x);
      const head = 16 * S;
      ctx.beginPath();
      ctx.moveTo(a.x, a.y);
      ctx.lineTo(b.x, b.y);
      ctx.moveTo(b.x, b.y);
      ctx.lineTo(b.x - head * Math.cos(ang - 0.45), b.y - head * Math.sin(ang - 0.45));
      ctx.moveTo(b.x, b.y);
      ctx.lineTo(b.x - head * Math.cos(ang + 0.45), b.y - head * Math.sin(ang + 0.45));
      ctx.stroke();
      break;
    }
    case "pen": {
      if (an.pts.length < 2) break;
      ctx.beginPath();
      ctx.moveTo(an.pts[0].x, an.pts[0].y);
      for (const p of an.pts.slice(1)) ctx.lineTo(p.x, p.y);
      ctx.stroke();
      break;
    }
    case "pin":
    case "lens":
      break;
  }
}

function drawLens(ctx: CanvasRenderingContext2D, an: Ann, S: number, src: CanvasImageSource) {
  const { cx, cy, rad } = lensGeom(an);
  if (rad < 2) return;
  const z = an.zoom ?? 2;
  // soft drop shadow under the glass
  ctx.save();
  ctx.shadowColor = "rgba(0,0,0,0.45)";
  ctx.shadowBlur = 14 * S;
  ctx.shadowOffsetY = 4 * S;
  ctx.fillStyle = "#000";
  ctx.beginPath();
  ctx.arc(cx, cy, rad, 0, Math.PI * 2);
  ctx.fill();
  ctx.restore();
  // magnified original, clipped to the circle
  ctx.save();
  ctx.beginPath();
  ctx.arc(cx, cy, rad, 0, Math.PI * 2);
  ctx.clip();
  ctx.translate(cx, cy);
  ctx.scale(z, z);
  ctx.translate(-cx, -cy);
  ctx.drawImage(src, 0, 0);
  ctx.restore();
  // gloss: diagonal highlight
  ctx.save();
  ctx.beginPath();
  ctx.arc(cx, cy, rad, 0, Math.PI * 2);
  ctx.clip();
  const g = ctx.createLinearGradient(cx - rad, cy - rad, cx + rad, cy + rad);
  g.addColorStop(0, "rgba(255,255,255,0.28)");
  g.addColorStop(0.45, "rgba(255,255,255,0.05)");
  g.addColorStop(0.55, "rgba(255,255,255,0)");
  g.addColorStop(1, "rgba(255,255,255,0.1)");
  ctx.fillStyle = g;
  ctx.fillRect(cx - rad, cy - rad, rad * 2, rad * 2);
  ctx.restore();
  // rim
  ctx.save();
  ctx.lineWidth = 2.5 * S;
  ctx.strokeStyle = "rgba(255,255,255,0.9)";
  ctx.beginPath();
  ctx.arc(cx, cy, rad, 0, Math.PI * 2);
  ctx.stroke();
  ctx.lineWidth = 1 * S;
  ctx.strokeStyle = "rgba(0,0,0,0.35)";
  ctx.beginPath();
  ctx.arc(cx, cy, rad + 1.5 * S, 0, Math.PI * 2);
  ctx.stroke();
  // zoom label near the rim (lower right)
  const label = `${z.toFixed(1)}x`;
  ctx.font = `700 ${11 * S}px system-ui, sans-serif`;
  const tw = ctx.measureText(label).width + 10 * S;
  const k = Math.SQRT1_2;
  const lx = cx + rad * k - tw / 2;
  const ly = cy + rad * k - 8 * S;
  ctx.fillStyle = "rgba(20,20,20,0.85)";
  ctx.beginPath();
  ctx.roundRect(lx, ly, tw, 16 * S, 8 * S);
  ctx.fill();
  ctx.fillStyle = "#fff";
  ctx.textAlign = "center";
  ctx.textBaseline = "middle";
  ctx.fillText(label, lx + tw / 2, ly + 8.5 * S);
  ctx.restore();
}

/** Draw all shapes, then all number badges on top. Numbers = creation order. */
export function drawAnnotations(
  ctx: CanvasRenderingContext2D,
  anns: Ann[],
  S: number,
  bounds: Rect,
  src: CanvasImageSource
) {
  for (const an of anns) {
    if (an.kind === "lens") drawLens(ctx, an, S, src);
    else drawShape(ctx, an, S);
  }

  if (anns.length < 2) {
    // a single mark needs no number; a lone click-pin becomes a plain dot so it stays visible
    const only = anns[0];
    if (only && only.kind === "pin") {
      ctx.save();
      ctx.shadowColor = "rgba(0,0,0,0.5)";
      ctx.shadowBlur = 4 * S;
      ctx.fillStyle = COLOR;
      ctx.beginPath();
      ctx.arc(only.a.x, only.a.y, 6 * S, 0, Math.PI * 2);
      ctx.fill();
      ctx.shadowColor = "transparent";
      ctx.lineWidth = 2 * S;
      ctx.strokeStyle = "#ffffff";
      ctx.stroke();
      ctx.restore();
    }
    return;
  }

  anns.forEach((an, i) => drawBadge(ctx, badgeAnchor(an), i + 1, S, bounds));
}

/* ---------- text labels: the verdict ("Correct" / "Wrong") and the image name ("Image A") ---------- */

export type Verdict = "correct" | "wrong";
export type LabelType = Verdict | "name";

/** A label is not part of the mark numbering. It is placed from a top corner of the region (the verdict
 * from the right one, the name from the left one): dx = gap from that side, dy = gap from the top.
 * `text` = the words typed or offered, `word` = what an emptied label falls back to,
 * `after` = how many marks existed when it was added (for undo). */
export type Label = {
  type: LabelType;
  text: string;
  word: string;
  dx: number;
  dy: number;
  after: number;
  /** image name only: the place in the name sequence that was offered */
  offer?: Offer;
};

export const VERDICT_WORDS: Record<Verdict, string> = { correct: "Correct", wrong: "Wrong" };
export const LABEL_COLORS: Record<LabelType, string> = {
  correct: "#15803d",
  wrong: "#b91c1c",
  name: "#1f2430",
};
export const NOTE_MAX = 60;
/** gap to the top corner: more than the corner handle's grab area (9) */
export const LABEL_INSET = 12;
/** sizes in label units (see unit()); the height and padding include the white border */
export const LABEL = { h: 28, padL: 10, padName: 12, icon: 14, gap: 7, padR: 12, radius: 6, font: 14, border: 2 };
/** makes everything about a label, its inset included, this much bigger */
export const LABEL_SCALE = 1.2;
/** image px per label unit, before `k` shrinks a label in a small region */
export const unit = (S: number) => S * LABEL_SCALE;

export const labelFont = (px: number) => `600 ${px}px system-ui, "Segoe UI", sans-serif`;

/** The words shown and exported: an emptied label falls back to its default words. */
export const labelText = (l: Label) => (l.text.trim() ? l.text : l.word);

const sameSlot = (a: LabelType, b: LabelType) => (a === "name") === (b === "name");

/** A label button or key. At most one verdict and one name; the list is in the order they were added.
 * Same button again removes; the other verdict swaps in place (same position, default word). */
export function toggleLabel(
  labels: Label[],
  type: LabelType,
  marks: number,
  S: number,
  offer?: Offer
): Label[] {
  const cur = labels.find((l) => sameSlot(l.type, type));
  if (cur?.type === type) return labels.filter((l) => l !== cur);
  const word = type === "name" ? offerText(offer!) : VERDICT_WORDS[type];
  if (cur) return labels.map((l) => (l === cur ? { ...cur, type, word, text: word } : l));
  const added: Label = { type, word, text: word, dx: LABEL_INSET * unit(S), dy: LABEL_INSET * unit(S), after: marks };
  if (offer) added.offer = offer;
  return [...labels, added];
}

/** Last added goes first: the newest label that no mark was added after, otherwise the latest mark. */
export function undoTarget(labels: Label[], marks: number): Label | "mark" | null {
  for (let i = labels.length - 1; i >= 0; i--) if (marks <= labels[i].after) return labels[i];
  return marks ? "mark" : null;
}

export type LabelBox = Rect & { k: number };

const within = (v: number, lo: number, hi: number) => Math.max(lo, Math.min(v, hi));

/** Everything in a label's width that is not text, in LABEL units: [left of the text, right of it]. */
const pads = (type: LabelType): [number, number] =>
  type === "name" ? [LABEL.padName, LABEL.padName] : [LABEL.padL + LABEL.icon + LABEL.gap, LABEL.padR];

/** Where a label is drawn: always fully inside `bounds`, shrunk if the region is too small for it.
 * `textW` = width of the words at scale S. The stored offsets are not changed by the clamping. */
export function labelBox(l: Label, bounds: Rect, S: number, textW: number): LabelBox {
  const [pl, pr] = pads(l.type);
  const fullW = (pl + pr) * unit(S) + textW;
  const fullH = LABEL.h * unit(S);
  const k = Math.max(0, Math.min(1, bounds.w / fullW, bounds.h / fullH));
  const w = fullW * k;
  const h = fullH * k;
  const x = l.type === "name" ? bounds.x + l.dx : bounds.x + bounds.w - l.dx - w;
  return {
    x: within(x, bounds.x, bounds.x + bounds.w - w),
    y: within(bounds.y + l.dy, bounds.y, bounds.y + bounds.h - h),
    w,
    h,
    k,
  };
}

/** The offsets for a label dragged so that its top left corner is at (x, y). */
export function labelOffsets(type: LabelType, box: LabelBox, bounds: Rect, x: number, y: number) {
  const cx = within(x, bounds.x, bounds.x + bounds.w - box.w);
  const cy = within(y, bounds.y, bounds.y + bounds.h - box.h);
  return {
    dx: type === "name" ? cx - bounds.x : bounds.x + bounds.w - (cx + box.w),
    dy: cy - bounds.y,
  };
}

export function measureLabel(ctx: CanvasRenderingContext2D, l: Label, bounds: Rect, S: number) {
  ctx.save();
  ctx.font = labelFont(LABEL.font * unit(S));
  const w = ctx.measureText(labelText(l)).width;
  ctx.restore();
  return labelBox(l, bounds, S, w);
}

/** Drawn above all marks, both on screen and into the exported image. */
export function drawLabel(ctx: CanvasRenderingContext2D, l: Label, bounds: Rect, S: number) {
  const b = measureLabel(ctx, l, bounds, S);
  if (b.k <= 0) return;
  const u = b.k * unit(S);
  ctx.save();
  ctx.translate(b.x, b.y);
  ctx.scale(u, u); // from here on: the sizes in LABEL
  ctx.shadowColor = "rgba(0,0,0,0.45)";
  ctx.shadowBlur = 5 * unit(S);
  ctx.fillStyle = LABEL_COLORS[l.type];
  ctx.beginPath();
  ctx.roundRect(0, 0, b.w / u, LABEL.h, LABEL.radius);
  ctx.fill();
  ctx.shadowColor = "transparent";
  // a white border, inside the label's box, sets it off from any picture, dark ones included
  const edge = LABEL.border;
  ctx.strokeStyle = "#ffffff";
  ctx.lineWidth = edge;
  ctx.beginPath();
  ctx.roundRect(edge / 2, edge / 2, b.w / u - edge, LABEL.h - edge, LABEL.radius - edge / 2);
  ctx.stroke();
  if (l.type !== "name") {
    // the icon, drawn as paths in a 14 x 14 square
    ctx.save();
    ctx.translate(LABEL.padL, (LABEL.h - LABEL.icon) / 2);
    ctx.strokeStyle = "#ffffff";
    ctx.lineWidth = 2.4;
    ctx.lineCap = "round";
    ctx.lineJoin = "round";
    ctx.beginPath();
    if (l.type === "correct") {
      ctx.moveTo(2, 7.5);
      ctx.lineTo(5.5, 11);
      ctx.lineTo(12, 3.5);
    } else {
      ctx.moveTo(3, 3);
      ctx.lineTo(11, 11);
      ctx.moveTo(11, 3);
      ctx.lineTo(3, 11);
    }
    ctx.stroke();
    ctx.restore();
  }
  ctx.fillStyle = "#ffffff";
  ctx.font = labelFont(LABEL.font);
  ctx.textAlign = "left";
  ctx.textBaseline = "middle";
  ctx.fillText(labelText(l), pads(l.type)[0], LABEL.h / 2 + 0.5);
  ctx.restore();
}
