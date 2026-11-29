import { useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";

// Drawn into the video. The window is click-through, so events come from the Rust mouse watcher.
// x/y (and x2/y2 for drags) are fractions of the recorded region.
type FxEvent = {
  kind: "click" | "arm" | "drag" | "dragend" | "miss" | "cancel";
  button: "left" | "right";
  x: number;
  y: number;
  x2: number;
  y2: number;
};

type Box = { x: number; y: number; w: number; h: number };
type Ripple = { id: number; x: number; y: number; right: boolean };

const pct = (v: number) => `${v * 100}%`;
const boxOf = (e: FxEvent): Box => ({
  x: Math.min(e.x, e.x2),
  y: Math.min(e.y, e.y2),
  w: Math.abs(e.x2 - e.x),
  h: Math.abs(e.y2 - e.y),
});
const boxStyle = (b: Box) => ({ left: pct(b.x), top: pct(b.y), width: pct(b.w), height: pct(b.h) });

export default function RecFx() {
  const [ripples, setRipples] = useState<Ripple[]>([]);
  const [armed, setArmed] = useState(false);
  const [live, setLive] = useState<Box | null>(null); // box being dragged
  const [held, setHeld] = useState<(Box & { id: number })[]>([]); // released boxes, fading out
  const nextId = useRef(0);

  useEffect(() => {
    const reset = () => {
      setRipples([]);
      setHeld([]);
      setLive(null);
      setArmed(false);
    };
    const a = listen<FxEvent>("fx", ({ payload: e }) => {
      const id = ++nextId.current;
      switch (e.kind) {
        case "click":
          setRipples((r) => [...r.slice(-11), { id, x: e.x, y: e.y, right: e.button === "right" }]);
          return;
        case "arm":
          setArmed(true);
          return;
        case "drag":
          setLive(boxOf(e));
          return;
        case "dragend": // highlight mode stays on for the next box
          setHeld((h) => [...h, { ...boxOf(e), id }]);
          setLive(null);
          return;
        case "miss": // a plain click draws nothing
          setLive(null);
          return;
        case "cancel":
          setLive(null);
          setArmed(false);
      }
    });
    // each recording starts clean (nothing left over from the last one)
    const b = listen("rec-fx-reset", reset);
    return () => {
      void a.then((f) => f());
      void b.then((f) => f());
    };
  }, []);

  return (
    <div
      className={armed ? "fx armed" : "fx"}
      onContextMenu={(e) => e.preventDefault()}
      // only reached while this window takes the mouse: lets the app check that it can see it too
      onPointerDown={() => armed && void invoke("highlight_pointer")}
    >
      {ripples.map((r) => (
        <span
          key={r.id}
          className={r.right ? "fx-ripple right" : "fx-ripple"}
          style={{ left: pct(r.x), top: pct(r.y) }}
          onAnimationEnd={() => setRipples((all) => all.filter((o) => o.id !== r.id))}
        />
      ))}
      {live && <div className="fx-box" style={boxStyle(live)} />}
      {held.map((b) => (
        <div
          key={b.id}
          className="fx-box done"
          style={boxStyle(b)}
          onAnimationEnd={() => setHeld((all) => all.filter((o) => o.id !== b.id))}
        />
      ))}
    </div>
  );
}
