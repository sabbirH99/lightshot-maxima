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
