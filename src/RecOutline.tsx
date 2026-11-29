import { useEffect, useRef, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import { nextPaint } from "./ui";

/** Red inset glow around the recorded region (this window is not part of the video). It rests
 * invisible, so showing the window never makes it pop: it eases in only once told to. */
export default function RecOutline() {
  const [on, setOn] = useState(false);
  const [paused, setPaused] = useState(false);
  const wanted = useRef(false);

  useEffect(() => {
    const a = listen<boolean>("rec-anim", ({ payload }) => {
      wanted.current = payload;
      if (!payload) return setOn(false);
      setPaused(false);
      // the window has only just been shown: let it paint the resting state first
      void nextPaint().then(() => setOn(wanted.current));
    });
    const b = listen<boolean>("rec-paused", ({ payload }) => setPaused(payload));
    return () => {
      void a.then((f) => f());
      void b.then((f) => f());
    };
  }, []);

  return <div className={`rec-outline${on ? " in" : ""}${paused ? " paused" : ""}`} />;
}
