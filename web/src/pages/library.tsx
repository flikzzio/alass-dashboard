import { useMemo, useState } from "react";
import { Link, Redirect } from "wouter";
import { send, useApi } from "../api";
import { ago, count, language, number } from "../format";
import type { Kind, Library, Status, Title } from "../types";
import { Button, Empty, JobDialog, Loading, Notice, Page, Poster, Search, Select, StatusBar, useAction, useParam, useTyped } from "../ui";

const sum = (t: Title, ...s: Status[]) => s.reduce((n, x) => n + (t.counts[x] ?? 0), 0);
const problems = (t: Title) => sum(t, "still_off", "failed");

const SHOW: [string, string, (t: Title) => boolean][] = [
  ["", "Everything", () => true],
  ["problems", "Still off or failed", (t) => problems(t) > 0],
  ["new", "Not synced yet", (t) => sum(t, "none") > 0],
  ["missing", "Missing subtitles", (t) => t.missing > 0],
];

const SORT: [string, string, (a: Title, b: Title) => number][] = [
  ["", "By title", () => 0],
  ["synced", "Last synced first", (a, b) => (b.synced ?? 0) - (a.synced ?? 0)],
  ["problems", "Most problems first", (a, b) => problems(b) - problems(a)],
  ["year", "Newest first", (a, b) => (b.year ?? 0) - (a.year ?? 0)],
];

const plain = (s: string) => s.normalize("NFD").replace(/\p{M}/gu, "").toLowerCase();
const sortable = (s: string) => plain(s).replace(/^(the|a|an) /, "");

export function LibraryPage({ library, kind }: { library?: Library; kind: Kind }) {
  if (!library || (kind !== "series" && kind !== "movies")) return <Redirect to="/" />;
  return <Titles library={library} kind={kind} />;
}

function Titles({ library, kind }: { library: Library; kind: Kind }) {
  const { data, error } = useApi<Title[]>(`/libraries/${library.id}/${kind}`);
  const [q, setQ] = useParam("q");
  const [show, setShow] = useParam("show");
  const [sort, setSort] = useParam("sort");
  const [text, setText] = useTyped(q, setQ);
  const [view, setView] = useState(localStorage.getItem("view") ?? "grid");
  const [syncing, setSyncing] = useState(false);
  const [busy, run] = useAction();

  const titles = useMemo(() => {
    const words = plain(q).split(/\s+/).filter(Boolean);
    const keep = SHOW.find((s) => s[0] === show)?.[2] ?? SHOW[0][2];
    const order = SORT.find((s) => s[0] === sort)?.[2] ?? SORT[0][2];
    return (data ?? [])
      .filter((t) => keep(t) && words.every((w) => plain(`${t.title} ${t.year ?? ""}`).includes(w)))
      .map((t) => ({ t, key: sortable(t.title) }))
      .sort((a, b) => order(a.t, b.t) || a.key.localeCompare(b.key))
      .map((x) => x.t);
  }, [data, q, show, sort]);

  const counts: Partial<Record<Status, number>> = {};
  for (const t of data ?? []) for (const [s, n] of Object.entries(t.counts)) counts[s as Status] = (counts[s as Status] ?? 0) + n;
  const languages = [...new Set((data ?? []).flatMap((t) => t.languages))].sort();
  const what = kind === "series" ? "show" : "movie";
  const choose = (v: string) => {
    localStorage.setItem("view", v);
    setView(v);
  };

  return (
    <Page
      title={kind === "series" ? "Shows" : "Movies"}
      about={data && `${count(data.length, what)} in ${library.name}, read ${library.refreshing ? "just now, still going" : ago(library.refreshed)}`}
      actions={
        <>
          <Button disabled={busy || library.refreshing} onClick={() => run(() => send("POST", `/libraries/${library.id}/refresh`))}>Refresh</Button>
          <Button icon="sync" disabled={!data?.length} onClick={() => setSyncing(true)}>Sync many</Button>
        </>
      }
    >
      {library.error && (
        <Notice kind="warning">Bazarr couldn't be read: {library.error}. <Link href={`/settings/libraries/${library.id}`}>Check the library's settings</Link></Notice>
      )}
      <div className="filters">
        <Search value={text} onChange={setText} placeholder={`Search ${kind === "series" ? "shows" : "movies"}`} />
        <Select label="Show" value={show} onChange={setShow} options={SHOW.map(([v, l]) => [v, l])} />
        <Select label="Order" value={sort} onChange={setSort} options={SORT.map(([v, l]) => [v, l])} />
        <div className="toggle" role="group" aria-label="View">
          <Button icon="grid" look="plain" aria-label="Posters" aria-pressed={view === "grid"} onClick={() => choose("grid")} />
          <Button icon="table" look="plain" aria-label="Table" aria-pressed={view === "table"} onClick={() => choose("table")} />
        </div>
      </div>
      {!data ? <Loading error={error} /> : !titles.length ? (
        <Empty title={data.length ? "Nothing matches" : library.refreshing ? "Reading the library" : `No ${what}s`}>
          {data.length ? "Try other filters." : library.refreshing ? "This takes a moment the first time." : `Bazarr doesn't list any ${what}s for this library.`}
        </Empty>
      ) : view === "grid" ? (
        <ul className="grid">
          {titles.map((t) => (
            <li key={t.id}>
              <Link href={`/library/${library.id}/${kind}/${t.id}`} className="tile">
                <Poster library={library.id} kind={kind} title={t} />
                {problems(t) > 0 && <span className="tile-mark" title={`${problems(t)} still off or failed`}>{problems(t)}</span>}
                <StatusBar counts={t.counts} />
                <b>{t.title}</b>
                <span className="muted">{note(t)}</span>
              </Link>
            </li>
          ))}
        </ul>
      ) : (
        <section className="card card-table">
          <table className="table">
            <thead>
              <tr><th>Title</th><th className="wide">Languages</th><th>State</th><th className="number">Problems</th><th className="number wide">Missing</th><th className="wide">Last synced</th></tr>
            </thead>
            <tbody>
              {titles.map((t) => (
                <tr key={t.id}>
                  <td><Link href={`/library/${library.id}/${kind}/${t.id}`}>{t.title}</Link> <span className="muted">{t.year}</span></td>
                  <td className="wide muted">{t.languages.map(language).join(", ")}</td>
                  <td className="table-bar"><StatusBar counts={t.counts} /></td>
                  <td className="number">{problems(t) || ""}</td>
                  <td className="number wide">{t.missing || ""}</td>
                  <td className="wide muted">{t.synced ? ago(t.synced) : ""}</td>
                </tr>
              ))}
            </tbody>
          </table>
        </section>
      )}
      {syncing && (
        <JobDialog action="sync" what={`${number(data!.length)} ${what}s`} scope={{ library: library.id, kind }} languages={languages} counts={counts} onClose={() => setSyncing(false)} />
      )}
    </Page>
  );
}

function note(t: Title): string {
  const all = Object.values(t.counts).reduce((n, c) => n + c, 0);
  if (!all) return t.missing ? `${number(t.missing)} missing` : "No subtitle files";
  const fine = sum(t, "synced", "in_sync");
  return fine === all ? "All in sync" : `${number(fine)} of ${number(all)} in sync`;
}
