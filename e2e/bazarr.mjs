// A stand-in for Bazarr with just enough of its API. It lists the files that are really in a folder.
import { createServer } from "node:http";
import { readdirSync, existsSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { crc32, deflateSync } from "node:zlib";

const LANGUAGES = { en: "English", de: "German", uk: "Ukrainian", fr: "French" };
const VIDEO = /\.mkv$/;

/**
 * @param {object} o
 * @param {string} o.tv     folder with shows, known to Bazarr as /tv
 * @param {string} o.movies folder with films, known to Bazarr as /movies
 * @param {(video: string, language: string) => string | Buffer | null} o.find what a search turns up
 * @param {(video: string) => number} o.delay how long a search takes, in ms
 * @param {boolean} o.queued searches wait in a queue, and after a ban only happen if the file is still missing, as in
 *   newer versions. Otherwise they are over before Bazarr answers.
 */
export function startBazarr({ tv, movies, key = "bazarr-key", port = 0, find = () => null, delay = () => 0, queued = false, wanted = ["en", "de"] }) {
  const calls = [];
  const jobs = [];
  const history = [];
  const dirs = (d) => (existsSync(d) ? readdirSync(d, { withFileTypes: true }).filter((e) => e.isDirectory()).map((e) => e.name) : []).sort();
  const real = (p) => p.replace(/^\/tv/, tv).replace(/^\/movies/, movies);
  const language = (code, flag = "") => ({ name: LANGUAGES[code] ?? code, code2: code, code3: code, hi: flag === "hi", forced: flag === "forced" });

  function subtitles(folder, video) {
    const base = video.replace(VIDEO, "");
    const files = readdirSync(real(folder)).filter((f) => f.startsWith(base + ".") && f.endsWith(".srt"));
    return files.map((f) => {
      const [code, flag] = f.slice(base.length + 1).split(".");
      return { ...language(code, flag), path: `${folder}/${f}`, file_size: 1 };
    });
  }
  const missing = (subs) => wanted.filter((l) => !subs.some((s) => s.code2 === l)).map((l) => language(l));

  function episodes() {
    return dirs(tv).flatMap((show, s) =>
      dirs(join(tv, show)).flatMap((season) =>
        readdirSync(join(tv, show, season)).filter((f) => VIDEO.test(f)).sort().map((f) => {
          const [, se, ep, title] = f.match(/S(\d+)E(\d+) - (.*?)(?: \[.*)?\.mkv$/);
          const folder = `/tv/${show}/${season}`;
          const subs = subtitles(folder, f);
          return {
            sonarrSeriesId: s + 1, sonarrEpisodeId: (s + 1) * 1000 + se * 100 + +ep, season: +se, episode: +ep, title,
            path: `${folder}/${f}`, monitored: true, audio_language: [language("en")], subtitles: subs, missing_subtitles: missing(subs),
          };
        })));
  }
  function films() {
    return dirs(movies).map((name, i) => {
      const file = readdirSync(join(movies, name)).find((f) => VIDEO.test(f));
      const subs = file ? subtitles(`/movies/${name}`, file) : [];
      return {
        radarrId: i + 1, title: name.replace(/ \(\d+\)$/, ""), year: name.match(/\((\d+)\)$/)?.[1] ?? "", path: `/movies/${name}/${file}`,
        poster: `/images/movies/MediaCover/${i + 1}/poster-500.jpg`, monitored: true, audio_language: [language("en")],
        subtitles: subs, missing_subtitles: missing(subs),
      };
    });
  }
  function shows() {
    const all = episodes();
    return dirs(tv).map((name, i) => {
      const mine = all.filter((e) => e.sonarrSeriesId === i + 1);
      return {
        sonarrSeriesId: i + 1, title: name.replace(/ \(\d+\)$/, ""), year: name.match(/\((\d+)\)$/)?.[1] ?? "", path: `/tv/${name}`,
        poster: `/images/series/MediaCover/${i + 1}/poster-250.jpg`, monitored: true,
        episodeFileCount: mine.length, episodeMissingCount: mine.reduce((n, e) => n + e.missing_subtitles.length, 0),
      };
    });
  }
  const item = (q) => q.has("episodeid") ? episodes().find((e) => e.sonarrEpisodeId === +q.get("episodeid")) : films().find((m) => m.radarrId === +q.get("radarrid"));
  function download(q) {
    const video = item(q).path;
    const text = find(video, q.get("language"));
    if (text === null) return;
    const path = video.replace(VIDEO, `.${q.get("language")}.srt`);
    rmSync(real(path), { force: true });
    writeFileSync(real(path), text);
    history.unshift({
      sonarrSeriesId: +q.get("seriesid") || undefined, sonarrEpisodeId: +q.get("episodeid") || undefined, radarrId: +q.get("radarrid") || undefined,
      subtitles_path: path, provider: "opensubtitlescom", subs_id: String(history.length + 1), action: 1, blacklisted: false,
    });
  }
  async function search(q, unlessThere) {
    const video = item(q).path;
    const work = async () => {
      if (unlessThere && existsSync(real(video.replace(VIDEO, `.${q.get("language")}.srt`)))) return;
      const ms = delay(video);
      if (ms) await new Promise((r) => setTimeout(r, ms));
      download(q);
    };
    if (!queued) return work();
    const job = { status: "pending" };
    jobs.push(job);
    setTimeout(async () => { job.status = "running"; await work(); job.status = "completed"; }, 300);
  }

  const server = createServer(async (req, res) => {
    const url = new URL(req.url, "http://bazarr");
    let body = "";
    for await (const chunk of req) body += chunk;
    const q = req.method === "POST" ? new URLSearchParams(body) : url.searchParams;
    const send = (status, data) => { res.writeHead(status, { "Content-Type": "application/json" }); res.end(data === undefined ? "" : JSON.stringify(data)); };
    if (url.pathname.startsWith("/images/")) {
      const hue = [...url.pathname].reduce((n, c) => (n * 31 + c.charCodeAt(0)) % 360, 7);
      res.writeHead(200, { "Content-Type": "image/png" });
      return res.end(poster(hue));
    }
    if (req.headers["x-api-key"] !== key) return send(401, "Unauthorized");
    calls.push(`${req.method} ${url.pathname}`);
    const only = (list, field, name) => { const ids = q.getAll(name).map(Number); return ids.length ? list.filter((x) => ids.includes(x[field])) : list; };
    switch (`${req.method} ${url.pathname}`) {
      case "GET /api/system/status": return send(200, { data: { bazarr_version: queued ? "1.6.2" : "1.5.3" } });
      case "GET /api/system/jobs": return queued ? send(200, { data: jobs }) : send(404, "not found");
      case "GET /api/series": return send(200, { data: shows(), total: 0 });
      case "GET /api/episodes": return send(200, { data: only(only(episodes(), "sonarrSeriesId", "seriesid[]"), "sonarrEpisodeId", "episodeid[]") });
      case "GET /api/movies": return send(200, { data: only(films(), "radarrId", "radarrid[]") });
      case "GET /api/episodes/history": return send(200, { data: history.filter((h) => h.sonarrEpisodeId && (!q.has("episodeid") || h.sonarrEpisodeId === +q.get("episodeid"))) });
      case "GET /api/movies/history": return send(200, { data: history.filter((h) => h.radarrId && (!q.has("radarrid") || h.radarrId === +q.get("radarrid"))) });
      case "PATCH /api/episodes/subtitles": case "PATCH /api/movies/subtitles": await search(q, false); return send(204);
      case "POST /api/episodes/blacklist": case "POST /api/movies/blacklist":
        rmSync(real(q.get("subtitles_path")));
        history.find((h) => h.subs_id === q.get("subs_id")).blacklisted = true;
        await search(q, true);
        return send(200);
      case "PATCH /api/series": case "PATCH /api/movies": return send(204);
      default: return send(404, "not found");
    }
  });
  return new Promise((ready) => server.listen(port, () => ready({ port: server.address().port, key, calls, history, download, close: () => { server.close(); server.closeAllConnections(); } })));
}

// a plain colour is enough of a poster: a 1x1 PNG
function poster(hue) {
  const channel = (n) => { const k = (n + hue / 30) % 12; return Math.round(255 * (0.36 - 0.2 * Math.max(-1, Math.min(k - 3, 9 - k, 1)))); };
  const chunk = (type, data) => {
    const body = Buffer.concat([Buffer.from(type), data]);
    const out = Buffer.alloc(body.length + 8);
    out.writeUInt32BE(data.length, 0); body.copy(out, 4); out.writeUInt32BE(crc32(body), body.length + 4);
    return out;
  };
  const head = Buffer.from([0, 0, 0, 1, 0, 0, 0, 1, 8, 2, 0, 0, 0]);
  return Buffer.concat([Buffer.from("89504e470d0a1a0a", "hex"), chunk("IHDR", head), chunk("IDAT", deflateSync(Buffer.from([0, channel(0), channel(8), channel(4)]))), chunk("IEND", Buffer.alloc(0))]);
}
