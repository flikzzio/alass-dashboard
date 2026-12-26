import type { Status } from "./types";

const PATHS = {
  overview: "M3 12a9 9 0 1 1 18 0M12 12l4-4M7 17h10",
  series: "M4 7h16v11H4zM8 3l4 4 4-4",
  movies: "M4 5h16v14H4zM8 5v14M16 5v14M4 9.5h4M4 14.5h4M16 9.5h4M16 14.5h4",
  activity: "M3 12h4l3 7 4-14 3 7h4",
  queue: "M4 6h16M4 12h16M4 18h9",
  settings: "M4 7h10M18 7h2M4 17h2M10 17h10M16 5v4M8 15v4",
  search: "M11 4a7 7 0 1 0 0 14 7 7 0 0 0 0-14M16 16l4.5 4.5",
  sync: "M4 12a8 8 0 0 1 14-5.3L20 9M20 4v5h-5M20 12a8 8 0 0 1-14 5.3L4 15M4 20v-5h5",
  replace: "M12 4v11M7.5 10.5 12 15l4.5-4.5M5 20h14",
  close: "M6 6l12 12M18 6L6 18",
  back: "M15 5l-7 7 7 7",
  next: "M9 5l7 7-7 7",
  down: "M6 9l6 6 6-6",
  grid: "M4 4h6v6H4zM14 4h6v6h-6zM4 14h6v6H4zM14 14h6v6h-6z",
  table: "M4 6h16M4 12h16M4 18h16",
  plus: "M12 5v14M5 12h14",
  pause: "M8 5v14M16 5v14",
  play: "M7 5l12 7-12 7z",
  copy: "M9 9h11v11H9zM5 15H4V4h11v1",
  trash: "M4 7h16M9 7V4h6v3M6 7l1 13h10l1-13",
  warning: "M12 4l9 16H3zM12 10v4M12 17v.1",
  info: "M12 3a9 9 0 1 0 0 18 9 9 0 0 0 0-18M12 11v5M12 8v.1",
  synced: "M5 12.5l4.5 4.5L19 7.5",
  in_sync: "M5 9.5h14M5 14.5h14",
  still_off: "M5 9.5h14M5 14.5h14M16 5L8 19",
  failed: "M7 7l10 10M17 7L7 17",
  skipped: "M6 12h12",
  restored: "M9 5L4 10l5 5M4 10h10a6 6 0 0 1 0 12",
  replaced: "M12 5v13M7 13l5 5 5-5",
  none: "M12 12v.1",
} as const;

export type IconName = keyof typeof PATHS;

export function Icon({ name, size = 18 }: { name: IconName; size?: number }) {
  return (
    <svg className="icon" width={size} height={size} viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.9" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
      <path d={PATHS[name]} />
    </svg>
  );
}

/** Colour, shape and (next to it or as a label) a word: never colour alone. */
export function StatusIcon({ status, label }: { status: Status; label?: string }) {
  return (
    <span className={`status status-${status}`} role={label ? "img" : undefined} aria-label={label} aria-hidden={label ? undefined : true}>
      <svg width="12" height="12" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth={status === "none" ? 6 : 3.4} strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
        <path d={PATHS[status]} />
      </svg>
    </span>
  );
}
