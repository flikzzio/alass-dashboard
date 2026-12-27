// A container with a password, started as an ordinary user with a read-only root:
//   IMAGE  the image to test
import { test, before, after } from "node:test";
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { randomBytes } from "node:crypto";

const IMAGE = process.env.IMAGE;
const skip = !IMAGE;
const URL_ = "http://127.0.0.1:8898/api";
const password = randomBytes(12).toString("hex");
// Unraid passes on every field of its form, filled in or not
const EMPTY = ["PUID", "PGID", "UMASK", "PORT", "AUTH_USERNAME", "ALLOWED_HOSTS", "SPEECH_MODEL", "SPEECH_THREADS", "SPEECH_BEAM", "SYNC_WORKERS",
  "CATCH_UP_MINUTES", "BACKUP_DAYS"].flatMap((name) => ["-e", `${name}=`]);
const docker = (...args) => execFileSync("docker", args, { encoding: "utf8" });
const post = (path, body, headers = {}) =>
  fetch(URL_ + path, { method: "POST", headers: { "content-type": "application/json", ...headers }, body: JSON.stringify(body) });

before(async () => {
  if (skip) return;
  docker("run", "-d", "--name", "with-login", "-p", "8898:8899", "--user", "1234:1234", "--read-only", "--cap-drop", "ALL",
    "--tmpfs", "/tmp", "--tmpfs", "/config:uid=1234,gid=1234", "-e", `AUTH_PASSWORD=${password}`, ...EMPTY, IMAGE);
  for (let i = 0; ; i++) {
    if (await fetch(URL_.replace("/api", "/healthz")).then((r) => r.ok, () => false)) return;
    assert.ok(i < 100, `it did not start:\n${docker("logs", "with-login")}`);
    await new Promise((r) => setTimeout(r, 200));
  }
});
after(() => skip || docker("rm", "-f", "with-login"));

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
  docker("exec", "with-login", "alass-dashboard", "health");
});

test("it doesn't run as root", { skip }, () => {
  assert.match(docker("exec", "with-login", "cat", "/proc/1/status"), /Uid:\s+1234\s+1234/);
});
