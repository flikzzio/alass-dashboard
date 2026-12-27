import { useEffect, useSyncExternalStore } from "react";

export class ApiError extends Error {
  constructor(readonly status: number, message: string) {
    super(message);
  }
}

export interface Session {
  login: boolean;
  csrf: string | null;
  version: string;
}

/** A value outside React that components can follow. */
function store<T>(value: T) {
  const users = new Set<() => void>();
  return {
    get: () => value,
    set(next: T) {
      value = next;
      users.forEach((u) => u());
    },
    use: () => useSyncExternalStore((u) => (users.add(u), () => users.delete(u)), () => value),
  };
}

export const session = store<Session | ApiError | null>(null);

export async function loadSession() {
  try {
    session.set(await send<Session>("GET", "/session"));
  } catch (e) {
    session.set(e as ApiError);
  }
}

export async function send<T = unknown>(method: string, path: string, body?: unknown): Promise<T> {
  const headers: Record<string, string> = {};
  const s = session.get();
  if (method !== "GET") {
    headers["Content-Type"] = typeof body === "string" ? "text/plain" : "application/json";
    if (s && !(s instanceof Error) && s.csrf) headers["X-CSRF-Token"] = s.csrf;
  }
  let res: Response;
  try {
    res = await fetch(`/api${path}`, { method, headers, body: method === "GET" ? undefined : typeof body === "string" ? body : JSON.stringify(body ?? {}) });
  } catch {
    throw new ApiError(0, "The dashboard can't be reached. Is the container running?");
  }
  const data = await res.json().catch(() => null);
  if (!res.ok) {
    // the session ran out, or the password was changed
    if (res.status === 401 && path !== "/login") void loadSession();
    throw new ApiError(res.status, data?.error ?? `The server answered ${res.status}`);
  }
  return data as T;
}

// ---- reading, with a small cache that server events keep fresh ----

interface Snapshot<T> {
  data?: T;
  error?: ApiError;
  /** When the data was read. */
  at?: number;
}

interface Item {
  snapshot: Snapshot<unknown>;
  users: Set<() => void>;
  stale: boolean;
  loading: boolean;
  used: number;
}

const cache = new Map<string, Item>();

function item(path: string): Item {
  let i = cache.get(path);
  if (!i) {
    i = { snapshot: {}, users: new Set(), stale: true, loading: false, used: 0 };
    cache.set(path, i);
    for (const [key, old] of cache) {
      if (cache.size <= 40) break;
      if (!old.users.size && key !== path) cache.delete(key);
    }
  }
  return i;
}

async function load(path: string) {
  const i = item(path);
  if (i.loading) return;
  i.loading = true;
  i.stale = false;
  try {
    i.snapshot = { data: await send("GET", path), at: Date.now() };
  } catch (e) {
    // keep showing what is there when only a refresh failed
    i.snapshot = { ...i.snapshot, error: e as ApiError };
  }
  i.loading = false;
  i.users.forEach((u) => u());
  if (i.stale && i.users.size) void load(path);
}

const nothing: Snapshot<never> = {};

export function useApi<T>(path: string | null): Snapshot<T> {
  const snapshot = useSyncExternalStore(
    (update) => {
      if (path === null) return () => {};
      const i = item(path);
      i.users.add(update);
      return () => i.users.delete(update);
    },
    () => (path === null ? nothing : item(path).snapshot),
  );
  useEffect(() => {
    if (path !== null && (item(path).stale || item(path).snapshot.error)) void load(path);
  }, [path]);
  return snapshot as Snapshot<T>;
}

/** Marks what matches as out of date and reads it again if it is on screen. */
export function refresh(match: (path: string) => boolean = () => true) {
  for (const [path, i] of cache) {
    if (!match(path)) continue;
    i.stale = true;
    if (i.users.size && !document.hidden) void load(path);
  }
}

// ---- time ----

let now = Date.now();
let ticking: ReturnType<typeof setInterval> | undefined;
const watchers = new Set<() => void>();

/** The time, brought up to date every few seconds while something on the page shows it. */
export const useNow = () => useSyncExternalStore((update) => {
  watchers.add(update);
  ticking ??= setInterval(() => {
    now = Date.now();
    watchers.forEach((w) => w());
  }, 5000);
  return () => {
    watchers.delete(update);
    if (watchers.size) return;
    clearInterval(ticking);
    ticking = undefined;
  };
}, () => now);

// ---- events ----

export interface Live {
  progress: number;
  lines: string[];
}

const live = store<ReadonlyMap<number, Live>>(new Map());
export const useLive = (task: number) => live.use().get(task);
export const offline = store(false);

const pending = new Set<string>();
let timer: ReturnType<typeof setTimeout> | undefined;

/** Many tasks can end in one second, so refreshes are collected first. */
function soon(...prefixes: string[]) {
  prefixes.forEach((p) => pending.add(p));
  timer ??= setTimeout(() => {
    const all = [...pending];
    pending.clear();
    timer = undefined;
    refresh((path) => all.some((p) => path.startsWith(p)));
  }, 800);
}

function patchLive(task: number, change: (l: Live) => Live) {
  const next = new Map(live.get());
  next.set(task, change(next.get(task) ?? { progress: 0, lines: [] }));
  live.set(next);
}

interface ServerEvent {
  type: string;
  data: { id?: number; job?: number; library?: number; task?: number; subtitle?: number; state?: string; line?: string; progress?: number };
}

function onEvent({ type, data }: ServerEvent) {
  switch (type) {
    case "log":
      return patchLive(data.task!, (l) => ({ ...l, lines: [...l.lines.slice(-200), data.line!] }));
    case "progress":
      return patchLive(data.task!, (l) => ({ ...l, progress: data.progress! }));
    case "library":
      return soon("/libraries");
    case "titles":
      return soon(`/libraries/${data.library}/`);
    case "queue":
      return soon("/jobs");
    case "job":
      return soon("/jobs", "/subtitles/", "/problems");
    case "task":
      if (data.state && data.state !== "running" && data.id !== undefined && live.get().has(data.id)) {
        const next = new Map(live.get());
        next.delete(data.id);
        live.set(next);
      }
      return data.state === "running" ? soon("/jobs") : soon("/jobs", "/tasks", "/subtitles", "/problems", "/activity", "/overview", "/libraries/");
    default:
      return refresh();
  }
}

export function listen() {
  let source: EventSource;
  let retry: ReturnType<typeof setTimeout> | undefined;
  let lost = false;
  const open = () => {
    source = new EventSource("/api/events");
    source.onmessage = (e) => onEvent(JSON.parse(e.data));
    source.onerror = () => {
      lost = true;
      offline.set(true);
      if (source.readyState !== EventSource.CLOSED) return;
      // the browser gives up after an error page, such as a proxy's while the container restarts. The refresh is there
      // to notice that a login is needed by now.
      retry = setTimeout(open, 5000);
      refresh();
    };
    source.onopen = () => {
      offline.set(false);
      if (lost) refresh();
      lost = false;
    };
  };
  open();
  const shown = () => {
    if (!document.hidden) for (const [path, i] of cache) if (i.stale && i.users.size) void load(path);
  };
  document.addEventListener("visibilitychange", shown);
  return () => {
    clearTimeout(retry);
    source.close();
    document.removeEventListener("visibilitychange", shown);
  };
}
