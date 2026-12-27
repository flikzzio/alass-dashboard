// How large the image is, and how little a dashboard needs that has nothing to do:
//   IMAGE                the image to test
//   ARCHIVE              the same image as an OCI archive, to tell how much there is to download
//   GITHUB_STEP_SUMMARY  a file for the results
import { test, before, after } from "node:test";
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { appendFileSync } from "node:fs";
import { IMAGE, SAFE, docker, pause, removeContainer, startContainer, until } from "./setup.mjs";

const { ARCHIVE, GITHUB_STEP_SUMMARY } = process.env;
const skip = !IMAGE;
const NAME = "alass-dashboard-idle";
const inside = (command) => +docker("exec", NAME, "sh", "-c", command);

/** The size of all layers together, in bytes. */
function download() {
  const read = (path) => JSON.parse(execFileSync("tar", ["-xOf", ARCHIVE, path], { encoding: "utf8" }));
  const manifest = read(`blobs/${read("index.json").manifests[0].digest.replace(":", "/")}`);
  return manifest.layers.reduce((sum, layer) => sum + layer.size, 0);
}

before(() => skip || startContainer(NAME, 8897, ...SAFE));
after(() => skip || removeContainer(NAME));

test("image and server are small", { skip }, async () => {
  await until("the health check", () => docker("inspect", "-f", "{{.State.Health.Status}}", NAME).trim() === "healthy", 60);
  await pause(5000);
  const size = inside("find / -xdev -type f -print0 | xargs -0 stat -c %s | awk '{ sum += $1 } END { print sum }'") / 1e6;
  const memory = inside("awk '/VmRSS/ { print $2 }' /proc/1/status") / 1024;
  const time = inside("awk '{ print $14 + $15 }' /proc/1/stat") / 100;
  const table = [
    [docker("image", "inspect", "-f", "{{.Architecture}}", IMAGE).trim(), ""], ["---", "---"],
    ["Image", `${size.toFixed(1)} MB`], ...(ARCHIVE ? [["Download", `${(download() / 1e6).toFixed(1)} MB`]] : []),
    ["Memory when idle", `${memory.toFixed(1)} MB`], ["Processor time after start", `${time.toFixed(2)} s`],
  ].map((row) => `| ${row.join(" | ")} |\n`).join("");
  console.log(table);
  if (GITHUB_STEP_SUMMARY) appendFileSync(GITHUB_STEP_SUMMARY, table);
  assert.ok(size < 45 && memory < 10 && time < 1);
});
