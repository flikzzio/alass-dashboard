// Getting in, setting up a library and syncing its subtitles. How to run it is in setup.mjs.
import { test, before, after, afterEach } from "node:test";
import assert from "node:assert/strict";
import { request } from "node:http";
import { readFileSync, readdirSync, rmSync, statSync, utimesSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { DELAY, Dashboard, MEDIA_IN, docker, golden, off, until } from "./setup.mjs";

const home = new Dashboard("sync", 8899);
const { call, ok, hook, jobDone, subtitle, container, season, film } = home;

const SHOW = "/tv/Tears & Steel (2012)/Season 01";
const E1 = "Tears & Steel - S01E01 - Part 1 [WEBDL-1080p]", E1_FILE = join(season, `${E1}.en.srt`);
const E2 = "Tears & Steel - S01E02 - Part 2 [WEBDL-1080p]";
const E3 = "Tears & Steel - S01E03 - Part 3 [WEBDL-1080p]";
const FILM_FILE = join(film, "Tears of Steel (2012).en.srt");
const jobOf = (got) => { assert.equal(got.status, 202, got.text); return +got.text.match(/job (\d+)/)[1]; };

before(() => home.start(
  { [E1_FILE]: "en.late.srt", [join(season, `${E2}.de.srt`)]: "de.early.srt", [FILM_FILE]: "en.cut.srt" },
  "-e", `PUID=${process.getuid()}`, "-e", `PGID=${process.getgid()}`,
));
after(() => home.stop());
afterEach(home.explain);

test("strangers are kept out", async () => {
  const bare = async (path, init) => { const r = await fetch(`${home.url}/api${path}`, init); await r.text(); return r.status; };
  assert.equal(await bare("/settings"), 401);
  assert.equal(await bare("/jobs", { method: "POST", headers: { cookie: home.cookie, "content-type": "application/json" }, body: "{}" }), 403, "no CSRF token");
  assert.equal((await call("POST", "/queue", { paused: true }, { origin: "http://evil.example" })).status, 403, "another origin");
  assert.equal((await call("POST", "/queue", { paused: true }, { "x-csrf-token": "0".repeat(64) })).status, 403, "wrong CSRF token");
  assert.equal((await call("POST", "/queue", "paused=true", { "content-type": "text/plain" })).status, 415, "not JSON");
  const { hostname, port } = new URL(home.url);
  const rebound = await new Promise((r) => request({ hostname, port, path: "/api/session", headers: { host: "evil.example" } }, (res) => { res.resume(); r(res.statusCode); }).end());
  assert.equal(rebound, 421, "a public name pointed at this server");
});

test("the page is served", async () => {
  for (const path of ["/", "/activity", "/library/1/series/2"]) {
    const res = await fetch(home.url + path);
    assert.equal(res.status, 200, path);
    assert.match(await res.text(), /<div id="root">/);
    assert.match(res.headers.get("content-security-policy"), /default-src 'self'/);
  }
});

test("a library is set up", async () => {
  const { bazarr, bazarrUrl } = home;
  const wrong = await call("POST", "/libraries/check", { url: bazarrUrl, api_key: "nope" });
  assert.match(wrong.data.error, /refused the API key/);
  const check = await ok("POST", "/libraries/check", { url: bazarrUrl, api_key: bazarr.key });
  assert.deepEqual([check.version, check.series, check.movies], ["1.5.3", 1, 1]);
  if (MEDIA_IN === "/media") {
    assert.deepEqual(check.folders, [{ remote: "/tv", local: "/media/TV Shows/1080p" }, { remote: "/movies", local: "/media/Films" }]);
  }
  await home.addHome();
  const [view] = await ok("GET", "/libraries");
  assert.equal(view.error, null);
  assert.ok(!JSON.stringify(view).includes(bazarr.key), "keys stay on the server");
  const [show] = await ok("GET", `/libraries/${home.library}/series`);
  assert.deepEqual([show.title, show.year, show.files, show.counts.none], ["Tears & Steel", 2012, 3, 2]);
  const poster = await fetch(`${home.url}/api/libraries/${home.library}/series/1/poster`, { headers: { cookie: home.cookie } });
  assert.equal(poster.headers.get("content-type"), "image/png");
  assert.ok((await poster.arrayBuffer()).byteLength > 50);
  assert.match(home.token, /^[0-9a-f]{64}$/);
});

test("the webhook needs its key and a known folder", async () => {
  const [video, srt] = [`${SHOW}/${E1}.mkv`, `${SHOW}/${E1}.en.srt`];
  assert.equal((await hook(video, srt, "")).status, 401);
  assert.equal((await hook(video, srt, "wrong")).status, 401);
  assert.equal((await hook(video, srt, home.token, "/nowhere")).status, 404);
  assert.equal((await hook("/tv/../etc/a.mkv", "/tv/../etc/a.srt")).status, 422);
  assert.equal((await hook("/other/a.mkv", "/other/a.srt")).status, 422);
  assert.equal((await hook("{{episode}}", "{{subtitles}}")).status, 400);
  assert.equal((await ok("GET", "/jobs")).jobs.length, 0);
});

test("a download is synced from the transcript", async () => {
  const mode = statSync(E1_FILE).mode;
  const { job, tasks } = await jobDone(jobOf(await hook(`${SHOW}/${E1}.mkv`, `${SHOW}/${E1}.en.srt`)));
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
  const { id } = await ok("POST", "/jobs", { action: "sync", library: home.library, kind: "series", title: 1, subtitles: [s.id] });
  assert.match((await jobDone(id)).tasks[0].message, /^Already in sync/);
  assert.equal(statSync(E1_FILE).mtimeMs, before);
});

test("another language is aligned with a reference, and the backup can be put back", async () => {
  const file = join(season, `${E2}.de.srt`);
  const { id } = await ok("POST", "/jobs", { action: "sync", library: home.library, kind: "series", title: 1, season: 1, languages: ["de"] });
  const { job, tasks } = await jobDone(id);
  assert.deepEqual([job.total, tasks[0].state], [1, "done"], tasks[0].message);
  const { median, most } = off(file);
  assert.ok(median < 0.35 && most < 0.6, `off by ${median} s, mostly under ${most} s`);
  const log = await ok("GET", `/tasks/${tasks[0].id}/log`);
  assert.ok(log.some((l) => l.startsWith("Transcript: ")) && !log.includes("Reading the English track in the video"), `the video is read once: ${log.join("\n")}`);
  const s = await subtitle("S01E02");
  assert.equal(s.results[0].report.reference, "track in the video");
  await ok("POST", `/results/${s.results[0].id}/restore`);
  assert.deepEqual(readFileSync(file), golden("de.early.srt"));
  assert.equal((await subtitle("S01E02")).status, "restored");
});

test("text in an old encoding survives", async () => {
  const file = join(season, `${E2}.fr.srt`);
  const line = "Où est le café, señor ? Déjà vu à la fenêtre, très bientôt.\n\nEncore là !";
  const text = golden("en.late.srt").toString("utf8").replace(/\n[^\n]+\n\n(\d+)\n/g, (m, n) => (n % 3 ? m : `\n${line}\n\n${n}\n`));
  writeFileSync(file, Buffer.from(text, "latin1"));
  const { tasks } = await jobDone(jobOf(await hook(`${SHOW}/${E2}.mkv`, `${SHOW}/${E2}.fr.srt`)));
  assert.match(tasks[0].message, /^Synced/);
  const untimed = (s) => s.replace(/\d+:\d+:\d+,\d+/g, "");
  assert.equal(untimed(readFileSync(file, "latin1")), untimed(text), "nothing but the times has changed");
});

test("a name without a language is no obstacle", async () => {
  const file = join(season, `${E2}.hi.srt`);
  writeFileSync(file, golden("en.late.srt"));
  const { tasks } = await jobDone(jobOf(await hook(`${SHOW}/${E2}.mkv`, `${SHOW}/${E2}.hi.srt`)));
  assert.match(tasks[0].message, /^Synced, now [\d.]+ s from the speech$/, "compared with the speech itself");
  assert.ok(off(file).median < 0.35);
});

test("a video that is still being written has to wait", async () => {
  const video = join(season, `${E3}.mkv`), { atime, mtime } = statSync(video);
  utimesSync(video, new Date(), new Date());
  writeFileSync(join(season, `${E3}.en.srt`), golden("en.late.srt"));
  const id = jobOf(await hook(`${SHOW}/${E3}.mkv`, `${SHOW}/${E3}.en.srt`));
  const waiting = await until("the task to be put off", async () => (await ok("GET", `/jobs/${id}`)).tasks.find((t) => t.ready));
  assert.match(waiting.message, /still being written/);
  await ok("POST", `/jobs/${id}/cancel`, {});
  assert.equal((await jobDone(id)).tasks[0].state, "cancelled");
  utimesSync(video, atime, mtime);
});

test("the old script's log becomes history", async () => {
  const log = `2026-10-01 10:00:00 OK 84s kept=asr err=0.16s (was 3.70s) matched=310/402 ref=words fps=1 segments=[12:-3.85] ${SHOW}/${E1}.en.srt\n` +
    "2026-10-01 10:05:00 REJECT still off err=2.10s bad=4/5 210s shifts=[ ] /elsewhere/a.en.srt\n";
  const add = () => ok("POST", `/libraries/${home.library}/import?offset=-120`, log);
  assert.deepEqual(await add(), { added: 1, skipped: 1 });
  assert.deepEqual(await add(), { added: 0, skipped: 1 });
  const s = await subtitle("S01E01");
  assert.equal(s.results.at(-1).at, Date.parse("2026-10-01T08:00:00Z") / 1000);
  assert.ok(s.synced > s.results.at(-1).at, "newer results stay on top");
});

test("a new key replaces the old one", async () => {
  const old = home.token;
  home.token = (await ok("POST", "/settings/token", {})).token;
  assert.equal((await hook(`${SHOW}/${E1}.mkv`, `${SHOW}/${E1}.en.srt`, old)).status, 401);
  assert.equal((await hook("/other/a.mkv", "/other/a.srt")).status, 422);
});

test("work continues after the container is killed", { skip: !container }, async () => {
  const s = await subtitle("Steel (2012).en.srt");
  const { id } = await ok("POST", "/jobs", { action: "sync", library: home.library, kind: "movies", title: 1, subtitles: [s.id] });
  await until("the transcriber", () => docker("top", container).includes("transcriber"));
  docker("kill", container);
  assert.deepEqual(readFileSync(FILM_FILE), golden("en.cut.srt"));
  docker("start", container);
  await home.isUp();
  let peak = 0;
  const { tasks } = await until(`job ${id}`, async () => {
    const lines = docker("exec", container, "sh", "-c", "grep -hE '^(Name|VmHWM)' /proc/[0-9]*/status || true").split("\n");
    peak = Math.max(peak, parseInt(lines[lines.findIndex((l) => /^Name:\s*transcriber/.test(l)) + 1]?.replace(/\D+/, "")) || 0);
    const j = await ok("GET", `/jobs/${id}`);
    return j.job.finished && j;
  });
  console.log(`memory of the transcriber: ${(peak / 1024).toFixed(0)} MB`);
  assert.equal(tasks[0].state, "done", "the session and the job are still there");
  assert.ok(off(FILM_FILE).median < 0.35);
});

test("a missing subtitle is searched for", async () => {
  home.found = golden("de.cut.srt");
  const detail = await ok("GET", `/libraries/${home.library}/movies/1`);
  assert.deepEqual(detail.entries[0].missing.map((m) => m.code2), ["de"]);
  const missing = [{ episode: null, label: "Tears of Steel", language: "de" }];
  const { id } = await ok("POST", "/jobs", { action: "search", library: home.library, kind: "movies", title: 1, missing });
  const { tasks } = await jobDone(id);
  assert.deepEqual(tasks.map((t) => [t.action, t.state]), [["search", "done"], ["sync", "done"]], JSON.stringify(tasks));
  assert.ok(off(join(film, "Tears of Steel (2012).de.srt")).median < 0.35);
});

test("cancelling stops everything at once", { skip: !container }, async () => {
  docker("exec", container, "sh", "-c", "rm -f /config/cache/*");
  const s = await subtitle("Steel (2012).en.srt");
  const { id } = await ok("POST", "/jobs", { action: "sync", library: home.library, kind: "movies", title: 1, subtitles: [s.id] });
  await until("the transcriber", () => docker("top", container).includes("transcriber"));
  assert.ok((await ok("GET", `/jobs/${id}`)).job.eta > 0, "the time left is known");
  await ok("POST", `/jobs/${id}/cancel`, {});
  assert.equal((await jobDone(id)).tasks[0].state, "cancelled");
  assert.ok(!/transcriber|ffmpeg/.test(docker("top", container)), "nothing keeps running");
});

test("little is left running when idle", { skip: !container }, async () => {
  assert.equal(docker("top", container).trim().split("\n").length, 2, "one process");
  const memory = +docker("exec", container, "sh", "-c", "grep VmRSS /proc/1/status").match(/(\d+) kB/)[1] / 1024;
  console.log(`memory after all jobs: ${memory.toFixed(1)} MB`);
  assert.ok(memory < 40, `${memory} MB`);
});
