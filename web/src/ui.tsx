import { useEffect, useRef, useState, type ReactNode } from "react";
import { Link, useLocation, useSearch } from "wouter";
import { type ApiError, send, useApi, useNow } from "./api";
import { count, language, number, STATUS, timeLeft } from "./format";
import { Icon, type IconName, StatusIcon } from "./icons";
import type { Added, JobRequest, Kind, Library, Status, Subtitle } from "./types";

// ---- small pieces ----

type ButtonProps = React.ButtonHTMLAttributes<HTMLButtonElement> & { icon?: IconName; look?: "main" | "plain" | "danger" };

export function Button({ icon, look, children, className = "", ...rest }: ButtonProps) {
  return (
    <button type="button" className={`button ${look ? `button-${look}` : ""} ${children ? "" : "button-square"} ${className}`} {...rest}>
      {icon && <Icon name={icon} size={16} />}
      {children}
    </button>
  );
}

export function Page({ title, about, actions, children }: { title: ReactNode; about?: ReactNode; actions?: ReactNode; children: ReactNode }) {
  useEffect(() => {
    if (typeof title === "string") document.title = `${title} · alass dashboard`;
  }, [title]);
  return (
    <>
      <header className="page-head">
        <div>
          <h1>{title}</h1>
          {about && <p className="muted">{about}</p>}
        </div>
        {actions && <div className="actions">{actions}</div>}
      </header>
      {children}
    </>
  );
}

export function Loading({ error }: { error?: ApiError }) {
  if (error) return <Notice kind="error">{error.message}</Notice>;
  return <p className="loading" role="status">Loading</p>;
}

export function Notice({ kind = "info", children }: { kind?: "info" | "warning" | "error"; children: ReactNode }) {
  return (
    <div className={`notice notice-${kind}`} role={kind === "error" ? "alert" : undefined}>
      <Icon name={kind === "info" ? "info" : "warning"} />
      <div>{children}</div>
    </div>
  );
}

/** Counts down from what the server said at some time. While the queue is paused, nothing gets less. */
export function TimeLeft({ seconds, at = 0, paused }: { seconds: number; at?: number; paused?: boolean }) {
  const now = useNow();
  if (paused) return `paused, ${timeLeft(seconds)}`;
  return timeLeft(seconds - Math.max(0, now - at) / 1000);
}

export function Empty({ title, children }: { title: string; children?: ReactNode }) {
  return (
    <div className="empty">
      <h2>{title}</h2>
      {children && <p className="muted">{children}</p>}
    </div>
  );
}

const ORDER: Status[] = ["synced", "in_sync", "restored", "replaced", "still_off", "failed", "skipped", "none"];

/** Shares of each status as one bar. */
export function StatusBar({ counts }: { counts: Partial<Record<Status, number>> }) {
  const shown = ORDER.filter((s) => counts[s]);
  const text = shown.map((s) => `${number(counts[s]!)} ${STATUS[s].label.toLowerCase()}`).join(", ");
  return (
    <div className="status-bar" role="img" aria-label={text || "No subtitles"} title={text}>
      {shown.map((s) => <span key={s} className={`fill-${s}`} style={{ flexGrow: counts[s] }} />)}
    </div>
  );
}

export function StatusLegend({ counts }: { counts: Partial<Record<Status, number>> }) {
  return (
    <ul className="legend">
      {ORDER.filter((s) => counts[s]).map((s) => (
        <li key={s} title={STATUS[s].about}>
          <StatusIcon status={s} />
          <b>{number(counts[s]!)}</b> {STATUS[s].label.toLowerCase()}
        </li>
      ))}
    </ul>
  );
}

export function Poster({ library, kind, title }: { library: number; kind: Kind; title: { id: number; title: string; poster: boolean } }) {
  const [broken, setBroken] = useState(false);
  if (title.poster && !broken) {
    return <img className="poster" src={`/api/libraries/${library}/${kind}/${title.id}/poster`} alt="" loading="lazy" decoding="async" onError={() => setBroken(true)} />;
  }
  return <div className="poster poster-none" aria-hidden="true">{title.title.slice(0, 1)}</div>;
}

export function Select<T extends string>({ label, value, options, onChange }: { label: string; value: T; options: [T, string][]; onChange: (v: T) => void }) {
  return (
    <label className="select">
      <span className="sr-only">{label}</span>
      <select value={value} onChange={(e) => onChange(e.target.value as T)}>
        {options.map(([v, text]) => <option key={v} value={v}>{text}</option>)}
      </select>
      <Icon name="down" size={14} />
    </label>
  );
}

export function Search({ value, onChange, placeholder }: { value: string; onChange: (v: string) => void; placeholder: string }) {
  return (
    <label className="search">
      <Icon name="search" size={16} />
      <input type="search" value={value} placeholder={placeholder} aria-label={placeholder} onChange={(e) => onChange(e.target.value)} />
    </label>
  );
}

export function Pager({ offset, total, onChange }: { offset: number; total: number; onChange: (offset: number) => void }) {
  if (total <= 50) return null;
  return (
    <nav className="pager" aria-label="Pages">
      <Button icon="back" aria-label="Previous page" disabled={!offset} onClick={() => onChange(offset - 50)} />
      <span className="muted">{number(offset + 1)}–{number(Math.min(offset + 50, total))} of {number(total)}</span>
      <Button icon="next" aria-label="Next page" disabled={offset + 50 >= total} onClick={() => onChange(offset + 50)} />
    </nav>
  );
}

// ---- state kept in the address, so that going back and sharing links work ----

export function useParam(name: string, fallback = ""): [string, (v: string) => void] {
  const [path, go] = useLocation();
  const search = useSearch();
  const value = new URLSearchParams(search).get(name) ?? fallback;
  const set = (v: string) => {
    const p = new URLSearchParams(window.location.search);
    if (v && v !== fallback) p.set(name, v);
    else p.delete(name);
    if (name !== "subtitle") p.delete("subtitle");
    if (name !== "offset" && name !== "subtitle") p.delete("offset");
    go(p.size ? `${path}?${p}` : path, { replace: name !== "subtitle" });
  };
  return [value, set];
}

/** Text that takes effect once typing pauses. */
export function useTyped(value: string, set: (v: string) => void): [string, (v: string) => void] {
  const [text, setText] = useState(value);
  const timer = useRef<ReturnType<typeof setTimeout>>(undefined);
  useEffect(() => () => clearTimeout(timer.current), []);
  return [text, (v) => {
    setText(v);
    clearTimeout(timer.current);
    timer.current = setTimeout(() => set(v), 200);
  }];
}

// ---- messages ----

type Message = { id: number; text: ReactNode; bad?: boolean };
let say: (m: Omit<Message, "id">) => void = () => {};
export const toast = (text: ReactNode, bad = false) => say({ text, bad });

export function Toasts() {
  const [messages, set] = useState<Message[]>([]);
  useEffect(() => {
    let next = 0;
    say = (m) => {
      const id = ++next;
      set((all) => [...all.slice(-2), { ...m, id }]);
      setTimeout(() => set((all) => all.filter((x) => x.id !== id)), m.bad ? 9000 : 5000);
    };
  }, []);
  return (
    <div className="toasts" role="status">
      {messages.map((m) => <div key={m.id} className={`toast ${m.bad ? "toast-bad" : ""}`}>{m.text}</div>)}
    </div>
  );
}

/** Runs an action and reports how it went. `busy` is true meanwhile. */
export function useAction(): [boolean, (work: () => Promise<unknown>, done?: ReactNode) => Promise<boolean>] {
  const [busy, setBusy] = useState(false);
  return [busy, async (work, done) => {
    setBusy(true);
    try {
      await work();
      if (done) toast(done);
      return true;
    } catch (e) {
      toast((e as Error).message, true);
      return false;
    } finally {
      setBusy(false);
    }
  }];
}

// ---- dialogs ----

export function Dialog({ title, onClose, children, side }: { title: string; onClose: () => void; children: ReactNode; side?: boolean }) {
  const ref = useRef<HTMLDialogElement>(null);
  useEffect(() => {
    const d = ref.current!;
    if (!d.open) d.showModal();
    return () => d.close();
  }, []);
  return (
    <dialog ref={ref} className={side ? "dialog drawer" : "dialog"} aria-label={title}
      onCancel={(e) => { e.preventDefault(); onClose(); }}
      onMouseDown={(e) => { if (e.target === ref.current) onClose(); }}>
      <div className="dialog-body">
        <header>
          <h2>{title}</h2>
          <Button icon="close" look="plain" aria-label="Close" onClick={onClose} />
        </header>
        {children}
      </div>
    </dialog>
  );
}

export function Confirm({ title, action, look = "danger", disabled, onYes, onClose, children }: {
  title: string;
  action: string;
  look?: "main" | "danger";
  disabled?: boolean;
  onYes: () => Promise<unknown>;
  onClose: () => void;
  children: ReactNode;
}) {
  const [busy, run] = useAction();
  return (
    <Dialog title={title} onClose={onClose}>
      {children}
      <footer>
        <Button onClick={onClose}>Cancel</Button>
        <Button look={look} disabled={busy || disabled} onClick={async () => { if (await run(onYes)) onClose(); }}>{action}</Button>
      </footer>
    </Dialog>
  );
}

export async function startJob(job: JobRequest) {
  tellAdded(await send<Added>("POST", "/jobs", job));
}

export const WHY_UNKNOWN = "Bazarr doesn't know their show or movie";

export function tellAdded({ id, jobs, busy, unknown }: Added) {
  if (id === null) return toast("That is already waiting in the queue");
  toast(
    <>
      Added to the queue. <Link href={jobs > 1 ? "/queue" : `/queue/${id}`}>Show</Link>
      {unknown > 0 && <><br />{number(unknown)} left out: {WHY_UNKNOWN}.</>}
      {busy > 0 && <><br />{number(busy)} left out: already in the queue.</>}
    </>,
  );
}

export type JobScope = Omit<JobRequest, "action" | "languages" | "only">;

const RANGES: [string, string, Status[]][] = [
  ["new", "Not synced yet", ["none"]],
  ["problems", "Still off or failed", ["still_off", "failed"]],
  ["all", "All of them", []],
];

/** Asks which subtitles of a show, season or library to work on. */
export function JobDialog({ action, scope, what, languages, counts, onClose }: {
  action: "sync" | "replace";
  scope: JobScope;
  what: string;
  languages: string[];
  counts?: Partial<Record<Status, number>>;
  onClose: () => void;
}) {
  const [chosen, setChosen] = useState<string[]>([]);
  const [range, setRange] = useState(counts && !counts.none ? "all" : "new");
  const [busy, run] = useAction();
  const only = action === "sync" ? RANGES.find((r) => r[0] === range)![2] : range === "problems" ? RANGES[1][2] : [];
  const amount = (s: Status[]) => (counts ? (s.length ? s : ORDER).reduce((n, x) => n + (counts[x] ?? 0), 0) : undefined);
  const ranges = action === "sync" ? RANGES : [RANGES[1], RANGES[2]];
  const value = ranges.some((r) => r[0] === range) ? range : "problems";
  return (
    <Dialog title={`${action === "sync" ? "Sync" : "Replace"} ${what}`} onClose={onClose}>
      {action === "replace" && (
        <p className="muted">Bazarr looks for another version of each subtitle. The current one is banned there, but stays in place until another one arrives.</p>
      )}
      <fieldset>
        <legend>Subtitles</legend>
        {ranges.map(([key, label, statuses]) => (
          <label key={key} className="choice">
            <input type="radio" name="range" checked={value === key} onChange={() => setRange(key)} />
            {label}
            {counts && <span className="muted">{number(amount(statuses)!)}</span>}
          </label>
        ))}
      </fieldset>
      {languages.length > 1 && (
        <fieldset>
          <legend>Languages</legend>
          <div className="chips">
            {languages.map((l) => (
              <label key={l} className="chip-check">
                <input type="checkbox" checked={!chosen.length || chosen.includes(l)}
                  onChange={(e) => {
                    const all = chosen.length ? chosen : languages;
                    const next = e.target.checked ? [...all, l] : all.filter((x) => x !== l);
                    setChosen(next.length === languages.length ? [] : next.length ? next : [l]);
                  }} />
                {language(l)}
              </label>
            ))}
          </div>
        </fieldset>
      )}
      <footer>
        <Button onClick={onClose}>Cancel</Button>
        <Button look="main" icon={action} disabled={busy}
          onClick={async () => {
            const statuses = action === "replace" && value === "problems" ? RANGES[1][2] : only;
            if (await run(() => startJob({ ...scope, action, languages: chosen, only: statuses }))) onClose();
          }}>
          {action === "sync" ? "Sync" : "Replace"}
        </Button>
      </footer>
    </Dialog>
  );
}

export const useLibraries = () => useApi<Library[]>("/libraries");

/** One subtitle as a small button: its language, state and flag. */
export function SubtitleChip({ subtitle, onOpen }: { subtitle: Subtitle; onOpen: (id: number) => void }) {
  const name = language(subtitle.language);
  const flag = { hi: "SDH", forced: "forced" }[subtitle.flag];
  return (
    <button type="button" className="chip" onClick={() => onOpen(subtitle.id)} title={`${name}: ${STATUS[subtitle.status].label.toLowerCase()}`}>
      <StatusIcon status={subtitle.status} />
      {name}
      {flag && <small>{flag}</small>}
      <span className="sr-only">, {STATUS[subtitle.status].label}</span>
    </button>
  );
}

export const subtitles = (n: number) => count(n, "subtitle");
