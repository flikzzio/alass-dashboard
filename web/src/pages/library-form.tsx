import { useState } from "react";
import { Link, Redirect, useLocation } from "wouter";
import { refresh, send } from "../api";
import { count } from "../format";
import { Icon } from "../icons";
import type { Library } from "../types";
import { Button, Confirm, Notice, Page, useAction } from "../ui";

interface Check {
  version: string;
  series: number;
  movies: number;
  folders: { remote: string; local: string | null }[];
}

export function LibraryForm({ library, first }: { library?: Library; first?: boolean }) {
  const [path, go] = useLocation();
  const [name, setName] = useState(library?.name ?? (first ? "Home" : ""));
  const [url, setUrl] = useState(library?.url ?? "");
  const [key, setKey] = useState("");
  const [folders, setFolders] = useState<[string, string][]>(library?.folders ?? []);
  const [sonarr, setSonarr] = useState({ url: library?.sonarr_url ?? "", api_key: "" });
  const [radarr, setRadarr] = useState({ url: library?.radarr_url ?? "", api_key: "" });
  const [check, setCheck] = useState<Check | null>(null);
  const [error, setError] = useState("");
  const [removing, setRemoving] = useState(false);
  const [busy, run] = useAction();
  if (!library && !first && !path.endsWith("/new")) return <Redirect to="/settings" />;

  const connect = () => run(async () => {
    setCheck(null);
    setError("");
    try {
      const found = await send<Check>("POST", "/libraries/check", { id: library?.id, url, api_key: key });
      setCheck(found);
      // keep what was typed in, add what is new
      setFolders((old) => {
        const known = found.folders.map((f): [string, string] => [f.remote, old.find((o) => o[0] === f.remote)?.[1] || (f.local ?? "")]);
        return [...known, ...old.filter((o) => o[0] && !known.some((k) => k[0] === o[0]))];
      });
    } catch (e) {
      setError((e as Error).message);
    }
  });
  const save = (e: React.FormEvent) => {
    e.preventDefault();
    if (!library && !check) return void connect();
    void run(async () => {
      await send(library ? "PUT" : "POST", library ? `/libraries/${library.id}` : "/libraries", { name, url, api_key: key, folders: folders.filter((f) => f[0] && f[1]), sonarr, radarr });
      refresh();
      go("/settings");
    }, library ? "Saved" : "Added. Its shows and movies are being read");
  };
  const ready = library || check;
  const empty = folders.filter((f) => f[0] && !f[1]);

  return (
    <>
      {!first && <Link href="/settings" className="back"><Icon name="back" size={16} />Settings</Link>}
      <Page
        title={first ? "Connect Bazarr" : library ? library.name : "Add a library"}
        about={first ? "The dashboard reads your shows, movies and subtitles from Bazarr." : undefined}
        actions={library && <Button icon="trash" onClick={() => setRemoving(true)}>Remove</Button>}
      >
        <form className="card form" onSubmit={save}>
          <label className="field">Name<input value={name} onChange={(e) => setName(e.target.value)} required maxLength={60} /></label>
          <label className="field">Address of Bazarr<input type="url" value={url} onChange={(e) => { setUrl(e.target.value); setCheck(null); }} required placeholder="http://bazarr:6767" /></label>
          <label className="field">
            API key
            <input type="password" autoComplete="off" value={key} onChange={(e) => { setKey(e.target.value); setCheck(null); }} required={!library} placeholder={library ? "Unchanged" : ""} />
            <small>In Bazarr under Settings, General, Security</small>
          </label>
          <div className="actions"><Button type={ready ? "button" : "submit"} look={ready ? undefined : "main"} disabled={busy || !url || (!key && !library)} onClick={ready ? connect : undefined}>{busy && !check ? "Connecting" : "Connect"}</Button></div>
          {error && <Notice kind="error">{error}</Notice>}
          {check && <Notice>Connected to Bazarr {check.version} with {count(check.series, "show")} and {count(check.movies, "movie")}.</Notice>}
          {ready && (
            <>
              <fieldset>
                <legend>Folders</legend>
                <p className="muted">Bazarr may see your media under other paths than this container. Give the folder here for each one.</p>
                {folders.map(([remote, local], i) => {
                  const set = (pair: [string, string]) => setFolders(folders.map((f, j) => (j === i ? pair : f)));
                  return (
                    <div className="folder" key={i}>
                      <input aria-label="Folder in Bazarr" placeholder="In Bazarr" value={remote} onChange={(e) => set([e.target.value, local])} />
                      <Icon name="next" size={14} />
                      <input aria-label={`Folder here for ${remote || "a new entry"}`} placeholder="Here, for example /media/tv" value={local} onChange={(e) => set([remote, e.target.value])} />
                      <Button icon="close" look="plain" aria-label="Remove this folder" onClick={() => setFolders(folders.filter((_, j) => j !== i))} />
                    </div>
                  );
                })}
                <Button icon="plus" onClick={() => setFolders([...folders, ["", ""]])}>Add a folder</Button>
                {empty.length > 0 && <Notice kind="warning">Subtitles in {empty.map((f) => f[0]).join(" and ")} can't be synced until the folder here is filled in. Check that it is mounted into the container.</Notice>}
              </fieldset>
              <details className="more">
                <summary>Posters are missing?</summary>
                <p className="muted">If Bazarr asks for a login, it doesn't hand out posters. They can come from Sonarr and Radarr instead.</p>
                {([["Sonarr", sonarr, setSonarr, library?.has_sonarr_key], ["Radarr", radarr, setRadarr, library?.has_radarr_key]] as const).map(([app, value, set, has]) => (
                  <div className="pair" key={app}>
                    <label className="field">{app} address<input type="url" value={value.url} onChange={(e) => set({ ...value, url: e.target.value })} /></label>
                    <label className="field">{app} API key<input type="password" autoComplete="off" value={value.api_key} placeholder={has ? "Unchanged" : ""} onChange={(e) => set({ ...value, api_key: e.target.value })} /></label>
                  </div>
                ))}
              </details>
              <div className="actions"><Button type="submit" look="main" disabled={busy}>{library ? "Save" : "Add library"}</Button></div>
            </>
          )}
        </form>
      </Page>
      {removing && library && (
        <Confirm title={`Remove ${library.name}?`} action="Remove" onClose={() => setRemoving(false)}
          onYes={async () => { await send("DELETE", `/libraries/${library.id}`); refresh(); go("/settings"); }}>
          <p>Its history is deleted from the dashboard and its waiting jobs are cancelled. Your subtitle files and Bazarr stay as they are.</p>
        </Confirm>
      )}
    </>
  );
}
