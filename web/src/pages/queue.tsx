import { useState } from "react";
import { Link } from "wouter";
import { send, useApi, useLive } from "../api";
import { ago, count, duration, language, number, when } from "../format";
import { Icon } from "../icons";
import type { Job, Queue, Task, TaskState } from "../types";
import { Button, Empty, Loading, Notice, Page, useAction, useParam } from "../ui";

const ACTION = { sync: "Sync", replace: "Replace", search: "Search" };
const SOURCE = { manual: "", bazarr: "from Bazarr", "catch-up": "found in Bazarr's history" };
const STATE: Record<TaskState, string> = { queued: "Waiting", running: "Working", done: "Done", failed: "Failed", skipped: "Skipped", cancelled: "Cancelled" };

export function QueuePage() {
  const [limit, setLimit] = useState(30);
  const { data, error } = useApi<Queue>(`/jobs?limit=${limit}`);
  const [busy, run] = useAction();
  const open = data?.jobs.filter((j) => !j.finished) ?? [], done = data?.jobs.filter((j) => j.finished) ?? [];
  return (
    <Page
      title="Queue"
      actions={data && (
        <Button icon={data.paused ? "play" : "pause"} look={data.paused ? "main" : undefined} disabled={busy} onClick={() => run(() => send("POST", "/queue", { paused: !data.paused }))}>
          {data.paused ? "Continue" : "Pause"}
        </Button>
      )}
    >
      {data?.paused && <Notice>The queue is paused. New downloads from Bazarr wait here until it continues.</Notice>}
      {!data ? <Loading error={error} /> : !data.jobs.length ? (
        <Empty title="Nothing to do">New downloads appear here by themselves. You can also start a sync from a show or movie.</Empty>
      ) : (
        <>
          {open.length > 0 && <section className="card"><h2>In progress</h2><ul className="rows">{open.map((j) => <JobRow key={j.id} job={j} />)}</ul></section>}
          {done.length > 0 && <section className="card"><h2>Finished</h2><ul className="rows">{done.map((j) => <JobRow key={j.id} job={j} />)}</ul></section>}
          {data.jobs.length === limit && limit < 500 && <p><Button onClick={() => setLimit(Math.min(500, limit * 3))}>Show more</Button></p>}
        </>
      )}
    </Page>
  );
}

const ended = (j: Job) => j.done + j.failed + j.skipped + j.cancelled;

function outcome(j: Job): string {
  const parts = [[j.done, "done"], [j.failed, "failed"], [j.skipped, "skipped"], [j.cancelled, "cancelled"], [j.running, "working"], [j.queued, "waiting"]] as const;
  return parts.filter(([n]) => n).map(([n, l]) => (j.total === 1 ? l[0].toUpperCase() + l.slice(1) : `${number(n)} ${l}`)).join(", ");
}

function JobRow({ job: j }: { job: Job }) {
  return (
    <li>
      <Link href={`/queue/${j.id}`} className="row">
        <span className={`dot dot-${j.failed ? "failed" : !j.finished ? "running" : j.done ? "done" : "skipped"}`} aria-hidden="true" />
        <span className="row-main">
          <b>{ACTION[j.action]} {j.label}</b> <span className="muted">{[j.detail, SOURCE[j.source]].filter(Boolean).join(" · ")}</span>
          <span className="row-note">{outcome(j)}</span>
          {!j.finished && j.total > 1 && <span className="progress"><span style={{ width: `${(ended(j) / j.total) * 100}%` }} /></span>}
        </span>
        <time className="muted" title={when(j.finished ?? j.created)}>{ago(j.finished ?? j.created)}</time>
      </Link>
    </li>
  );
}

export function JobPage({ id }: { id: number }) {
  const { data, error } = useApi<{ job: Job; tasks: Task[] }>(`/jobs/${id}`);
  const [busy, run] = useAction();
  const [all, setAll] = useState(false);
  const back = <Link href="/queue" className="back"><Icon name="back" size={16} />Queue</Link>;
  if (!data) return <>{back}<Loading error={error} /></>;
  const { job: j, tasks } = data;
  // what is going on comes first, then what went wrong
  const rank: Record<TaskState, number> = { running: 0, failed: 1, queued: 2, skipped: 3, cancelled: 4, done: 3 };
  const sorted = j.finished ? tasks : [...tasks].sort((a, b) => rank[a.state] - rank[b.state] || a.id - b.id);
  const shown = all ? sorted : sorted.slice(0, 100);
  return (
    <>
      {back}
      <Page
        title={`${ACTION[j.action]} ${j.label}`}
        about={[j.detail, j.library, SOURCE[j.source], `started ${ago(j.created)}`].filter(Boolean).join(" · ")}
        actions={
          <>
            {!j.finished && <Button icon="close" disabled={busy} onClick={() => run(() => send("POST", `/jobs/${id}/cancel`), "Cancelled")}>Cancel</Button>}
            {!!j.finished && j.failed + j.cancelled > 0 && <Button icon="sync" disabled={busy} onClick={() => run(() => send("POST", `/jobs/${id}/retry`))}>Try the rest again</Button>}
          </>
        }
      >
        {j.total > 1 && (
          <section className="card">
            <p>{outcome(j)}</p>
            <span className="progress"><span style={{ width: `${(ended(j) / j.total) * 100}%` }} /></span>
          </section>
        )}
        <ul className="tasks">
          {shown.map((t) => <TaskCard key={t.id} task={t} open={tasks.length === 1} />)}
        </ul>
        {sorted.length > shown.length && <p><Button onClick={() => setAll(true)}>Show all {count(sorted.length, "file")}</Button></p>}
      </Page>
    </>
  );
}

/** What was read from the server, followed by what has arrived since. */
function join(read: string[], since: string[]): string[] {
  for (let n = Math.min(read.length, since.length); n > 0; n--) {
    if (since.slice(0, n).every((l, i) => l === read[read.length - n + i])) return [...read, ...since.slice(n)];
  }
  return [...read, ...since];
}

function TaskCard({ task: t, open: first }: { task: Task; open: boolean }) {
  const [open, setOpen] = useState(first);
  const live = useLive(t.id);
  const [, show] = useParam("subtitle");
  const [busy, run] = useAction();
  const { data: log } = useApi<string[]>(open && t.state !== "queued" ? `/tasks/${t.id}/log` : null);
  const lines = join(log ?? [], live?.lines ?? []);
  const progress = live?.progress || t.progress || 0;
  const running = t.state === "running";
  return (
    <li className="card task">
      <div className="task-head">
        <span className={`dot dot-${t.state}`} aria-hidden="true" />
        <span className="row-main">
          <b>{t.label}</b> <span className="muted">{language(t.language)}</span>
          <span className="row-note">{running ? live?.lines.at(-1) ?? t.step ?? "Starting" : t.message || STATE[t.state]}{t.ready ? `, next try ${new Date(t.ready * 1000).toLocaleTimeString(undefined, { timeStyle: "short" })}` : ""}</span>
        </span>
        <span className="muted">{STATE[t.state]}{t.started && t.finished && t.finished > t.started ? `, ${duration(t.finished - t.started)}` : ""}</span>
      </div>
      {running && <span className="progress"><span className={progress ? "" : "progress-unknown"} style={progress ? { width: `${progress * 100}%` } : undefined} /></span>}
      <div className="actions">
        {t.state !== "queued" && <Button look="plain" aria-expanded={open} onClick={() => setOpen(!open)}>{open ? "Hide the log" : "Show the log"}</Button>}
        {t.subtitle && <Button look="plain" onClick={() => show(String(t.subtitle))}>Subtitle and history</Button>}
        {(running || t.state === "queued") && !first && <Button look="plain" disabled={busy} onClick={() => run(() => send("POST", `/jobs/${t.job}/cancel?task=${t.id}`))}>Cancel</Button>}
      </div>
      {open && t.state !== "queued" && (lines.length ? <pre className="log" tabIndex={0}>{lines.join("\n")}</pre> : <p className="muted">Nothing was logged.</p>)}
    </li>
  );
}
