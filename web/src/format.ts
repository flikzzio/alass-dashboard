import type { Status } from "./types";

export const number = (n: number) => n.toLocaleString();
export const count = (n: number, one: string, many = `${one}s`) => `${number(n)} ${n === 1 ? one : many}`;

/** 3.85 s, or 1 min 5 s from a minute on. */
export function seconds(s: number): string {
  const a = Math.abs(s);
  if (a < 60) return `${a < 10 ? a.toFixed(2) : a.toFixed(1)} s`;
  return `${Math.floor(a / 60)} min ${Math.round(a % 60)} s`;
}

export const shift = (s: number) => (Math.abs(s) < 0.005 ? "0 s" : `${s < 0 ? "−" : "+"}${seconds(s)}`);

/** Place in a film: 0:05:30. */
export function clock(s: number): string {
  const two = (n: number) => String(Math.floor(n)).padStart(2, "0");
  return `${Math.floor(s / 3600)}:${two((s / 60) % 60)}:${two(s % 60)}`;
}

export function duration(s: number): string {
  if (s < 60) return `${Math.max(1, Math.round(s))} s`;
  return s < 3600 ? `${Math.round(s / 60)} min` : `${Math.floor(s / 3600)} h ${Math.round((s % 3600) / 60)} min`;
}

/** Time left, as roughly as it is known. */
export function timeLeft(s: number): string {
  if (s < 10) return "almost done";
  if (s < 60) return "less than a minute left";
  const min = s < 600 ? Math.round(s / 60) : Math.round(s / 300) * 5;
  if (min < 60) return `about ${min} min left`;
  if (s > 36000) return `about ${number(Math.round(s / 3600))} h left`;
  const halves = Math.round(s / 1800);
  return `about ${Math.floor(halves / 2)} h${halves % 2 ? " 30 min" : ""} left`;
}

export function ago(at: number): string {
  const s = Date.now() / 1000 - at;
  if (s < 45) return "just now";
  if (s < 3600) return `${Math.max(1, Math.round(s / 60))} min ago`;
  if (s < 86400) return `${Math.round(s / 3600)} h ago`;
  if (s < 7 * 86400) return count(Math.round(s / 86400), "day") + " ago";
  return new Date(at * 1000).toLocaleDateString(undefined, { day: "numeric", month: "short", year: "numeric" });
}

export const when = (at: number) => new Date(at * 1000).toLocaleString(undefined, { dateStyle: "medium", timeStyle: "short" });

export function bytes(n: number): string {
  if (n < 1e6) return `${Math.ceil(n / 1e3)} KB`;
  return n < 1e9 ? `${(n / 1e6).toFixed(n < 1e7 ? 1 : 0)} MB` : `${(n / 1e9).toFixed(1)} GB`;
}

export const episode = (season: number | null, number: number | null) =>
  season === null || number === null ? "" : `S${String(season).padStart(2, "0")}E${String(number).padStart(2, "0")}`;

const names = new Intl.DisplayNames(undefined, { type: "language", fallback: "none" });
const BAZARR_CODES: Record<string, string> = { pb: "pt-BR", zt: "zh-Hant", ea: "es-419" };

export function language(code: string): string {
  try {
    return names.of(BAZARR_CODES[code] ?? code) ?? code.toUpperCase();
  } catch {
    return code.toUpperCase();
  }
}

export const flags: Record<string, string> = { hi: "for the hard of hearing", forced: "forced" };

export const STATUS: Record<Status, { label: string; about: string }> = {
  synced: { label: "Synced", about: "It was off and has been re-timed." },
  in_sync: { label: "Already in sync", about: "It was fine and wasn't touched." },
  still_off: { label: "Still off", about: "It is off, but no version was good enough to use. Try replacing it." },
  failed: { label: "Failed", about: "Something went wrong. The subtitle wasn't touched." },
  skipped: { label: "Skipped", about: "It can't be compared with the speech." },
  restored: { label: "Put back", about: "An earlier version was put back by hand." },
  replaced: { label: "Replaced", about: "Bazarr downloaded another subtitle." },
  none: { label: "Not synced yet", about: "Nobody has looked at it yet." },
};
