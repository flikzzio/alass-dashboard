import { useState } from "react";
import { Link } from "wouter";
import { useApi } from "../api";
import { count, episode, flags, language } from "../format";
import { Icon } from "../icons";
import type { Entry, JobRequest, Kind, Status, TitleDetail } from "../types";
import { Button, Empty, JobDialog, type JobScope, Loading, Notice, Page, Poster, startJob, StatusBar, StatusLegend, SubtitleChip, subtitles, useAction, useParam } from "../ui";

type Missing = NonNullable<JobRequest["missing"]>;

function tally(entries: Entry[]) {
  const counts: Partial<Record<Status, number>> = {};
  for (const s of entries.flatMap((e) => e.subtitles)) counts[s.status] = (counts[s.status] ?? 0) + 1;
  return counts;
}
const languagesOf = (entries: Entry[]) => [...new Set(entries.flatMap((e) => e.subtitles.map((s) => s.language)))].sort();
const labelOf = (e: Entry) => [episode(e.season, e.episode), e.name].filter(Boolean).join(" ");
const missingOf = (entries: Entry[]): Missing =>
  entries.flatMap((e) => e.missing.map((m) => ({ episode: e.id, label: labelOf(e), language: m.code2, hi: m.hi, forced: m.forced })));

export function TitlePage({ library, kind, id }: { library: number; kind: Kind; id: number }) {
  const { data, error } = useApi<TitleDetail>(`/libraries/${library}/${kind}/${id}`);
  const [dialog, setDialog] = useState<{ action: "sync" | "replace"; scope: JobScope; what: string; entries: Entry[] } | null>(null);
  const [busy, run] = useAction();
  const back = <Link href={`/library/${library}/${kind}`} className="back"><Icon name="back" size={16} />{kind === "series" ? "Shows" : "Movies"}</Link>;
  if (!data) return <>{back}<Loading error={error} /></>;

  const { title, entries } = data;
  const counts = tally(entries), files = Object.values(counts).reduce((n, c) => n + c, 0), missing = missingOf(entries);
  const scope: JobScope = { library, kind, title: id };
  const search = (m: Missing) => run(() => startJob({ ...scope, action: "search", missing: m }));
  const seasons = [...new Set(entries.map((e) => e.season))];
  const ask = (action: "sync" | "replace", season: number | null, what: string, of: Entry[]) =>
    setDialog({ action, scope: season === null ? scope : { ...scope, season }, what, entries: of });

  return (
    <>
      {back}
      <Page
        title={title.title}
        about={[title.year, kind === "series" && count(title.files, "episode file"), subtitles(files)].filter(Boolean).join(" · ")}
        actions={
          <>
            <Button look="main" icon="sync" disabled={!files} onClick={() => ask("sync", null, title.title, entries)}>Sync</Button>
            <Button icon="replace" disabled={!files} onClick={() => ask("replace", null, title.title, entries)}>Replace</Button>
            {missing.length > 0 && <Button icon="search" disabled={busy} onClick={() => search(missing)}>Search for {missing.length} missing</Button>}
          </>
        }
      >
        {data.error && <Notice kind="warning">Bazarr couldn't be asked, so this may be out of date: {data.error}</Notice>}
        {!data.mapped && (
          <Notice kind="warning">None of the library's folders covers this {kind === "series" ? "show" : "movie"}, so its files can't be reached. <Link href={`/settings/libraries/${library}`}>Set up the folder</Link></Notice>
        )}
        <section className="card title-card">
          <Poster library={library} kind={kind} title={title} />
          <div>
            {files ? <><StatusBar counts={counts} /><StatusLegend counts={counts} /></> : <p className="muted">There are no subtitle files next to {kind === "series" ? "its episodes" : "this movie"}.</p>}
            {title.folder && <p className="path mono">{title.folder}</p>}
          </div>
        </section>
        {!entries.length && <Empty title="No files yet">Bazarr doesn't list any video files here.</Empty>}
        {kind === "movies" ? entries.map((e, i) => (
          <section key={i} className="card"><h2>Subtitles</h2><Row entry={e} plain onSearch={search} /></section>
        )) : seasons.map((season, i) => {
          const mine = entries.filter((e) => e.season === season);
          const name = season === 0 ? "Specials" : `Season ${season}`;
          return (
            <details key={season} className="card season" open={seasons.length < 3 || i === seasons.length - 1}>
              <summary>
                <Icon name="next" size={16} />
                <h2>{name}</h2>
                <span className="muted">{count(mine.length, "episode")}</span>
                <StatusBar counts={tally(mine)} />
                <Button icon="sync" disabled={!mine.some((e) => e.subtitles.length)} aria-label={`Sync ${name}`}
                  onClick={(e) => { e.preventDefault(); ask("sync", season, `${title.title}, ${name.toLowerCase()}`, mine); }}>Sync</Button>
              </summary>
              <ul className="episodes">{mine.map((e) => <li key={e.id}><Row entry={e} onSearch={search} /></li>)}</ul>
            </details>
          );
        })}
      </Page>
      {dialog && <JobDialog {...dialog} languages={languagesOf(dialog.entries)} counts={tally(dialog.entries)} onClose={() => setDialog(null)} />}
    </>
  );
}

function Row({ entry: e, plain, onSearch }: { entry: Entry; plain?: boolean; onSearch: (m: Missing) => void }) {
  const [, open] = useParam("subtitle");
  return (
    <div className="episode">
      {!plain && <span className="episode-name"><span className="muted">{e.episode ?? ""}</span>{e.name}</span>}
      <div className="chips">
        {e.subtitles.map((s) => <SubtitleChip key={s.id} subtitle={s} onOpen={(id) => open(String(id))} />)}
        {missingOf([e]).map((m) => (
          <button key={`${m.language}${m.hi}${m.forced}`} type="button" className="chip chip-missing" onClick={() => onSearch([m])}
            title={`${language(m.language)}${m.hi ? `, ${flags.hi}` : m.forced ? `, ${flags.forced}` : ""} is missing. Search for it in Bazarr`}>
            <Icon name="search" size={13} />{language(m.language)}
          </button>
        ))}
        {e.inside.length > 0 && <span className="muted inside" title="These always fit, so they are left alone">In the video: {[...new Set(e.inside)].map(language).join(", ")}</span>}
        {!e.subtitles.length && !e.missing.length && !e.inside.length && <span className="muted">No subtitles</span>}
      </div>
    </div>
  );
}
