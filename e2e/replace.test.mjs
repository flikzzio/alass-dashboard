// Replacing subtitles through Bazarr. How to run it is in setup.mjs. The server stays root here, but without most of what
// root may do, and with a folder in /config that it can't change. It transcribes with one thread, as those of two
// transcribers would be in each other's way if there were more of them than processor cores.
import { test, before, after, afterEach } from "node:test";
import assert from "node:assert/strict";
import { existsSync, readFileSync, rmSync, statSync } from "node:fs";
import { join } from "node:path";
import { startBazarr } from "./bazarr.mjs";
import { Dashboard, MEDIA_IN, OWN, docker, golden, logs, off, pause, until } from "./setup.mjs";

const home = new Dashboard("replace", 8896);
const { ok, jobDone, subtitle, addLibrary, container, season, film } = home;
let loft; // a second library, with a newer Bazarr that never finds anything

const E1 = "/tv/Tears & Steel (2012)/Season 01/Tears & Steel - S01E01 - Part 1 [WEBDL-1080p]";
const E1_FILE = join(season, "Tears & Steel - S01E01 - Part 1 [WEBDL-1080p].en.srt");
const FILM = "/movies/Tears of Steel (2012)/Tears of Steel (2012)";
const FILM_FILE = join(film, "Tears of Steel (2012).en.srt");
const LOFT = join(home.media, "Loft"), LOFT_FILE = join(LOFT, "Films", "Tears of Steel (2012)", "Tears of Steel (2012).en.srt");

before(async () => {
  await home.start(
    { [E1_FILE]: "en.late.srt", [FILM_FILE]: "en.cut.srt" },
    "-e", "PUID=0", "-e", "PGID=0", "-e", "SPEECH_THREADS=1", "-e", "SPEECH_MODEL=tiny", "-e", "SPEECH_BEAM=1", "--tmpfs=/config/mounted:ro,uid=1234",
  );
  await home.addHome();
});
after(() => { loft?.close(); home.stop(); });
afterEach(home.explain);

/** Lets Bazarr find this subtitle, which only counts as a download of its own then. */
function download(name, item) {
  home.found = golden(name);
  home.bazarr.download(new URLSearchParams({ ...item, language: "en" }));
}
const EPISODE = { seriesid: 1, episodeid: 1101 }, MOVIE = { radarrid: 1 };
const replace = (kind, s) => ok("POST", "/jobs", { action: "replace", library: home.library, kind, title: 1, subtitles: [s.id] });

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

test("something in /config that can't be changed is no obstacle", { skip: !OWN }, () => {
  assert.match(logs(container), /could not change the owner of \/config\/mounted: /);
});

test("replacing a subtitle gets a new one and syncs it", async () => {
  download("en.pal.srt", EPISODE);
  home.found = golden("en.early.srt");
  const { mode, uid, gid } = statSync(E1_FILE);
  const { id } = await replace("series", await subtitle("S01E01"));
  const { tasks } = await jobDone(id);
  assert.deepEqual(tasks.map((t) => [t.action, t.state]), [["replace", "done"], ["sync", "done"]], JSON.stringify(tasks));
  assert.ok(home.bazarr.calls.includes("POST /api/episodes/blacklist"));
  assert.ok(off(E1_FILE).median < 0.35);
  const s = statSync(E1_FILE);
  assert.deepEqual([s.mode, s.uid, s.gid], [mode, uid, gid], "it still belongs to the same user");
});

test("the old subtitle comes back when there is no other", async () => {
  download("en.pal.srt", EPISODE);
  home.found = null;
  const { id } = await replace("series", await subtitle("S01E01"));
  const { tasks } = await jobDone(id);
  assert.deepEqual([tasks.length, tasks[0].state], [1, "skipped"], tasks[0].message);
  assert.match(tasks[0].message, /the old one was kept/);
  assert.deepEqual(readFileSync(E1_FILE), golden("en.pal.srt"));
});

test("everything with a problem is replaced at once, and nothing is lost if there is no other", async () => {
  const url = home.bazarrUrl.replace(/\d+$/, (port) => +port + 1);
  let first = golden("en.cut.srt");
  loft = await startBazarr({ tv: join(LOFT, "TV"), movies: join(LOFT, "Films"), port: +new URL(url).port, queued: true, find: () => first, delay: () => 3000 });
  loft.download(new URLSearchParams({ ...MOVIE, language: "en" }));
  first = null;
  loft.id = await addLibrary("Loft", url, loft.key, [["/movies", `${MEDIA_IN}/Loft/Films`]]);

  download("en.pal.srt", MOVIE);
  await stillOff(home.library, FILM);
  await stillOff(loft.id, FILM);
  assert.deepEqual(await problems(), [["Home", 1, 0, 0], ["Loft", 1, 0, 0]]);
  assert.deepEqual(await problems(`?library=${home.library}`), [["Home", 1, 0, 0]]);
  assert.deepEqual(await problems("?q=nothing+like+it"), []);

  home.found = golden("en.early.srt");
  home.delay = () => 3000;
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
  const [down, up] = ["Home", "Loft"].map((n) => batch.find((j) => j.library === n).id);
  assert.deepEqual((await jobDone(down)).tasks.map((t) => [t.action, t.state]), [["replace", "done"], ["sync", "done"]]);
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
  home.delay = () => 0;
  download("en.pal.srt", EPISODE);
  download("en.pal.srt", MOVIE);
  await stillOff(home.library, E1, FILM);
  home.delay = (video) => (video === `${FILM}.mkv` ? 8000 : 0);
  home.found = golden("en.early.srt");
  const old = [now(FILM_FILE), now(LOFT_FILE)];
  const { id, added } = await ok("POST", "/problems", { action: "replace" });
  assert.equal(added, 3);
  const jobs = (await ok("GET", "/jobs")).jobs.filter((j) => j.batch === id);
  const down = jobs.find((j) => j.library === "Home").id, up = jobs.find((j) => j.library === "Loft").id;
  const calls = () => home.bazarr.calls.filter((c) => c === "POST /api/movies/blacklist").length;
  const before = calls();
  await until("the film's search", () => calls() > before);
  await pause(500);
  home.found = null;
  await ok("POST", `/jobs/${down}/cancel?batch=true`, {});
  const { tasks } = await jobDone(down);
  const states = tasks.map((t) => [t.label.includes("S01E01"), t.action, t.state]);
  assert.deepEqual(states, [[true, "replace", "done"], [false, "replace", "cancelled"], [true, "sync", "done"]], JSON.stringify(tasks));
  assert.equal((await jobDone(up)).tasks[0].state, "cancelled");
  assert.ok(off(E1_FILE).median < 0.35);
  same(FILM_FILE, old[0]);
  same(LOFT_FILE, old[1]);
});

test("a subtitle is still there after the container is killed during its search", { skip: !container }, async () => {
  home.delay = () => 0;
  download("en.pal.srt", MOVIE);
  home.found = null;
  home.delay = () => 8000;
  const old = now(FILM_FILE);
  const banned = home.bazarr.calls.length;
  const { id } = await replace("movies", await subtitle("Steel (2012).en.srt"));
  await until("the search", () => home.bazarr.calls.slice(banned).includes("POST /api/movies/blacklist"));
  await pause(500);
  docker("kill", container);
  same(FILM_FILE, old);
  rmSync(FILM_FILE); // as if it had been killed right after Bazarr deleted the file
  home.delay = () => 0;
  docker("start", container);
  await home.isUp();
  same(FILM_FILE, old);
  assert.equal((await jobDone(id)).tasks[0].state, "skipped");
  same(FILM_FILE, old);
});
