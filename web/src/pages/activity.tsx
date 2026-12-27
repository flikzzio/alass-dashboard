import { useEffect } from "react";
import { useApi } from "../api";
import { ago, episode, language, seconds, STATUS, when } from "../format";
import { StatusIcon } from "../icons";
import { FixProblems } from "../problems";
import type { ActivityRow, Library, Subtitle } from "../types";
import { Empty, Loading, Page, Pager, Search, Select, useParam, useTyped } from "../ui";

const FILTERS: [string, string, string][] = [
  ["", "All results", ""],
  ["problems", "Still off or failed now", "still_off,failed"],
  ["synced", "Synced", "synced"],
  ["in_sync", "Already in sync", "in_sync"],
  ["skipped", "Skipped", "skipped"],
  ["replaced", "Replaced or put back", "replaced,restored"],
];

/** A subtitle with its latest result, shown like an entry of the history. */
const current = (s: Subtitle & { message: string | null }): ActivityRow => ({
  ...s, subtitle: s.id, at: s.synced ?? 0, message: s.message ?? "", seconds: null, report: null, backup: false,
});

export function Activity({ libraries }: { libraries: Library[] }) {
  const [status, setStatus] = useParam("status");
  const [library, setLibrary] = useParam("library");
  const [q, setQ] = useParam("q");
  const [offset, setOffset] = useParam("offset", "0");
  const [text, setText] = useTyped(q, setQ);
  const query = new URLSearchParams({ status: FILTERS.find((f) => f[0] === status)?.[2] ?? "", q, offset });
  if (library) query.set("library", library);
  // an old problem may be long solved, so this one shows how things are now instead of the history
  const problems = status === "problems";
  const history = useApi<{ total: number; rows: ActivityRow[] }>(problems ? null : `/activity?${query}`);
  const now = useApi<{ total: number; rows: (Subtitle & { message: string | null })[] }>(problems ? `/subtitles?${query}` : null);
  const { error } = problems ? now : history;
  const data = problems ? now.data && { total: now.data.total, rows: now.data.rows.map(current) } : history.data;
  const gone = !!data?.total && !data.rows.length;
  useEffect(() => {
    if (gone) setOffset("0");
  });
  return (
    <Page
      title="Activity"
      about={problems ? "Subtitles that are off or failed right now. Select one to see its history." : "Everything that was done to a subtitle. Select a row to see how it went."}
      actions={problems && !!data?.total && <FixProblems library={library} q={q} />}
    >
      <div className="filters">
        <Search value={text} onChange={setText} placeholder="Search by title or file" />
        <Select label="Result" value={status} onChange={setStatus} options={FILTERS.map(([v, l]) => [v, l])} />
        {libraries.length > 1 && (
          <Select label="Library" value={library} onChange={setLibrary} options={[["", "All libraries"], ...libraries.map((l): [string, string] => [String(l.id), l.name])]} />
        )}
      </div>
      {!data ? <Loading error={error} /> : data.rows.length ? (
        <section className="card">
          <Results rows={data.rows} library={libraries.length > 1} />
          <Pager offset={+offset} total={data.total} onChange={(o) => setOffset(String(o))} />
        </section>
      ) : (
        <Empty title={problems ? "No problems" : "No results"}>
          {q || library || (status && !problems) ? "Nothing matches these filters." : problems ? "No subtitle is still off or failed." : "They appear once a subtitle has been synced."}
        </Empty>
      )}
    </Page>
  );
}

export function Results({ rows, library }: { rows: ActivityRow[]; library?: boolean }) {
  const [, open] = useParam("subtitle");
  if (!rows.length) return <p className="muted">Nothing has been synced yet.</p>;
  return (
    <ul className="rows">
      {rows.map((r) => (
        <li key={r.id}>
          <button type="button" className="row" onClick={() => open(String(r.subtitle))}>
            <StatusIcon status={r.status} label={STATUS[r.status].label} />
            <span className="row-main">
              <b>{r.title ?? r.name}</b> {episode(r.season, r.episode)} <span className="muted">{language(r.language)}{library && ` · ${r.library}`}</span>
              <span className="row-note">{r.message}</span>
            </span>
            {r.status === "synced" && r.report?.was != null && <span className="row-value" title="Typical distance from the speech before">was {seconds(r.report.was)}</span>}
            {r.at > 0 && <time className="muted" dateTime={new Date(r.at * 1000).toISOString()} title={when(r.at)}>{ago(r.at)}</time>}
          </button>
        </li>
      ))}
    </ul>
  );
}
