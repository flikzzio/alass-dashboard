// A container with a password, started as an ordinary user:
//   IMAGE  the image to test
import { test, before, after } from "node:test";
import assert from "node:assert/strict";
import { randomBytes } from "node:crypto";
import { IMAGE, docker, removeContainer, startContainer, until } from "./setup.mjs";

const skip = !IMAGE;
const NAME = "alass-dashboard-login", URL_ = "http://127.0.0.1:8898/api";
const password = randomBytes(12).toString("hex");
// Unraid passes on every field of its form, filled in or not
const EMPTY = ["PUID", "PGID", "UMASK", "PORT", "AUTH_USERNAME", "ALLOWED_HOSTS", "SPEECH_MODEL", "SPEECH_THREADS", "SPEECH_BEAM", "SYNC_WORKERS",
  "CATCH_UP_MINUTES", "BACKUP_DAYS"].flatMap((name) => ["-e", `${name}=`]);
const post = (path, body, headers = {}) =>
  fetch(URL_ + path, { method: "POST", headers: { "content-type": "application/json", ...headers }, body: JSON.stringify(body) });

before(async () => {
  if (skip) return;
  startContainer(NAME, 8898, "--user=1234:1234", "--read-only", "--cap-drop=ALL", "--security-opt=no-new-privileges", "--tmpfs=/tmp", "--tmpfs=/config:uid=1234,gid=1234",
    "-e", `AUTH_PASSWORD=${password}`, ...EMPTY);
  await until("the server", () => fetch(URL_.replace("/api", "/healthz")).then((r) => r.ok, () => false), 30);
});
after(() => skip || removeContainer(NAME));

test("signing in", { skip }, async () => {
  const session = await fetch(`${URL_}/session`);
  assert.equal(session.headers.get("set-cookie"), null);
  assert.deepEqual([(await session.json()).login, (await fetch(`${URL_}/libraries`)).status], [true, 401]);
  assert.equal((await post("/login", { username: "admin", password: "wrong" })).status, 401);
  assert.equal((await post("/login", { username: "admin", password }, { origin: "http://evil.example" })).status, 403);

  const res = await post("/login", { username: "admin", password });
  assert.equal(res.status, 200);
  const header = res.headers.get("set-cookie");
  assert.match(header, /HttpOnly/);
  assert.match(header, /SameSite=(Strict|Lax)/);
  const cookie = header.split(";")[0], { csrf } = await res.json();
  assert.equal((await fetch(`${URL_}/libraries`, { headers: { cookie } })).status, 200);
  assert.equal((await post("/queue", { paused: true }, { cookie })).status, 403, "no CSRF token");
  assert.equal((await post("/queue", { paused: true }, { cookie, "x-csrf-token": csrf })).status, 200);
  assert.equal((await fetch(`${URL_}/libraries`, { headers: { cookie: `${cookie.slice(0, -2)}00` } })).status, 401, "a forged cookie");
});

test("empty settings count as not set", { skip }, () => {
  docker("exec", NAME, "alass-dashboard", "health");
});

test("it doesn't run as root", { skip }, () => {
  assert.match(docker("exec", NAME, "cat", "/proc/1/status"), /Uid:\s+1234\s+1234/);
});
