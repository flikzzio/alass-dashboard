import { useState } from "react";
import { Link } from "wouter";
import { send, useApi, useLive } from "../api";
import { ago, count, duration, language, number, when } from "../format";
import { Icon } from "../icons";
import type { Job, JobDetail, Queue, Task, TaskState } from "../types";
import { Button, Empty, Loading, Notice, Page, TimeLeft, toast, useAction, useParam } from "../ui";

const ACTION = { sync: "Sync", replace: "Replace", search: "Search" };
const SOURCE = { manual: "", bazarr: "from Bazarr", "catch-up": "found in Bazarr's history" };
const STATE: Record<TaskState, string> = { queued: "Waiting", running: "Working", done: "Done", failed: "Failed", skipped: "Skipped", cancelled: "Cancelled" };

export function QueuePage() {
  const [limit, setLimit] = useState(30);
  const { data, at, error } = useApi<Queue>(`/jobs?limit=${limit}`);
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
          {open.length > 0 && <section className="card"><h2>In progress</h2><ul className="rows">{batches(open).map((b) => <Batch key={b[0].id} jobs={b} at={at} paused={data.paused} />)}</ul></section>}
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

/** Jobs that were started together, where the first of them is. */
function batches(jobs: Job[]): Job[][] {
  const all = new Map<number, Job[]>();
  for (const j of jobs) all.set(j.batch ?? j.id, [...(all.get(j.batch ?? j.id) ?? []), j]);
  return [...all.values()];
}

/** While the queue is paused, only what is running already goes on. */
function JobTime({ job: j, at, paused }: { job: Pick<Job, "eta" | "queued">; at?: number; paused: boolean }) {
  return j.eta !== null && <> · <TimeLeft seconds={j.eta} at={at} paused={paused && j.queued > 0} /></>;
}

const cancelled = (action: Job["action"]) => (action === "sync" ? "Cancelled" : "Cancelled. What has already arrived is still synced");

function Batch({ jobs, at, paused }: { jobs: Job[]; at?: number; paused: boolean }) {
  const [busy, run] = useAction();
  const rows = jobs.map((j) => <JobRow key={j.id} job={j} at={at} paused={paused} />);
  if (jobs.length === 1) return rows[0];
  const sum = (key: "total" | "queued" | "running" | "done" | "failed" | "skipped" | "cancelled" | "open") => jobs.reduce((n, j) => n + j[key], 0);
  const all: Job = {
    ...jobs[0], total: sum("total"), queued: sum("queued"), running: sum("running"), done: sum("done"), failed: sum("failed"),
    skipped: sum("skipped"), cancelled: sum("cancelled"), eta: jobs.some((j) => j.eta === null) ? null : Math.max(...jobs.map((j) => j.eta!)),
  };
  return (
    <li className="batch">
      <div className="batch-head">
        <span className="row-main">
          <b>{ACTION[all.action]} problem subtitles</b> <span className="muted">in {jobs.length} libraries</span>
          <span className="row-note">{outcome(all)}<JobTime job={all} at={at} paused={paused} /></span>
        </span>
        {sum("open") > 0 && (
          <Button icon="close" disabled={busy} onClick={() => run(() => send("POST", `/jobs/${all.id}/cancel?batch=true`), cancelled(all.action))}>Cancel all</Button>
        )}
      </div>
      <ul>{rows}</ul>
    </li>
  );
}

function JobRow({ job: j, at, paused = false }: { job: Job; at?: number; paused?: boolean }) {
  return (
    <li>
      <Link href={`/queue/${j.id}`} className="row">
        <span className={`dot dot-${j.failed ? "failed" : !j.finished ? "running" : j.done ? "done" : "skipped"}`} aria-hidden="true" />
        <span className="row-main">
          <b>{ACTION[j.action]} {j.label}</b> <span className="muted">{[j.detail, SOURCE[j.source]].filter(Boolean).join(" · ")}</span>
          <span className="row-note">{outcome(j)}<JobTime job={j} at={at} paused={paused} /></span>
          {!j.finished && j.total > 1 && <span className="progress"><span style={{ width: `${(ended(j) / j.total) * 100}%` }} /></span>}
        </span>
        <time className="muted" title={when(j.finished ?? j.created)}>{ago(j.finished ?? j.created)}</time>
      </Link>
    </li>
  );
}

export function JobPage({ id }: { id: number }) {
  const { data, at, error } = useApi<JobDetail>(`/jobs/${id}`);
  const [busy, run] = useAction();
  const [all, setAll] = useState(false);
  const back = <Link href="/queue" className="back"><Icon name="back" size={16} />Queue</Link>;
  if (!data) return <>{back}<Loading error={error} /></>;
  const { job: j, tasks, together, paused } = data;
  const again = async () => {
    const { tasks: n } = await send<{ tasks: number }>("POST", `/jobs/${id}/retry`);
    if (!n) toast("These subtitles are in the queue already");
  };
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
            {j.open > 0 && <Button icon="close" disabled={busy} onClick={() => run(() => send("POST", `/jobs/${id}/cancel`), cancelled(j.action))}>Cancel</Button>}
            {together > 1 && <Button icon="close" disabled={busy} onClick={() => run(() => send("POST", `/jobs/${id}/cancel?batch=true`), cancelled(j.action))}>Cancel all {together} libraries</Button>}
            {!!j.finished && j.failed + j.cancelled > 0 && <Button icon="sync" disabled={busy} onClick={() => run(again)}>Try the rest again</Button>}
          </>
        }
      >
        {j.total > 1 && (
          <section className="card">
            <p>{outcome(j)}<JobTime job={j} at={at} paused={paused} /></p>
            <span className="progress"><span style={{ width: `${(ended(j) / j.total) * 100}%` }} /></span>
          </section>
        )}
        <ul className="tasks">
          {shown.map((t) => <TaskCard key={t.id} task={t} at={at} open={tasks.length === 1} />)}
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

function TaskCard({ task: t, at, open: first }: { task: Task; at?: number; open: boolean }) {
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
          <span className="row-note">{running ? live?.lines.at(-1) ?? t.step ?? "Starting" : t.message || STATE[t.state]}{t.ready ? `, next try ${new Date(t.ready * 1000).toLocaleTimeString(undefined, { timeStyle: "short" })}` : ""}{running && t.eta !== null && <> · <TimeLeft seconds={t.eta} at={at} /></>}</span>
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
