// Settings of the experimental screenshot features. Stored with the other settings (config.json).
import { invoke } from "@tauri-apps/api/core";

export type Experimental = {
  /** "Correct" / "Wrong" labels */
  verdict: boolean;
  /** image name labels */
  names: boolean;
  /** the image names start over this long after the last exported one */
  resetSecs: number;
};

export const EXPERIMENTAL_OFF: Experimental = { verdict: false, names: false, resetSecs: 60 };

export const RESET_CHOICES = [
  { value: 30, label: "30 s" },
  { value: 60, label: "1 min" },
  { value: 300, label: "5 min" },
  { value: 900, label: "15 min" },
  { value: 3600, label: "1 hour" },
];

/** Never fails: if the settings cannot be read, the features stay off. */
export const loadExperimental = (): Promise<Experimental> =>
  invoke<Experimental | null>("get_experimental")
    .then((v) => v ?? EXPERIMENTAL_OFF)
    .catch(() => EXPERIMENTAL_OFF);
