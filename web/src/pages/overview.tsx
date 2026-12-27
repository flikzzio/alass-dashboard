import { Link } from "wouter";
import { useApi } from "../api";
import { Days, WasOff } from "../charts";
import { number, seconds } from "../format";
import { FixProblems } from "../problems";
import type { Library, Overview } from "../types";
import { Loading, Notice, Page, StatusBar, StatusLegend } from "../ui";
import { Results } from "./activity";

const METHODS: [string, string, string][] = [
  ["transcript", "Speech transcript", "Lines matched to the words that are spoken"],
  ["reference", "Another subtitle", "Aligned with one that already fits"],
  ["offset", "Moved as a whole", "One shift for the whole file"],
  ["audio", "Part by part", "Each part moved to where speech is heard"],
];

export function OverviewPage({ libraries }: { libraries: Library[] }) {
  const { data, error } = useApi<Overview>(`/overview?offset=${new Date().getTimezoneOffset()}`);
  const broken = libraries.filter((l) => l.error);
  return (
    <Page title="Overview">
      {broken.map((l) => (
        <Notice key={l.id} kind="warning">
          <b>{l.name}</b> couldn't be read: {l.error}. <Link href={`/settings/libraries/${l.id}`}>Check its settings</Link>
        </Notice>
      ))}
      {!data ? <Loading error={error} /> : <Content data={data} />}
    </Page>
  );
}

function Content({ data }: { data: Overview }) {
  const total = Object.values(data.status).reduce((n, c) => n + c, 0);
  const fine = (data.status.synced ?? 0) + (data.status.in_sync ?? 0);
  const problems = (data.status.still_off ?? 0) + (data.status.failed ?? 0);
  const used = METHODS.filter(([key]) => data.methods[key]);
  if (!total) {
    return (
      <Notice>
        No subtitle files yet. They show up here once Bazarr has listed them; the first look at a big library takes a minute.
      </Notice>
    );
  }
  return (
    <>
      <section className="card hero">
        <p className="hero-line"><b>{number(fine)}</b> of {number(total)} subtitles are in sync</p>
        <StatusBar counts={data.status} />
        <StatusLegend counts={data.status} />
        {data.error !== null && <p className="muted">Their lines typically start {seconds(data.error)} from the speech.</p>}
        {problems > 0 && (
          <div className="actions">
            <Link href="/activity?status=problems" className="hero-link">See the {number(problems)} with problems</Link>
            <FixProblems />
          </div>
        )}
      </section>
      <div className="columns">
        <section className="card">
          <h2>Last 30 days</h2>
          <Days days={data.days} today={data.today} />
        </section>
        <section className="card">
          <h2>How far off they were</h2>
          <p className="muted">Typical distance from the speech before syncing</p>
          {data.was.length ? <WasOff was={data.was} /> : <p className="muted">Nothing has been synced yet.</p>}
        </section>
      </div>
      <section className="card">
        <header className="card-head"><h2>Latest results</h2><Link href="/activity">All results</Link></header>
        <Results rows={data.recent} />
      </section>
      {used.length > 0 && (
        <section className="card">
          <h2>How they were synced</h2>
          <dl className="facts">
            {used.map(([key, label, about]) => (
              <div key={key}><dt>{label}<small>{about}</small></dt><dd>{number(data.methods[key])}</dd></div>
            ))}
          </dl>
        </section>
      )}
    </>
  );
}
