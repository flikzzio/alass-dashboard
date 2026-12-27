// Runs against a real server, normally the container (see .github/workflows/build.yml):
//   URL        where the server listens
//   MEDIA      the folder that the server sees as MEDIA_IN (default /media)
//   BAZARR     how the server reaches this machine (default http://127.0.0.1:6767)
//   CONTAINER  the container's name, for the tests that look at it from outside
import { test, before, after } from "node:test";
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { request } from "node:http";
import { copyFileSync, existsSync, mkdirSync, readFileSync, readdirSync, rmSync, statSync, utimesSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { startBazarr } from "./bazarr.mjs";

const URL_ = process.env.URL ?? "http://127.0.0.1:8899";
const MEDIA = process.env.MEDIA;
const MEDIA_IN = process.env.MEDIA_IN ?? "/media";
const BAZARR = process.env.BAZARR ?? "http://127.0.0.1:6767";
const CONTAINER = process.env.CONTAINER;
const here = import.meta.dirname;
const golden = (name) => readFileSync(join(here, "../server/tests/golden", name));

const tv = join(MEDIA, "TV Shows", "1080p"), movies = join(MEDIA, "Films");
const season = join(tv, "Tears & Steel (2012)", "Season 01");
const film = join(movies, "Tears of Steel (2012)");
const DELAY = 0.834; // the film's sound starts this much late

const starts = (srt) => [...srt.toString("utf8").matchAll(/(\d+):(\d+):(\d+),(\d+) -->/g)].map((m) => +m[1] * 3600 + +m[2] * 60 + +m[3] + m[4] / 1000);
const truth = starts(golden("en.plain.srt")).map((t) => t + DELAY);
/** Typical and nearly worst distance of the lines from where they belong. */
function off(path) {
  const d = starts(readFileSync(path)).map((t, i) => Math.abs(t - truth[i])).sort((a, b) => a - b);
  assert.equal(d.length, truth.length, "no line may be lost");
  return { median: d[d.length >> 1], most: d[Math.floor(d.length * 0.85)] };
}

let cookie = "", csrf = "", token = "", library, bazarr;
let found = null; // what the next search in Bazarr turns up
let delay = () => 0; // how long it takes
let loft; // a second library, with a newer Bazarr that never finds anything

async function call(method, path, body, headers = {}) {
  const res = await fetch(`${URL_}/api${path}`, {
    method,
    headers: { cookie, ...(method === "GET" ? {} : { "x-csrf-token": csrf, "content-type": "application/json" }), ...headers },
    body: body === undefined ? undefined : typeof body === "string" ? body : JSON.stringify(body),
  });
  return { status: res.status, headers: res.headers, data: await res.json().catch(() => null) };
}
async function ok(method, path, body) {
  const r = await call(method, path, body);
  assert.ok(r.status < 300, `${method} ${path}: ${r.status} ${JSON.stringify(r.data)}`);
  return r.data;
}
/** What Bazarr's post-processing command does. */
async function hook(video, subtitle, key = token, slug = "/home") {
  const res = await fetch(`${URL_}/api/hooks/bazarr${slug}`, {
    method: "POST", headers: { "x-api-key": key, "content-type": "application/x-www-form-urlencoded" }, body: `${video}&${subtitle}`,
  });
  return { status: res.status, text: await res.text() };
}
async function until(what, check, seconds = 120) {
  const end = Date.now() + seconds * 1000;
  for (;;) {
    const got = await check();
    if (got) return got;
    if (Date.now() > end) throw new Error(`timed out waiting for ${what}`);
    await new Promise((r) => setTimeout(r, 300));
  }
}
const jobDone = (id) => until(`job ${id}`, async () => { const j = await ok("GET", `/jobs/${id}`); return j.job.finished && j; });
async function connect() {
  const res = await fetch(`${URL_}/api/session`);
  cookie = res.headers.get("set-cookie").split(";")[0];
  csrf = (await res.json()).csrf;
}
async function subtitle(path) {
  const { rows } = await ok("GET", `/subtitles?library=${library}&q=${encodeURIComponent(path)}`);
  assert.equal(rows.length, 1, `${path} is listed once`);
  return ok("GET", `/subtitles/${rows[0].id}`);
}
function video(folder, name) {
  mkdirSync(folder, { recursive: true });
  const to = join(folder, name);
  copyFileSync(join(here, "media/film.mkv"), to);
  utimesSync(to, new Date(Date.now() - 864e5), new Date(Date.now() - 864e5));
}
const docker = (...args) => execFileSync("docker", args, { encoding: "utf8" });

before(async () => {
  for (const e of [1, 2, 3]) video(season, `Tears & Steel - S01E0${e} - Part ${e} [WEBDL-1080p].mkv`);
  video(film, "Tears of Steel (2012).mkv");
  writeFileSync(join(season, "Tears & Steel - S01E01 - Part 1 [WEBDL-1080p].en.srt"), golden("en.late.srt"));
  writeFileSync(join(season, "Tears & Steel - S01E02 - Part 2 [WEBDL-1080p].de.srt"), golden("de.early.srt"));
  writeFileSync(join(film, "Tears of Steel (2012).en.srt"), golden("en.cut.srt"));
  bazarr = await startBazarr({ tv, movies, port: +new URL(BAZARR).port, find: () => found, delay: (v) => delay(v) });
  await until("the server", () => fetch(`${URL_}/healthz`).then((r) => r.ok, () => false), 60);
  await connect();
});
after(() => { bazarr?.close(); loft?.close(); });

test("strangers are kept out", async () => {
  const bare = async (path, init) => { const r = await fetch(`${URL_}/api${path}`, init); await r.text(); return r.status; };
  assert.equal(await bare("/settings"), 401);
  assert.equal(await bare("/jobs", { method: "POST", headers: { cookie, "content-type": "application/json" }, body: "{}" }), 403, "no CSRF token");
  assert.equal((await call("POST", "/queue", { paused: true }, { origin: "http://evil.example" })).status, 403, "another origin");
  assert.equal((await call("POST", "/queue", { paused: true }, { "x-csrf-token": "0".repeat(64) })).status, 403, "wrong CSRF token");
  assert.equal((await call("POST", "/queue", "paused=true", { "content-type": "text/plain" })).status, 415, "not JSON");
  const { hostname, port } = new URL(URL_);
  const rebound = await new Promise((r) => request({ hostname, port, path: "/api/session", headers: { host: "evil.example" } }, (res) => { res.resume(); r(res.statusCode); }).end());
  assert.equal(rebound, 421, "a public name pointed at this server");
});

test("the page is served", async () => {
  for (const path of ["/", "/activity", "/library/1/series/2"]) {
    const res = await fetch(URL_ + path);
    assert.equal(res.status, 200, path);
    assert.match(await res.text(), /<div id="root">/);
    assert.match(res.headers.get("content-security-policy"), /default-src 'self'/);
  }
});

test("a library is set up", async () => {
  const wrong = await call("POST", "/libraries/check", { url: BAZARR, api_key: "nope" });
  assert.match(wrong.data.error, /refused the API key/);
  const check = await ok("POST", "/libraries/check", { url: BAZARR, api_key: bazarr.key });
  assert.deepEqual([check.version, check.series, check.movies], ["1.5.3", 1, 1]);
  if (MEDIA_IN === "/media") {
    assert.deepEqual(check.folders, [{ remote: "/tv", local: "/media/TV Shows/1080p" }, { remote: "/movies", local: "/media/Films" }]);
  }
  const folders = [["/tv", `${MEDIA_IN}/TV Shows/1080p`], ["/movies", `${MEDIA_IN}/Films`]];
  library = (await ok("POST", "/libraries", { name: "Home", url: BAZARR, api_key: bazarr.key, folders })).id;
  const [view] = await until("the first refresh", async () => { const l = await ok("GET", "/libraries"); return l[0].refreshed && !l[0].refreshing && l; });
  assert.equal(view.error, null);
  assert.ok(!JSON.stringify(view).includes(bazarr.key), "keys stay on the server");
  const [show] = await ok("GET", `/libraries/${library}/series`);
  assert.deepEqual([show.title, show.year, show.files, show.counts.none], ["Tears & Steel", 2012, 3, 2]);
  const poster = await fetch(`${URL_}/api/libraries/${library}/series/1/poster`, { headers: { cookie } });
  assert.equal(poster.headers.get("content-type"), "image/png");
  assert.ok((await poster.arrayBuffer()).byteLength > 50);
  token = (await ok("GET", "/settings")).token;
  assert.match(token, /^[0-9a-f]{64}$/);
});

const E1 = "/tv/Tears & Steel (2012)/Season 01/Tears & Steel - S01E01 - Part 1 [WEBDL-1080p]";
const E1_FILE = join(season, "Tears & Steel - S01E01 - Part 1 [WEBDL-1080p].en.srt");

test("the webhook needs its key and a known folder", async () => {
  assert.equal((await hook(`${E1}.mkv`, `${E1}.en.srt`, "")).status, 401);
  assert.equal((await hook(`${E1}.mkv`, `${E1}.en.srt`, "wrong")).status, 401);
  assert.equal((await hook(`${E1}.mkv`, `${E1}.en.srt`, token, "/nowhere")).status, 404);
  assert.equal((await hook("/tv/../etc/a.mkv", "/tv/../etc/a.srt")).status, 422);
  assert.equal((await hook("/other/a.mkv", "/other/a.srt")).status, 422);
  assert.equal((await hook("{{episode}}", "{{subtitles}}")).status, 400);
  assert.equal((await ok("GET", "/jobs")).jobs.length, 0);
});

test("a download is synced from the transcript", async () => {
  const mode = statSync(E1_FILE).mode;
  const got = await hook(`${E1}.mkv`, `${E1}.en.srt`);
  assert.equal(got.status, 202, got.text);
  const { job, tasks } = await jobDone(+got.text.match(/job (\d+)/)[1]);
  assert.deepEqual([job.source, job.label, job.detail, tasks[0].state], ["bazarr", "Tears & Steel", "S01E01", "done"], tasks[0].message);
  const { median, most } = off(E1_FILE);
  assert.ok(median < 0.35 && most < 0.5, `off by ${median} s, mostly under ${most} s`);
  assert.equal(statSync(E1_FILE).mode, mode);
  assert.deepEqual(readdirSync(season).filter((f) => f.startsWith(".")), [], "no temporary files stay behind");
  const s = await subtitle("S01E01");
  assert.deepEqual([s.status, s.method, s.results.length, s.results[0].backup], ["synced", "transcript", 1, true]);
  assert.ok(Math.abs(s.results[0].report.audio_delay - DELAY) < 0.01);
  assert.ok((await ok("GET", `/tasks/${tasks[0].id}/log`)).some((l) => l.startsWith("Transcript: ")));
});

test("a subtitle that is in sync is left alone", async () => {
  const before = statSync(E1_FILE).mtimeMs, s = await subtitle("S01E01");
  const { id } = await ok("POST", "/jobs", { action: "sync", library, kind: "series", title: 1, subtitles: [s.id] });
  assert.match((await jobDone(id)).tasks[0].message, /^Already in sync/);
  assert.equal(statSync(E1_FILE).mtimeMs, before);
});

test("another language is aligned with a reference, and the backup can be put back", async () => {
  const file = join(season, "Tears & Steel - S01E02 - Part 2 [WEBDL-1080p].de.srt");
  const { id } = await ok("POST", "/jobs", { action: "sync", library, kind: "series", title: 1, season: 1, languages: ["de"] });
  const { job, tasks } = await jobDone(id);
  assert.deepEqual([job.total, tasks[0].state], [1, "done"], tasks[0].message);
  const { median, most } = off(file);
  assert.ok(median < 0.35 && most < 0.6, `off by ${median} s, mostly under ${most} s`);
  const s = await subtitle("S01E02");
  assert.equal(s.results[0].report.reference, "track in the video");
  await ok("POST", `/results/${s.results[0].id}/restore`);
  assert.deepEqual(readFileSync(file), golden("de.early.srt"));
  assert.equal((await subtitle("S01E02")).status, "restored");
});

test("text in an old encoding survives", async () => {
  const file = join(season, "Tears & Steel - S01E03 - Part 3 [WEBDL-1080p].fr.srt");
  const line = "Où est le café, señor ? Déjà vu à la fenêtre, très bientôt.\n\nEncore là !";
  const text = golden("en.late.srt").toString("utf8").replace(/\n[^\n]+\n\n(\d+)\n/g, (m, n) => (n % 3 ? m : `\n${line}\n\n${n}\n`));
  writeFileSync(file, Buffer.from(text, "latin1"));
  const v = "/tv/Tears & Steel (2012)/Season 01/Tears & Steel - S01E03 - Part 3 [WEBDL-1080p]";
  const got = await hook(`${v}.mkv`, `${v}.fr.srt`);
  const { tasks } = await jobDone(+got.text.match(/job (\d+)/)[1]);
  assert.match(tasks[0].message, /^Synced/);
  const untimed = (s) => s.replace(/\d+:\d+:\d+,\d+/g, "");
  assert.equal(untimed(readFileSync(file, "latin1")), untimed(text), "nothing but the times has changed");
});

test("a name without a language is no obstacle", async () => {
  const v = "/tv/Tears & Steel (2012)/Season 01/Tears & Steel - S01E02 - Part 2 [WEBDL-1080p]";
  const file = join(season, "Tears & Steel - S01E02 - Part 2 [WEBDL-1080p].hi.srt");
  writeFileSync(file, golden("en.late.srt"));
  const got = await hook(`${v}.mkv`, `${v}.hi.srt`);
  const { tasks } = await jobDone(+got.text.match(/job (\d+)/)[1]);
  assert.match(tasks[0].message, /^Synced, now [\d.]+ s from the speech$/, "compared with the speech itself");
  assert.ok(off(file).median < 0.35);
  rmSync(file);
});

test("replacing a subtitle gets a new one and syncs it", async () => {
  found = golden("en.pal.srt");
  bazarr.download(new URLSearchParams({ seriesid: 1, episodeid: 1101, language: "en" }));
  found = golden("en.early.srt");
  const s = await subtitle("S01E01");
  const { id } = await ok("POST", "/jobs", { action: "replace", library, kind: "series", title: 1, subtitles: [s.id] });
  const { tasks } = await jobDone(id);
  assert.deepEqual(tasks.map((t) => [t.action, t.state]), [["replace", "done"], ["sync", "done"]], JSON.stringify(tasks));
  assert.ok(bazarr.calls.includes("POST /api/episodes/blacklist"));
  assert.ok(off(E1_FILE).median < 0.35);
});

test("the old subtitle comes back when there is no other", async () => {
  found = golden("en.pal.srt");
  bazarr.download(new URLSearchParams({ seriesid: 1, episodeid: 1101, language: "en" }));
  found = null;
  const s = await subtitle("S01E01");
  const { id } = await ok("POST", "/jobs", { action: "replace", library, kind: "series", title: 1, subtitles: [s.id] });
  const { tasks } = await jobDone(id);
  assert.deepEqual([tasks.length, tasks[0].state], [1, "skipped"], tasks[0].message);
  assert.match(tasks[0].message, /the old one was kept/);
  assert.deepEqual(readFileSync(E1_FILE), golden("en.pal.srt"));
});

test("a missing subtitle is searched for", async () => {
  found = golden("de.cut.srt");
  const detail = await ok("GET", `/libraries/${library}/movies/1`);
  assert.deepEqual(detail.entries[0].missing.map((m) => m.code2), ["de"]);
  const missing = [{ episode: null, label: "Tears of Steel", language: "de" }];
  const { id } = await ok("POST", "/jobs", { action: "search", library, kind: "movies", title: 1, missing });
  const { tasks } = await jobDone(id);
  assert.deepEqual(tasks.map((t) => [t.action, t.state]), [["search", "done"], ["sync", "done"]], JSON.stringify(tasks));
  assert.ok(off(join(film, "Tears of Steel (2012).de.srt")).median < 0.35);
});

test("a video that is still being written has to wait", async () => {
  const v = join(season, "Tears & Steel - S01E03 - Part 3 [WEBDL-1080p].mkv");
  utimesSync(v, new Date(), new Date());
  const s = await subtitle("S01E03");
  const { id } = await ok("POST", "/jobs", { action: "sync", library, kind: "series", title: 1, subtitles: [s.id] });
  const waiting = await until("the task to be put off", async () => (await ok("GET", `/jobs/${id}`)).tasks.find((t) => t.ready));
  assert.match(waiting.message, /still being written/);
  await ok("POST", `/jobs/${id}/cancel`, {});
  assert.equal((await jobDone(id)).tasks[0].state, "cancelled");
});

test("the old script's log becomes history", async () => {
  const log = `2026-10-01 10:00:00 OK 84s kept=asr err=0.16s (was 3.70s) matched=310/402 ref=words fps=1 segments=[12:-3.85] ${E1}.en.srt\n` +
    "2026-10-01 10:05:00 REJECT still off err=2.10s bad=4/5 210s shifts=[ ] /elsewhere/a.en.srt\n";
  const add = () => ok("POST", `/libraries/${library}/import?offset=-120`, log);
  assert.deepEqual(await add(), { added: 1, skipped: 1 });
  assert.deepEqual(await add(), { added: 0, skipped: 1 });
  const s = await subtitle("S01E01");
  assert.equal(s.results.at(-1).at, Date.parse("2026-10-01T08:00:00Z") / 1000);
  assert.ok(s.synced > s.results.at(-1).at, "newer results stay on top");
});

test("a new key replaces the old one", async () => {
  const old = token;
  token = (await ok("POST", "/settings/token", {})).token;
  assert.equal((await hook(`${E1}.mkv`, `${E1}.en.srt`, old)).status, 401);
  assert.equal((await hook("/other/a.mkv", "/other/a.srt")).status, 422);
});

const FILM = "/movies/Tears of Steel (2012)/Tears of Steel (2012)";
const FILM_FILE = join(film, "Tears of Steel (2012).en.srt");
const LOFT_FILE = join(MEDIA, "Loft", "Films", "Tears of Steel (2012)", "Tears of Steel (2012).en.srt");

/** Makes subtitles count as still off, the way the old script's log can. */
async function stillOff(id, ...paths) {
  const at = new Date(Date.now() + 2000).toISOString().slice(0, 19).replace("T", " ");
  const { added } = await ok("POST", `/libraries/${id}/import?offset=0`, paths.map((p) => `${at} REJECT still off err=2.10s bad=4/5 210s shifts=[ ] ${p}.en.srt\n`).join(""));
  assert.equal(added, paths.length);
}
/** Watches a file and tells for how long it was gone at most, in ms. */
function watch(path) {
  let gone = 0, longest = 0;
  const timer = setInterval(() => {
    if (existsSync(path)) gone = 0;
    else longest = Math.max(longest, Date.now() - (gone ||= Date.now()));
  }, 5);
  return () => { clearInterval(timer); return longest; };
}
const problems = async (query = "") => (await ok("GET", `/problems${query}`)).map((p) => [p.name, p.total, p.busy, p.unknown]);
const modified = (path) => Math.floor(statSync(path).mtimeMs);
const same = (path, was) => { assert.deepEqual(readFileSync(path), was.text); assert.equal(modified(path), was.at); };
const now = (path) => ({ text: readFileSync(path), at: modified(path) });

test("everything with a problem is replaced at once, and nothing is lost if there is no other", async () => {
  video(join(LOFT_FILE, ".."), "Tears of Steel (2012).mkv");
  let first = golden("en.cut.srt");
  loft = await startBazarr({
    tv: join(MEDIA, "Loft", "TV"), movies: join(MEDIA, "Loft", "Films"), port: +new URL(BAZARR).port + 1, queued: true,
    find: () => first, delay: () => 3000,
  });
  loft.download(new URLSearchParams({ radarrid: 1, language: "en" }));
  first = null;
  const url = BAZARR.replace(/\d+$/, (p) => +p + 1);
  loft.id = (await ok("POST", "/libraries", { name: "Loft", url, api_key: loft.key, folders: [["/movies", `${MEDIA_IN}/Loft/Films`]] })).id;
  await until("the refresh", async () => (await ok("GET", "/libraries")).every((l) => l.refreshed && !l.refreshing));

  found = golden("en.pal.srt");
  bazarr.download(new URLSearchParams({ radarrid: 1, language: "en" }));
  await stillOff(library, FILM);
  await stillOff(loft.id, FILM);
  assert.deepEqual(await problems(), [["Home", 1, 0, 0], ["Loft", 1, 0, 0]]);
  assert.deepEqual(await problems(`?library=${library}`), [["Home", 1, 0, 0]]);
  assert.deepEqual(await problems("?q=nothing+like+it"), []);

  found = golden("en.early.srt");
  delay = () => 3000;
  const old = now(LOFT_FILE), calls = loft.calls.length;
  const gone = [watch(FILM_FILE), watch(LOFT_FILE)];
  const added = await ok("POST", "/problems", { action: "replace" });
  assert.deepEqual([added.jobs, added.added, added.busy, added.unknown], [2, 2, 0, 0]);
  assert.deepEqual((await problems()).map((p) => p[2]), [1, 1], "they are being worked on");
  const again = await ok("POST", "/problems", { action: "sync" });
  assert.deepEqual([again.id, again.busy], [null, 2], "not synced and replaced at once");

  const { jobs } = await ok("GET", "/jobs");
  const batch = jobs.filter((j) => j.batch === added.id);
  assert.deepEqual(batch.map((j) => [j.library, j.action, j.total]).sort(), [["Home", "replace", 1], ["Loft", "replace", 1]]);
  const [home, up] = ["Home", "Loft"].map((n) => batch.find((j) => j.library === n).id);
  assert.deepEqual((await jobDone(home)).tasks.map((t) => [t.action, t.state]), [["replace", "done"], ["sync", "done"]]);
  const { tasks } = await jobDone(up);
  const longest = gone.map((stop) => stop());
  assert.deepEqual([tasks.length, tasks[0].state], [1, "skipped"], tasks[0].message);
  assert.ok(off(FILM_FILE).median < 0.35);
  same(LOFT_FILE, old);
  assert.ok(longest.every((ms) => ms < 1000), `missing for ${longest} ms during searches of 3 s`);
  assert.deepEqual(loft.calls.slice(calls).filter((c) => /blacklist|subtitles/.test(c)), ["POST /api/movies/blacklist", "PATCH /api/movies/subtitles"]);
  assert.deepEqual(await problems(), [["Loft", 1, 0, 0]], "what was fixed is no problem any more");
});

test("cancelling halfway leaves every subtitle old or fully replaced", async () => {
  delay = () => 0;
  found = golden("en.pal.srt");
  bazarr.download(new URLSearchParams({ seriesid: 1, episodeid: 1101, language: "en" }));
  bazarr.download(new URLSearchParams({ radarrid: 1, language: "en" }));
  await stillOff(library, E1, FILM);
  delay = (v) => (v === `${FILM}.mkv` ? 8000 : 0);
  found = golden("en.early.srt");
  const old = [now(FILM_FILE), now(LOFT_FILE)];
  const { id, added } = await ok("POST", "/problems", { action: "replace" });
  assert.equal(added, 3);
  const jobs = (await ok("GET", "/jobs")).jobs.filter((j) => j.batch === id);
  assert.ok(jobs.every((j) => j.eta > 0), `the time left is known: ${jobs.map((j) => j.eta)}`);
  const home = jobs.find((j) => j.library === "Home").id, up = jobs.find((j) => j.library === "Loft").id;
  const calls = () => bazarr.calls.filter((c) => c === "POST /api/movies/blacklist").length;
  const before = calls();
  await until("the film's search", () => calls() > before);
  await new Promise((r) => setTimeout(r, 500));
  found = null;
  await ok("POST", `/jobs/${home}/cancel?batch=true`, {});
  const { tasks } = await jobDone(home);
  const states = tasks.map((t) => [t.label.includes("S01E01"), t.action, t.state]);
  assert.deepEqual(states, [[true, "replace", "done"], [false, "replace", "cancelled"], [true, "sync", "done"]], JSON.stringify(tasks));
  assert.equal((await jobDone(up)).tasks[0].state, "cancelled");
  assert.ok(off(E1_FILE).median < 0.35);
  same(FILM_FILE, old[0]);
  same(LOFT_FILE, old[1]);
});

test("a subtitle is still there after the container is killed during its search", { skip: !CONTAINER }, async () => {
  delay = () => 0;
  found = golden("en.pal.srt");
  bazarr.download(new URLSearchParams({ radarrid: 1, language: "en" }));
  found = null;
  delay = () => 8000;
  const old = now(FILM_FILE), s = await subtitle("Steel (2012).en.srt");
  const { id } = await ok("POST", "/jobs", { action: "replace", library, kind: "movies", title: 1, subtitles: [s.id] });
  const banned = bazarr.calls.length;
  await until("the search", () => bazarr.calls.slice(banned).includes("POST /api/movies/blacklist"));
  await new Promise((r) => setTimeout(r, 500));
  docker("kill", CONTAINER);
  same(FILM_FILE, old);
  rmSync(FILM_FILE); // as if it had been killed right after Bazarr deleted the file
  delay = () => 0;
  docker("start", CONTAINER);
  await until("the server", () => fetch(`${URL_}/healthz`).then((r) => r.ok, () => false), 60);
  same(FILM_FILE, old);
  assert.equal((await jobDone(id)).tasks[0].state, "skipped");
  same(FILM_FILE, old);
});

test("work continues after the container is killed", { skip: !CONTAINER }, async () => {
  docker("exec", CONTAINER, "sh", "-c", "rm -f /config/cache/*");
  writeFileSync(join(film, "Tears of Steel (2012).en.srt"), golden("en.cut.srt"));
  const s = await subtitle("Steel (2012).en.srt");
  const { id } = await ok("POST", "/jobs", { action: "sync", library, kind: "movies", title: 1, subtitles: [s.id] });
  await until("the transcriber", () => docker("top", CONTAINER).includes("transcriber"));
  docker("kill", CONTAINER);
  assert.deepEqual(readFileSync(join(film, "Tears of Steel (2012).en.srt")), golden("en.cut.srt"));
  docker("start", CONTAINER);
  await until("the server", () => fetch(`${URL_}/healthz`).then((r) => r.ok, () => false), 60);
  let peak = 0;
  const { tasks } = await until(`job ${id}`, async () => {
    const lines = docker("exec", CONTAINER, "sh", "-c", "grep -hE '^(Name|VmHWM)' /proc/[0-9]*/status || true").split("\n");
    peak = Math.max(peak, parseInt(lines[lines.findIndex((l) => /^Name:\s*transcriber/.test(l)) + 1]?.replace(/\D+/, "")) || 0);
    const j = await ok("GET", `/jobs/${id}`);
    return j.job.finished && j;
  });
  console.log(`memory of the transcriber: ${(peak / 1024).toFixed(0)} MB`);
  assert.equal(tasks[0].state, "done", "the session and the job are still there");
  assert.ok(off(join(film, "Tears of Steel (2012).en.srt")).median < 0.35);
});

test("cancelling stops everything at once", { skip: !CONTAINER }, async () => {
  docker("exec", CONTAINER, "sh", "-c", "rm -f /config/cache/*");
  const s = await subtitle("Steel (2012).en.srt");
  const { id } = await ok("POST", "/jobs", { action: "sync", library, kind: "movies", title: 1, subtitles: [s.id] });
  await until("the transcriber", () => docker("top", CONTAINER).includes("transcriber"));
  await ok("POST", `/jobs/${id}/cancel`, {});
  assert.equal((await jobDone(id)).tasks[0].state, "cancelled");
  assert.ok(!/transcriber|ffmpeg/.test(docker("top", CONTAINER)), "nothing keeps running");
});

test("little is left running when idle", { skip: !CONTAINER }, async () => {
  assert.equal(docker("top", CONTAINER).trim().split("\n").length, 2, "one process");
  const memory = +docker("exec", CONTAINER, "sh", "-c", "grep VmRSS /proc/1/status").match(/(\d+) kB/)[1] / 1024;
  console.log(`memory after all jobs: ${memory.toFixed(1)} MB`);
  assert.ok(memory < 40, `${memory} MB`);
});
