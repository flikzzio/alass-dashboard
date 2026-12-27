import { useRef, useState } from "react";
import { Link } from "wouter";
import { loadSession, refresh, send, session, useApi } from "../api";
import { ago, bytes, count } from "../format";
import { Icon } from "../icons";
import type { Library, Settings } from "../types";
import { Button, Confirm, Loading, Notice, Page, Select, toast, useAction } from "../ui";

export function SettingsPage({ libraries }: { libraries: Library[] }) {
  const { data, error } = useApi<Settings>("/settings");
  const s = session.get();
  const [busy, run] = useAction();
  return (
    <Page title="Settings" actions={data?.login && <Button disabled={busy} onClick={() => run(async () => { await send("POST", "/logout"); await loadSession(); })}>Sign out</Button>}>
      <section className="card">
        <header className="card-head"><h2>Libraries</h2><Link href="/settings/libraries/new" className="button"><Icon name="plus" size={16} />Add</Link></header>
        <ul className="rows">
          {libraries.map((l) => (
            <li key={l.id}>
              <Link href={`/settings/libraries/${l.id}`} className="row">
                <span className={`dot dot-${l.error ? "failed" : "done"}`} aria-hidden="true" />
                <span className="row-main"><b>{l.name}</b> <span className="muted">{l.url}</span><span className="row-note">{l.error ?? `Read ${ago(l.refreshed)}, ${count(l.folders.length, "folder")}`}</span></span>
                <Icon name="next" size={16} />
              </Link>
            </li>
          ))}
        </ul>
      </section>
      {!data ? <Loading error={error} /> : (
        <>
          <Commands libraries={libraries} token={data.token} />
          <Import libraries={libraries} />
          <section className="card">
            <h2>This container</h2>
            <p className="muted">These are set with environment variables.</p>
            <dl className="facts">
              <div><dt>Version</dt><dd>{s && !(s instanceof Error) ? s.version : ""}</dd></div>
              <div><dt>Speech model</dt><dd>{data.speech ? `${data.speech.model}, ${data.speech.ready ? "downloaded" : `${bytes(data.speech.size)} to download on first use`}` : "Off"}</dd></div>
              {data.speech && <div><dt>Threads for transcribing</dt><dd>{data.speech.threads}</dd></div>}
              <div><dt>Subtitles synced at once</dt><dd>{data.workers}</dd></div>
              <div><dt>Looks for missed downloads</dt><dd>{data.catch_up ? `Every ${data.catch_up} min` : "Off"}</dd></div>
              <div><dt>Backups are kept</dt><dd>{count(data.backup_days, "day")}</dd></div>
              <div><dt>Backups</dt><dd>{bytes(data.storage.backups)}</dd></div>
              <div><dt>Transcripts and speech maps</dt><dd>{bytes(data.storage.cache)}</dd></div>
              <div><dt>Speech models</dt><dd>{bytes(data.storage.models)}</dd></div>
              <div><dt>Posters</dt><dd>{bytes(data.storage.posters)}</dd></div>
            </dl>
          </section>
        </>
      )}
    </Page>
  );
}

const LOCAL = /^(localhost|127\.|\[::1\])/;

function Commands({ libraries, token }: { libraries: Library[]; token: string }) {
  const [address, setAddress] = useState(location.origin);
  const [asking, ask] = useState(false);
  const several = libraries.length > 1;
  const local = LOCAL.test(address.replace(/^\w+:\/\//, ""));
  return (
    <section className="card">
      <h2>Sync new downloads</h2>
      <p className="muted">{several ? "In each Bazarr open Settings, Subtitles, turn on Custom Post-Processing and paste its own command." : "In Bazarr open Settings, Subtitles, turn on Custom Post-Processing and paste this command."} Leave the score limits off.</p>
      <label className="field">Address of this dashboard, as Bazarr reaches it<input value={address} onChange={(e) => setAddress(e.target.value)} /></label>
      {local && <Notice kind="warning">Bazarr can't reach this address from its own container. Use the server's name or address in your network, or the container's name if both share a Docker network.</Notice>}
      <ul className="commands">
        {libraries.map((l) => (
          <Command key={l.id} library={l} text={`curl -sS -m 10 -H "X-Api-Key: ${token}" ${address.replace(/\/+$/, "")}/api/hooks/bazarr/${l.slug} --data-raw {{episode}} --data-raw {{subtitles}}`} />
        ))}
      </ul>
      <Button onClick={() => ask(true)}>Make a new key</Button>
      {asking && (
        <Confirm title="Make a new key?" action="Make a new key" onClose={() => ask(false)} onYes={async () => { await send("POST", "/settings/token"); refresh((p) => p === "/settings"); }}>
          <p>The current key stops working at once. {several ? "Paste the new commands into every Bazarr afterwards." : "Paste the new command into Bazarr afterwards."}</p>
        </Confirm>
      )}
    </section>
  );
}

function Command({ library, text }: { library: Library; text: string }) {
  const ref = useRef<HTMLElement>(null);

  async function copy() {
    // the clipboard API only exists on HTTPS and localhost
    getSelection()?.selectAllChildren(ref.current!);
    const done = navigator.clipboard ? await navigator.clipboard.writeText(text).then(() => true, () => false) : document.execCommand("copy");
    toast(done ? `Copied the command for ${library.name}` : "Press Ctrl+C to copy the selected command", !done);
  }

  return (
    <li>
      <div className="command-head">
        <div><h3>{library.name}</h3><span className="muted">{library.url}</span></div>
        <Button icon="copy" aria-label={`Copy the command for ${library.name}`} onClick={copy}>Copy</Button>
      </div>
      <pre className="command"><code ref={ref}>{text}</code></pre>
    </li>
  );
}

function Import({ libraries }: { libraries: Library[] }) {
  const [picked, pick] = useState(String(libraries[0].id));
  const [busy, run] = useAction();
  const file = useRef<HTMLInputElement>(null);
  const load = (f: File) => run(async () => {
    const text = await f.text();
    const r = await send<{ added: number; skipped: number }>("POST", `/libraries/${picked}/import?offset=${new Date().getTimezoneOffset()}`, text);
    toast(r.added ? `${count(r.added, "result")} added${r.skipped ? `, ${r.skipped} skipped` : ""}` : "There was nothing new in this file", !r.added && !!r.skipped);
    refresh();
  });
  return (
    <section className="card">
      <h2>History from the old version</h2>
      <p className="muted">Reads the <code>alass-pp.log</code> that the post-processing script wrote. Importing the same file twice does no harm.</p>
      <div className="actions">
        {libraries.length > 1 && <Select label="Library" value={picked} onChange={pick} options={libraries.map((l) => [String(l.id), l.name])} />}
        <Button disabled={busy} onClick={() => file.current!.click()}>{busy ? "Importing" : "Choose the log"}</Button>
        <input ref={file} type="file" accept=".log,.txt" hidden onChange={(e) => { const f = e.target.files?.[0]; e.target.value = ""; if (f) void load(f); }} />
      </div>
    </section>
  );
}
