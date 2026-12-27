// What the tests with a film share: a server with a media folder of its own and a stand-in for its Bazarr. Normally
// every file of tests starts its own container, so that they can run at the same time:
//   IMAGE      the image to test
//   MEDIA      where the media folders are made (default: a temporary folder). A video that was made in the last minute
//              counts as still being written, so "node e2e/setup.mjs" can make them in advance
// The other way is to test a server that is running already, with one file of tests at a time:
//   URL        where the server listens
//   MEDIA      the folder that the server sees as MEDIA_IN (default /media)
//   BAZARR     how the server reaches this machine (default http://127.0.0.1:6767)
//   CONTAINER  the container's name, for the tests that look at it from outside
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { copyFileSync, existsSync, mkdirSync, readFileSync, readdirSync, rmSync, statSync, utimesSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { basename, dirname, join } from "node:path";
import { startBazarr } from "./bazarr.mjs";

const here = import.meta.dirname;
export const IMAGE = process.env.IMAGE;
export const OWN = !process.env.URL; // containers of our own
export const MEDIA_IN = process.env.MEDIA_IN ?? "/media";
const MEDIA = process.env.MEDIA ?? join(tmpdir(), "alass-dashboard");

/** The same as in docker-compose.yml and in the template for Unraid. */
export const SAFE = ["--read-only", "--tmpfs=/tmp", "--cap-drop=ALL", "--cap-add=CHOWN", "--cap-add=DAC_OVERRIDE", "--cap-add=SETGID", "--cap-add=SETUID",
  "--security-opt=no-new-privileges"];

// ---- the media folder ----

const TV = "TV Shows/1080p", SEASON = `${TV}/Tears & Steel (2012)/Season 01`, FILM = "Films/Tears of Steel (2012)";
const VIDEOS = [
  ...[1, 2, 3].map((e) => `${SEASON}/Tears & Steel - S01E0${e} - Part ${e} [WEBDL-1080p].mkv`),
  ...["", "Loft/"].map((loft) => `${loft}${FILM}/Tears of Steel (2012).mkv`),
];

/** Makes the videos that aren't there yet, and deletes the subtitles that an earlier run has left next to them. */
function makeMedia(folder) {
  const old = new Date(Date.now() - 864e5);
  for (const name of VIDEOS) {
    const video = join(folder, name);
    mkdirSync(dirname(video), { recursive: true });
    if (!existsSync(video)) copyFileSync(join(here, "media/film.mkv"), video);
    if (statSync(video).mtime > old) utimesSync(video, old, old);
    const subtitles = readdirSync(dirname(video)).filter((f) => f.startsWith(basename(video, "mkv")) && f.endsWith(".srt"));
    for (const f of subtitles) rmSync(join(dirname(video), f));
  }
}
if (import.meta.main) for (const name of ["sync", "replace"]) makeMedia(join(MEDIA, name));

// ---- subtitles ----

// The film's subtitles have a line for every four words that are spoken. The server wants 20 lines to match the transcript,
// which comes out a little different on every processor, and hardly more of the original's 76 long lines do.
const ERRORS = {
  late: (t) => t + 3.7,
  early: (t) => t - 8.2,
  cut: (t, start) => t + (start < 300 ? 1.5 : 12.5),
  pal: (t) => t * 0.96 + 1,
};
const read = (language) => readFileSync(join(here, `media/${language}.srt`), "utf8");
const seconds = (time) => time.split(/[:,]/).reduce((sum, n, i) => sum + n * [3600, 60, 1, 0.001][i], 0);
const time = (t) => new Date(Math.round(t * 1000)).toISOString().slice(11, 23).replace(".", ",");

/** The film's subtitle in a language with an error in its times, such as "en.late". */
export function srt(name) {
  const [language, error] = name.split(".");
  return Buffer.from(read(language).replace(/(\S+) --> (\S+)/g, (_, from, to) => {
    const start = seconds(from);
    return [start, seconds(to)].map((t) => time(ERRORS[error](t, start))).join(" --> ");
  }));
}

export const DELAY = 0.834; // the film's sound starts this much late
const starts = (text) => [...text.matchAll(/(\S+) -->/g)].map((m) => seconds(m[1]));
const truth = starts(read("en")).map((t) => t + DELAY);

/** Typical and nearly worst distance of the lines from where they belong. */
export function off(path) {
  const d = starts(readFileSync(path, "utf8")).map((t, i) => Math.abs(t - truth[i])).sort((a, b) => a - b);
  assert.equal(d.length, truth.length, "no line may be lost");
  return { median: d[d.length >> 1], most: d[Math.floor(d.length * 0.85)] };
}

// ---- containers ----

export const docker = (...args) => execFileSync("docker", args, { encoding: "utf8" });
export const logs = (name) => execFileSync("sh", ["-c", 'docker logs "$0" 2>&1', name], { encoding: "utf8" });

/** Starts a container with its web page on this port. */
export function startContainer(name, port, ...options) {
  docker("rm", "-f", "-v", name);
  docker("run", "-d", "--name", name, "-p", `${port}:8899`, ...options, IMAGE);
}

export function removeContainer(name) {
  console.log(`The log of ${name}:\n${logs(name)}`);
  docker("rm", "-f", "-v", name);
}

export const pause = (ms) => new Promise((r) => setTimeout(r, ms));

export async function until(what, check, seconds = 120) {
  const end = Date.now() + seconds * 1000;
  for (;;) {
    const got = await check();
    if (got) return got;
    if (Date.now() > end) throw new Error(`timed out waiting for ${what}`);
    await pause(300);
  }
}

// ---- the server ----

/** A server with a library named Home. Those that run at the same time need different ports, with two free ones 2000 below. */
export class Dashboard {
  cookie = "";
  csrf = "";
  token = "";
  library;
  bazarr;
  /** What the next search in Bazarr turns up, and how long it takes. */
  found = null;
  delay = () => 0;
  /** The last job that has been told about. */
  explained = 0;

  constructor(name, port) {
    this.url = process.env.URL ?? `http://127.0.0.1:${port}`;
    this.container = OWN ? `alass-dashboard-${name}` : process.env.CONTAINER;
    this.media = OWN ? join(MEDIA, name) : MEDIA;
    this.bazarrUrl = process.env.BAZARR ?? (OWN ? `http://host.docker.internal:${port - 2000}` : "http://127.0.0.1:6767");
    this.tv = join(this.media, TV);
    this.season = join(this.media, SEASON);
    this.movies = join(this.media, dirname(FILM));
    this.film = join(this.media, FILM);
  }

  /** Subtitles are what the media folder has to begin with, by their path. */
  async start(subtitles, ...options) {
    makeMedia(this.media);
    for (const [path, name] of Object.entries(subtitles)) writeFileSync(path, srt(name));
    this.bazarr = await startBazarr({
      tv: this.tv, movies: this.movies, port: +new URL(this.bazarrUrl).port, find: () => this.found, delay: (video) => this.delay(video),
    });
    if (OWN) {
      startContainer(this.container, new URL(this.url).port, ...SAFE, "--add-host=host.docker.internal:host-gateway", "-v", `${this.media}:/media`, ...options);
    }
    await this.isUp();
    const res = await fetch(`${this.url}/api/session`);
    this.cookie = res.headers.get("set-cookie").split(";")[0];
    this.csrf = (await res.json()).csrf;
  }

  /** Tells what the tasks did since the last failed test, as nothing is left of the container later. For afterEach. */
  explain = async ({ passed }) => {
    if (passed) return;
    const { jobs } = await this.ok("GET", "/jobs?limit=100");
    for (const { id } of jobs.filter((j) => j.id > this.explained).reverse()) {
      this.explained = id;
      for (const t of (await this.ok("GET", `/jobs/${id}`)).tasks) {
        console.log([`${t.label} [${t.language}]: ${t.action} ${t.state}, ${t.message}`, ...await this.ok("GET", `/tasks/${t.id}/log`)].join("\n  "));
      }
    }
    if (this.container) console.log(docker("exec", this.container, "sh", "-c", "head -n 15 /config/cache/*.words 2>&1 || true"));
  };

  stop() {
    this.bazarr?.close();
    if (OWN) removeContainer(this.container);
  }

  isUp() {
    return until("the server", () => fetch(`${this.url}/healthz`).then((r) => r.ok, () => false), 60);
  }

  call = async (method, path, body, headers = {}) => {
    const { cookie, csrf } = this;
    const res = await fetch(`${this.url}/api${path}`, {
      method,
      headers: { cookie, ...(method === "GET" ? {} : { "x-csrf-token": csrf, "content-type": "application/json" }), ...headers },
      body: body === undefined ? undefined : typeof body === "string" ? body : JSON.stringify(body),
    });
    return { status: res.status, headers: res.headers, data: await res.json().catch(() => null) };
  };

  ok = async (method, path, body) => {
    const r = await this.call(method, path, body);
    assert.ok(r.status < 300, `${method} ${path}: ${r.status} ${JSON.stringify(r.data)}`);
    return r.data;
  };

  /** What Bazarr's post-processing command does. */
  hook = async (video, subtitle, key = this.token, slug = "/home") => {
    const res = await fetch(`${this.url}/api/hooks/bazarr${slug}`, {
      method: "POST", headers: { "x-api-key": key, "content-type": "application/x-www-form-urlencoded" }, body: `${video}&${subtitle}`,
    });
    return { status: res.status, text: await res.text() };
  };

  jobDone = (id) => until(`job ${id}`, async () => { const j = await this.ok("GET", `/jobs/${id}`); return j.job.finished && j; });

  /** Adds a library and waits until its lists are there. */
  addLibrary = async (name, url, key, folders) => {
    const { id } = await this.ok("POST", "/libraries", { name, url, api_key: key, folders });
    await until("the refresh", async () => (await this.ok("GET", "/libraries")).every((l) => l.refreshed && !l.refreshing));
    return id;
  };

  async addHome() {
    this.library = await this.addLibrary("Home", this.bazarrUrl, this.bazarr.key, [["/tv", `${MEDIA_IN}/${TV}`], ["/movies", `${MEDIA_IN}/${dirname(FILM)}`]]);
    this.token = (await this.ok("GET", "/settings")).token;
  }

  subtitle = async (path) => {
    const { rows } = await this.ok("GET", `/subtitles?library=${this.library}&q=${encodeURIComponent(path)}`);
    assert.equal(rows.length, 1, `${path} is listed once`);
    return this.ok("GET", `/subtitles/${rows[0].id}`);
  };
}
