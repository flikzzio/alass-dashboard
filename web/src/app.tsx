import { useEffect } from "react";
import { Link, Redirect, Route, Switch, useLocation } from "wouter";
import { listen, loadSession, offline, session, useApi, useLive } from "./api";
import { Icon, type IconName } from "./icons";
import { Activity } from "./pages/activity";
import { LibraryForm } from "./pages/library-form";
import { LibraryPage } from "./pages/library";
import { Login } from "./pages/login";
import { OverviewPage } from "./pages/overview";
import { JobPage, QueuePage } from "./pages/queue";
import { SettingsPage } from "./pages/settings";
import { TitlePage } from "./pages/title";
import { SubtitleDrawer } from "./subtitle";
import type { Kind, Library, Queue, Task } from "./types";
import { Loading, TimeLeft, Toasts, useLibraries } from "./ui";

export function App() {
  const s = session.use();
  useEffect(() => void loadSession(), []);
  if (!s) return null;
  if (s instanceof Error) return <main className="alone"><Loading error={s} /></main>;
  return (
    <>
      {s.csrf ? <Main /> : <Login />}
      <Toasts />
    </>
  );
}

const LAST = "library";

/** The library in the address, or the one that was looked at last. */
function useCurrent(libraries: Library[] | undefined): Library | undefined {
  const [path] = useLocation();
  const inPath = Number(path.match(/^\/library\/(\d+)/)?.[1]);
  const wanted = inPath || Number(localStorage.getItem(LAST));
  useEffect(() => {
    if (inPath) localStorage.setItem(LAST, String(inPath));
  }, [inPath]);
  return libraries?.find((l) => l.id === wanted) ?? libraries?.[0];
}

function Main() {
  useEffect(listen, []);
  const { data: libraries, error } = useLibraries();
  const current = useCurrent(libraries);
  const lost = offline.use();
  if (!libraries) return error ? <main className="alone"><Loading error={error} /></main> : null;
  if (!current) {
    return (
      <main className="alone">
        <LibraryForm first />
      </main>
    );
  }
  return (
    <div className="shell">
      <a className="skip" href="#content">Skip to the content</a>
      <Side libraries={libraries} current={current} />
      <main id="content" tabIndex={-1}>
        {lost && <p className="lost" role="status">Connection lost, trying again</p>}
        <Switch>
          <Route path="/"><OverviewPage libraries={libraries} /></Route>
          <Route path="/library/:id/:kind">{(p) => <LibraryPage key={`${p.id}/${p.kind}`} library={libraries.find((l) => l.id === +p.id)} kind={p.kind as Kind} />}</Route>
          <Route path="/library/:id/:kind/:title">{(p) => <TitlePage key={`${p.id}/${p.kind}/${p.title}`} library={+p.id} kind={p.kind as Kind} id={+p.title} />}</Route>
          <Route path="/activity"><Activity libraries={libraries} /></Route>
          <Route path="/queue"><QueuePage /></Route>
          <Route path="/queue/:id">{(p) => <JobPage id={+p.id} />}</Route>
          <Route path="/settings"><SettingsPage libraries={libraries} /></Route>
          <Route path="/settings/libraries/new"><LibraryForm /></Route>
          <Route path="/settings/libraries/:id">{(p) => <LibraryForm key={p.id} library={libraries.find((l) => l.id === +p.id)} />}</Route>
          <Route><Redirect to="/" /></Route>
        </Switch>
      </main>
      <SubtitleDrawer />
    </div>
  );
}

function Side({ libraries, current }: { libraries: Library[]; current: Library }) {
  const [path, go] = useLocation();
  const { data: queue, at } = useApi<Queue>("/jobs?limit=30");
  const open = queue?.jobs.reduce((n, j) => n + j.queued + j.running, 0) ?? 0;
  const kind = path.match(/^\/library\/\d+\/(\w+)/)?.[1];
  const links: [string, IconName, string, number?][] = [
    ["/", "overview", "Overview"],
    [`/library/${current.id}/series`, "series", "Shows"],
    [`/library/${current.id}/movies`, "movies", "Movies"],
    ["/activity", "activity", "Activity"],
    ["/queue", "queue", "Queue", open],
    ["/settings", "settings", "Settings"],
  ];
  return (
    <aside className="side">
      <Link href="/" className="brand"><img src="/favicon.svg" alt="" width="26" height="26" />alass dashboard</Link>
      {libraries.length > 1 && (
        <label className="select side-library">
          <span className="sr-only">Library</span>
          <select value={current.id} onChange={(e) => go(`/library/${e.target.value}/${kind ?? "series"}`)}>
            {libraries.map((l) => <option key={l.id} value={l.id}>{l.name}</option>)}
          </select>
          <Icon name="down" size={14} />
        </label>
      )}
      <nav aria-label="Pages">
        {links.map(([href, icon, label, badge]) => {
          const here = href === "/" ? path === "/" : path.startsWith(href);
          return (
            <Link key={href} href={href} className={here ? "here" : ""} aria-current={here ? "page" : undefined}>
              <Icon name={icon} />
              <span>{label}</span>
              {!!badge && <b className="badge">{badge > 999 ? "999+" : badge}</b>}
            </Link>
          );
        })}
      </nav>
      {queue?.running.map((t) => <Working key={t.id} task={t} at={at} />)}
      {queue?.paused && <p className="side-note"><Icon name="pause" size={14} />The queue is paused</p>}
    </aside>
  );
}

function Working({ task, at }: { task: Task; at?: number }) {
  const live = useLive(task.id);
  const progress = live?.progress || task.progress || 0;
  return (
    <Link href={`/queue/${task.job}`} className="working">
      <span className="working-label">{task.label}</span>
      <span className="muted">{live?.lines.at(-1) ?? task.step ?? "Starting"}</span>
      {task.eta !== null && <span className="muted"><TimeLeft seconds={task.eta} at={at} /></span>}
      <span className="progress"><span className={progress ? "" : "progress-unknown"} style={progress ? { width: `${progress * 100}%` } : undefined} /></span>
    </Link>
  );
}
