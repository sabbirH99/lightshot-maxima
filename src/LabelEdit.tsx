import { useEffect, useLayoutEffect, useRef } from "react";
import { LabelType, NOTE_MAX } from "./annotate";

/** A label while its words are being typed, laid over the place where it is drawn.
 * Its keys stay inside it, so no overlay shortcut fires while typing. */
export default function LabelEdit(props: {
  type: LabelType;
  value: string;
  /** shown while the box is empty: what an empty label becomes */
  word: string;
  left: number;
  top: number;
  width: number;
  /** CSS px per unit of the sizes in LABEL */
  unit: number;
  onChange: (text: string) => void;
  /** `key`: the key that ended the edit, if a key did */
  onDone: (keep: boolean, key?: string) => void;
}) {
  const input = useRef<HTMLInputElement>(null);

  useEffect(() => {
    input.current?.focus();
    input.current?.select();
  }, []);

  // the box grows with the words, so they never need to scroll sideways
  useLayoutEffect(() => {
    if (input.current) input.current.scrollLeft = 0;
  }, [props.value, props.width]);

  const onKeyDown = (e: React.KeyboardEvent) => {
    e.stopPropagation();
    if (e.key === "Alt") e.preventDefault();
    if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "s") e.preventDefault(); // no "save page"
    if (e.key === "Tab") e.preventDefault(); // focus stays here, away from the toolbar buttons
    if (e.nativeEvent.isComposing) return;
    if (e.key === "Enter" || e.key === "Escape") {
      e.preventDefault();
      props.onDone(e.key === "Enter", e.key);
    }
  };

  return (
    <div
      className={`label-edit ${props.type}`}
      style={{ left: props.left, top: props.top, width: props.width, "--u": `${props.unit}px` } as React.CSSProperties}
      onMouseDown={(e) => {
        if (e.target !== input.current) e.preventDefault(); // the icon and padding keep the focus
      }}
    >
      {props.type !== "name" && (
        // the same paths as the drawn label (drawLabel in annotate.ts)
        <svg className="ico" viewBox="0 0 14 14" aria-hidden="true">
          <path d={props.type === "correct" ? "M2 7.5 5.5 11 12 3.5" : "M3 3l8 8M11 3l-8 8"} />
        </svg>
      )}
      <input
        ref={input}
        value={props.value}
        placeholder={props.word}
        maxLength={NOTE_MAX}
        spellCheck={false}
        autoComplete="off"
        aria-label="Label text"
        onChange={(e) => props.onChange(e.target.value)}
        onKeyDown={onKeyDown}
        onBlur={() => props.onDone(true)}
      />
    </div>
  );
}
