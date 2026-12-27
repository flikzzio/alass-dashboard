export type Kind = "series" | "movies";
export type Status = "synced" | "in_sync" | "still_off" | "failed" | "skipped" | "restored" | "replaced" | "none";
export type TaskState = "queued" | "running" | "done" | "failed" | "skipped" | "cancelled";

export interface Library {
  id: number;
  name: string;
  slug: string;
  url: string;
  folders: [string, string][];
  sonarr_url: string;
  radarr_url: string;
  has_sonarr_key: boolean;
  has_radarr_key: boolean;
  refreshed: number;
  refreshing: boolean;
  error: string | null;
}

export interface Title {
  id: number;
  title: string;
  year: number | null;
  files: number;
  missing: number;
  poster: boolean;
  counts: Partial<Record<Status, number>>;
  synced: number | null;
  languages: string[];
}

export interface Subtitle {
  id: number;
  library_id: number;
  library: string;
  kind: Kind | null;
  title_id: number | null;
  title: string | null;
  season: number | null;
  episode: number | null;
  name: string;
  file: string;
  path: string;
  language: string;
  flag: string;
  listed: boolean;
  status: Status;
  method: string | null;
  error: number | null;
  was: number | null;
  synced: number | null;
}

export interface Report {
  method: string | null;
  error: number | null;
  was: number | null;
  matched?: [number, number] | null;
  sections?: [number, number] | null;
  reference?: string | null;
  /** Set when `error` is the distance from that reference: how far it is from the speech itself. */
  reference_error?: number | null;
  speed?: string | null;
  audio_delay?: number;
  length?: number;
  moves: [number | null, number][];
  tried?: { method: string; bad: number; sections: number; median: number }[];
}

export interface Result {
  id: number;
  at: number;
  status: Status;
  seconds: number | null;
  message: string;
  report: Report | null;
  backup: boolean;
}

export interface ActivityRow extends Result {
  subtitle: number;
  library_id: number;
  library: string;
  kind: Kind | null;
  title_id: number | null;
  title: string | null;
  name: string;
  season: number | null;
  episode: number | null;
  language: string;
  flag: string;
}

export interface Language {
  name: string;
  code2: string;
  hi: boolean;
  forced: boolean;
}

export interface Entry {
  id: number | null;
  season: number | null;
  episode: number | null;
  name: string;
  missing: Language[];
  inside: string[];
  subtitles: Subtitle[];
}

export interface TitleDetail {
  title: { id: number; kind: Kind; title: string; year: number | null; folder: string | null; poster: boolean; files: number; missing: number };
  entries: Entry[];
  error: string | null;
  mapped: boolean;
}

export interface Job {
  id: number;
  library: string;
  action: "sync" | "replace" | "search";
  source: "manual" | "bazarr" | "catch-up";
  label: string;
  detail: string;
  created: number;
  finished: number | null;
  total: number;
  queued: number;
  running: number;
  done: number;
  failed: number;
  skipped: number;
  cancelled: number;
  /** Tasks that cancelling the job stops. The sync of a subtitle that was just replaced isn't one of them. */
  open: number;
  /** The first of the jobs that were started together with this one. */
  batch: number | null;
  /** Seconds left, if that can be told. */
  eta: number | null;
}

export interface Task {
  id: number;
  job: number;
  subtitle: number | null;
  action: "sync" | "replace" | "search";
  label: string;
  language: string;
  state: TaskState;
  ready: number | null;
  started: number | null;
  finished: number | null;
  message: string;
  progress?: number;
  step?: string | null;
  eta: number | null;
}

export interface Queue {
  jobs: Job[];
  running: Task[];
  /** Waiting and running tasks of all jobs, also of those that aren't in the list. */
  open: number;
  paused: boolean;
}

export interface JobDetail {
  job: Job;
  /** What is going on comes first, then what went wrong. In a finished job they are in the order they were started. */
  tasks: Task[];
  /** Unfinished jobs that were started together, this one included. */
  together: number;
  paused: boolean;
}

/** How many subtitles were queued, and why others were left out. */
export interface Added {
  id: number | null;
  jobs: number;
  added: number;
  busy: number;
  unknown: number;
}

/** The subtitles of a library that have a problem now. */
export interface Problems {
  id: number;
  name: string;
  total: number;
  /** Something is waiting or running for them. */
  busy: number;
  /** Bazarr doesn't know what they belong to, so they can't be replaced. */
  unknown: number;
  both: number;
}

export interface Overview {
  status: Partial<Record<Status, number>>;
  methods: Record<string, number>;
  was: [number, number][];
  /** Days since 1970 of the last entry in `days`. */
  today: number;
  /** Synced, already in sync, problems. */
  days: [number, number, number][];
  error: number | null;
  recent: ActivityRow[];
}

export interface Settings {
  token: string;
  login: boolean;
  speech: { model: string; threads: number; beam: number; size: number; ready: boolean } | null;
  workers: number;
  catch_up: number | null;
  backup_days: number;
  storage: Record<"cache" | "backups" | "models" | "posters", number>;
}

export interface JobRequest {
  action: "sync" | "replace" | "search";
  library: number;
  kind?: Kind;
  title?: number;
  season?: number;
  subtitles?: number[];
  languages?: string[];
  only?: Status[];
  missing?: { episode: number | null; label: string; language: string; hi: boolean; forced: boolean }[];
}
