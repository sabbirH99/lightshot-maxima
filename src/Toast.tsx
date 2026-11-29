import { useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { icons } from "./icons";
import { nextPaint, sleep } from "./ui";

type Data = { id: number; name: string; note: string; warning: string | null };

const STAY_MS = 6000;
const STAY_WARNING_MS = 12000;

/** "Saved" notice in its own small window. Click: show the file in Explorer. Hovering keeps it open. */
export default function Toast() {
  const [data, setData] = useState<Data | null>(null);
  const [shown, setShown] = useState(false);
  const current = useRef(0);
  const timer = useRef<ReturnType<typeof setTimeout>>();
  const left = useRef(0); // time still to stay
  const since = useRef(0);
  const hovered = useRef(false);

  const close = async (id: number) => {
    clearTimeout(timer.current);
    if (id !== current.current) return;
    setShown(false);
    await sleep(160);
    if (id === current.current) await invoke("close_toast", { id });
  };

  const run = () => {
    clearTimeout(timer.current);
    since.current = performance.now();
    const id = current.current;
    timer.current = setTimeout(() => void close(id), left.current);
  };

  const hover = (on: boolean) => {
    if (on === hovered.current) return;
    hovered.current = on;
    if (on) {
      clearTimeout(timer.current);
      left.current = Math.max(1500, left.current - (performance.now() - since.current));
    } else run();
  };

  useEffect(() => {
    const sub = listen<Data>("toast", ({ payload }) => {
      // a newer save replaces whatever is showing
      current.current = payload.id;
      hovered.current = false;
      left.current = payload.warning ? STAY_WARNING_MS : STAY_MS;
      setData(payload);
      setShown(false);
      run();
      void nextPaint().then(() => setShown(true));
    });
    return () => {
      clearTimeout(timer.current);
      void sub.then((f) => f());
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  if (!data) return null;
  const open = () => {
    void invoke("reveal_saved", { id: data.id });
    void close(data.id);
  };

  return (
    <div
      className={`savedtoast${shown ? " in" : ""}${data.warning ? " warn" : ""}`}
      onMouseEnter={() => hover(true)}
      onMouseLeave={() => hover(false)}
      onContextMenu={(e) => e.preventDefault()}
    >
      <button className="body" onClick={open} title={`Show ${data.name} in its folder`}>
        <span className="badge">{icons.check}</span>
        <span className="text">
          <b>{data.name}</b>
          {data.warning ? (
            <span className="warning">{data.warning}</span>
          ) : (
            <>
              <span>{data.note}</span>
              <span className="hint">Click to show it in the folder</span>
            </>
          )}
        </span>
      </button>
      <button className="x" onClick={() => void close(data.id)} title="Dismiss" aria-label="Dismiss">
        {icons.close}
      </button>
    </div>
  );
}
