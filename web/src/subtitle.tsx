import { useState } from "react";
import { Link } from "wouter";
import { send, useApi } from "./api";
import { ShiftTrack } from "./charts";
import { ago, duration, episode, flags, language, number, seconds, STATUS, when } from "./format";
import { StatusIcon } from "./icons";
import type { Report, Result, Subtitle } from "./types";
import { Button, Confirm, Dialog, Loading, startJob, useAction, useParam } from "./ui";

type Detail = Subtitle & { results: Result[]; job: number | null };

/** Everything about one subtitle. Opens over any page that has ?subtitle= in its address. */
export function SubtitleDrawer() {
  const [id, open] = useParam("subtitle");
  return id ? <Drawer key={id} id={+id} onClose={() => open("")} /> : null;
}

function Drawer({ id, onClose }: { id: number; onClose: () => void }) {
  const { data: s, error } = useApi<Detail>(`/subtitles/${id}`);
  const [busy, run] = useAction();
  const [replacing, setReplacing] = useState(false);
  const title = s ? [s.title, episode(s.season, s.episode)].filter(Boolean).join(" ") || s.name : "Subtitle";
  return (
    <Dialog side title={title} onClose={onClose}>
      {!s ? <Loading error={error} /> : (
        <>
          <p className="muted">
            {s.name !== s.title && <>{s.name}<br /></>}
            {language(s.language)}{s.flag && `, ${flags[s.flag]}`} in {s.library}
          </p>
          <div className={`verdict verdict-${s.status}`}>
            <StatusIcon status={s.status} />
            <div>
              <b>{STATUS[s.status].label}</b>
              <p>{STATUS[s.status].about}</p>
            </div>
          </div>
          {!s.listed && <p className="muted">Bazarr doesn't list this file any more.</p>}
          <div className="actions">
            {s.job ? <Link href={`/queue/${s.job}`} className="button">In the queue, show</Link> : (
              <>
                <Button look="main" icon="sync" disabled={busy || !s.listed} onClick={() => run(() => startJob({ action: "sync", library: s.library_id, subtitles: [s.id] }))}>
                  {s.results.length ? "Sync again" : "Sync"}
                </Button>
                <Button icon="replace" disabled={busy || !s.listed || !s.title_id} onClick={() => setReplacing(true)}>Replace</Button>
              </>
            )}
          </div>
          {s.results.length > 0 && <h3>History</h3>}
          <ol className="history">
            {s.results.map((r, i) => <Entry key={r.id} result={r} first={i === 0} />)}
          </ol>
          <p className="path mono">{s.path}</p>
          {replacing && (
            <Confirm title="Replace this subtitle?" action="Replace" onClose={() => setReplacing(false)}
              onYes={() => startJob({ action: "replace", library: s.library_id, kind: s.kind ?? undefined, title: s.title_id ?? undefined, subtitles: [s.id] })}>
              <p>Bazarr bans the current version and looks for another one, which is then synced. The current one stays in place until another one arrives.</p>
            </Confirm>
          )}
        </>
      )}
    </Dialog>
  );
}

function Entry({ result: r, first }: { result: Result; first: boolean }) {
  const [asking, ask] = useState(false);
  return (
    <li>
      <details open={first}>
        <summary>
          <StatusIcon status={r.status} />
          <b>{STATUS[r.status].label}</b>
          <time dateTime={new Date(r.at * 1000).toISOString()} title={when(r.at)}>{ago(r.at)}</time>
        </summary>
        <p>{r.message}</p>
        {r.report && <Facts report={r.report} />}
        {r.seconds !== null && r.seconds > 0 && <p className="muted">Took {duration(r.seconds)}</p>}
        {r.backup && <Button icon="restored" onClick={() => ask(true)}>Put the earlier version back</Button>}
      </details>
      {asking && (
        <Confirm title="Put the earlier version back?" action="Put it back" onClose={() => ask(false)} onYes={() => send("POST", `/results/${r.id}/restore`)}>
          <p>The subtitle from before {when(r.at)} replaces the current one, which is kept as a backup too.</p>
        </Confirm>
      )}
    </li>
  );
}

/** A file's name, or one of the short names in the results. */
function name(reference: string | null | undefined, otherwise: string): string {
  if (!reference || reference === "external") return otherwise;
  if (reference === "track in the video" || reference === "embedded") return "the track in the video";
  return /^[a-z]{2,3}$/.test(reference) ? `the ${language(reference)} subtitle` : reference;
}

function how(r: Report): string {
  switch (r.method) {
    case "transcript":
      if (r.reference === "words") return "Each line was matched to the moment its words are spoken.";
      if (r.reference === "transcript") return "The lines were aligned with a transcript of the speech.";
      return `The lines were aligned with ${name(r.reference, "another subtitle")}, which was matched to the speech first.`;
    case "reference":
      return `Aligned with ${name(r.reference, "the English subtitle")}, which fits the speech well.`;
    case "offset":
      return "The whole subtitle was moved to where speech is heard.";
    case "audio":
      return "Each part was moved to where speech is heard.";
    default:
      return "";
  }
}

const METHOD: Record<string, string> = { original: "As it was", reference: "With the English subtitle", offset: "Moved as a whole", audio: "Part by part" };

function Facts({ report: r }: { report: Report }) {
  return (
    <>
      <ShiftTrack moves={r.moves ?? []} length={r.length} />
      {how(r) && <p>{how(r)}</p>}
      <dl className="facts">
        {r.matched && <div><dt>Lines matched</dt><dd>{number(r.matched[0])} of {number(r.matched[1])}</dd></div>}
        {r.was !== null && r.error !== null && r.method && <div><dt>{r.reference_error == null ? "Typical distance from the speech" : "Typical distance from that subtitle"}</dt><dd>{seconds(r.was)} → {seconds(r.error)}</dd></div>}
        {r.reference_error != null && <div><dt>That subtitle from the speech</dt><dd>{seconds(r.reference_error)}</dd></div>}
        {r.sections && <div><dt>Parts more than 1 s off</dt><dd>{r.sections[0]} of {r.sections[1]}</dd></div>}
        {r.speed && <div><dt>Frame rate corrected</dt><dd>{r.speed}</dd></div>}
        {!!r.audio_delay && <div><dt>The sound starts</dt><dd>{seconds(r.audio_delay)} {r.audio_delay > 0 ? "late" : "early"}</dd></div>}
      </dl>
      {!!r.tried?.length && r.tried.length > 1 && (
        <table className="tried">
          <thead><tr><th>Tried</th><th>Distance</th><th>Parts off</th></tr></thead>
          <tbody>{r.tried.map((t) => <tr key={t.method}><td>{METHOD[t.method] ?? t.method}</td><td>{seconds(t.median)}</td><td>{t.bad} of {t.sections}</td></tr>)}</tbody>
        </table>
      )}
    </>
  );
}
