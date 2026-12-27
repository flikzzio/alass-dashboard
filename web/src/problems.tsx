import { useState } from "react";
import { send, useApi } from "./api";
import { number } from "./format";
import type { Added, Problems } from "./types";
import { Button, Confirm, Dialog, Loading, subtitles, tellAdded, WHY_UNKNOWN } from "./ui";

type Action = "sync" | "replace";

/** Buttons that sync or replace everything that has a problem now, within the filters of the page. */
export function FixProblems({ library = "", q = "" }: { library?: string; q?: string }) {
  const [action, ask] = useState<Action>();
  return (
    <>
      <Button icon="sync" onClick={() => ask("sync")}>Sync again</Button>
      <Button icon="replace" onClick={() => ask("replace")}>Replace all</Button>
      {action && <Fix action={action} library={library} q={q} onClose={() => ask(undefined)} />}
    </>
  );
}

function Fix({ action, library, q, onClose }: { action: Action; library: string; q: string; onClose: () => void }) {
  const query = new URLSearchParams({ q });
  if (library) query.set("library", library);
  const { data, error } = useApi<Problems[]>(`/problems?${query}`);
  const sync = action === "sync";
  if (!data) return <Dialog title={sync ? "Sync again" : "Replace all"} onClose={onClose}><Loading error={error} /></Dialog>;

  const amount = (p: Problems) => (sync ? p.total - p.busy : p.total - p.busy - p.unknown + p.both);
  const sum = (of: (p: Problems) => number) => data.reduce((n, p) => n + of(p), 0);
  const n = sum(amount), unknown = sync ? 0 : sum((p) => p.unknown), busy = sum((p) => p.busy - (sync ? 0 : p.both));
  const affected = data.filter((p) => amount(p) > 0);
  return (
    <Confirm
      title={sync ? `Sync ${subtitles(n)} again?` : `Replace ${subtitles(n)}?`}
      action={n ? `${sync ? "Sync" : "Replace"} ${number(n)}` : sync ? "Sync" : "Replace"}
      look={sync ? "main" : "danger"}
      disabled={!n}
      onClose={onClose}
      onYes={async () => tellAdded(await send<Added>("POST", "/problems", { action, q, library: library ? +library : undefined }))}
    >
      {sync
        ? <p>Each one is compared with the speech again. It only changes if a better fit is found, and you can undo that.</p>
        : <p>Bazarr bans each current version and looks for another one, which is then synced. The old one stays until a new one arrives.</p>}
      {affected.length > 1 && (
        <dl className="facts">
          {affected.map((p) => <div key={p.id}><dt>{p.name}</dt><dd>{number(amount(p))}</dd></div>)}
        </dl>
      )}
      {(library || q) && <p className="muted">Only those that match your filters.</p>}
      {unknown > 0 && <p className="muted">{number(unknown)} left out: {WHY_UNKNOWN}.</p>}
      {busy > 0 && <p className="muted">{number(busy)} left out: already in the queue.</p>}
      {!sync && n > 0 && <p className="muted">Not sure? Try Sync again first.</p>}
    </Confirm>
  );
}
