// The image name sequence: "Image A", "Image B" ... "Image Z", "Image AA" ...
// A name is used up only when a screenshot carrying it is exported. Pure logic, plus its storage.

/** A place in the sequence. The name is head + letter: "Image " + "A", or "" + "D". */
export type Offer = { head: string; letter: string };

/** `next` = what comes after the last export; `last` = when that export happened (ms since 1970). */
export type NameState = { next: Offer; last: number };

export const FIRST: Offer = { head: "Image ", letter: "A" };

export const offerText = (o: Offer) => o.head + o.letter;

/** A -> B, Z -> AA, AZ -> BA. Lower case stays lower case. */
export function nextLetter(letter: string): string {
  const lower = letter === letter.toLowerCase();
  const c = letter.toUpperCase().split("");
  let i = c.length - 1;
  while (i >= 0 && c[i] === "Z") c[i--] = "A";
  if (i < 0) c.unshift("A");
  else c[i] = String.fromCharCode(c[i].charCodeAt(0) + 1);
  const out = c.join("");
  return lower ? out.toLowerCase() : out;
}

/** The name to offer now. Starts over when more than `timeoutMs` passed since the last exported name. */
export function offerNow(state: NameState | null, now: number, timeoutMs: number): Offer {
  if (!state || now - state.last > timeoutMs) return { ...FIRST };
  return { ...state.next };
}

/** The sequence letter a name ends with, or null for an ordinary custom text. It must be the whole text
 * or follow a space. One letter always counts. Longer ones only as the sequence itself writes them
 * (the offered letters, or the same length once it is past Z), so that words like "on" do not count. */
export function sequenceTail(text: string, offered: Offer): Offer | null {
  const m = /^(.*\s)?([A-Za-z]+)$/.exec(text.trim());
  if (!m) return null;
  const head = m[1] ?? "";
  const letter = m[2];
  if (letter.length === 1) return { head, letter };
  const oneCase = letter === letter.toUpperCase() || letter === letter.toLowerCase();
  const fromSequence =
    letter.toUpperCase() === offered.letter.toUpperCase() ||
    (offered.letter.length > 1 && letter.length === offered.letter.length);
  return oneCase && fromSequence ? { head, letter } : null;
}

/** The state after a screenshot was exported with the name `text`, which started as `offered`.
 * A text ending in a sequence letter is continued from; any other text is for that screenshot only.
 * The result depends only on the arguments, so exporting one screenshot twice uses up one name. */
export function afterExport(offered: Offer, text: string, now: number): NameState {
  const from = sequenceTail(text, offered) ?? offered;
  return { next: { head: from.head, letter: nextLetter(from.letter) }, last: now };
}

/* ---------- storage: survives closing the overlay and restarting the app ---------- */

const KEY = "lsm.imageName";

export function loadNameState(): NameState | null {
  try {
    const s = JSON.parse(localStorage.getItem(KEY) ?? "null") as NameState | null;
    const valid =
      !!s &&
      Number.isFinite(s.last) &&
      typeof s.next?.head === "string" &&
      /^[A-Za-z]+$/.test(s.next.letter);
    return valid ? s : null;
  } catch {
    return null;
  }
}

export function saveNameState(s: NameState) {
  try {
    localStorage.setItem(KEY, JSON.stringify(s));
  } catch {
    /* storage unavailable: the sequence starts over next time */
  }
}
