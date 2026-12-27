// The image has its own small build of ffmpeg. This compares it with the complete one on this machine:
//   IMAGE  the image to test
import { test, before, after } from "node:test";
import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

const IMAGE = process.env.IMAGE;
const skip = !IMAGE;
let folder;

function run(command, args) {
  const r = spawnSync(command, args, { maxBuffer: 1 << 26 });
  assert.equal(r.status, 0, `${command} ${args.join(" ")}\n${r.stderr}`);
  return r.stdout;
}
const inImage = (tool, args) => run("docker", ["run", "--rm", "-v", `${folder}:/samples`, "-w", "/samples", IMAGE, tool, ...args]);
const here = (tool, args) => run(tool, args.map((a) => (a.startsWith("sample.") ? join(folder, a) : a)));

const FIELDS = ["-v", "error", "-of", "json", "-show_entries", "stream=index,codec_type,codec_name,channels,start_time:format=duration"];
const DECODE = (file) => ["-nostdin", "-v", "error", "-i", file, "-map", "0:a:0", "-vn", "-sn", "-ac", "1", "-ar", "16000", "-f", "s16le", "-"];

const SURROUND = ["-ac", "6"];
const CASES = [
  // [file, video, audio options, subtitle codec]
  ["sample.h264-ac3.mkv", "libx264", ["ac3", ...SURROUND], "srt"],
  ["sample.hevc-eac3.mkv", "libx265", ["eac3", ...SURROUND], "ass"],
  ["sample.h264-dts.mkv", "libx264", ["dca", "-strict", "-2", ...SURROUND]],
  ["sample.h264-truehd.mkv", "libx264", ["truehd", "-strict", "-2", ...SURROUND]],
  ["sample.h264-flac.mkv", "libx264", ["flac"]],
  ["sample.h264-opus.mkv", "libx264", ["libopus", ...SURROUND, "-mapping_family", "1"]],
  ["sample.h264-pcm.mkv", "libx264", ["pcm_s24le"]],
  ["sample.mpeg4-vorbis.mkv", "mpeg4", ["vorbis", "-strict", "-2", "-ac", "2"]],
  ["sample.h264-aac.mp4", "libx264", ["aac", ...SURROUND], "mov_text"],
  ["sample.hevc-alac.mp4", "libx265", ["alac"]],
  ["sample.h264-ac3.ts", "libx264", ["ac3"]],
  ["sample.mpeg2-mp2.mpg", "mpeg2video", ["mp2"]],
  ["sample.mpeg4-mp3.avi", "mpeg4", ["libmp3lame"]],
  ["sample.wmv.wmv", "wmv2", ["wmav2"]],
  ["sample.vp9-opus.webm", "libvpx-vp9", ["libopus"], "webvtt"],
];

before(() => {
  if (skip) return;
  folder = mkdtempSync(join(tmpdir(), "formats-"));
  writeFileSync(join(folder, "lines.srt"), "1\n00:00:00,500 --> 00:00:01,200\nOne – čtyři\n\n2\n00:00:02,000 --> 00:00:03,000\nTwo\nlines\n");
});
after(() => folder && rmSync(folder, { recursive: true, force: true }));

for (const [file, video, audio, subtitle] of CASES) {
  test(file.slice(7), { skip }, () => {
    here("ffmpeg", [
      "-nostdin", "-v", "error", "-y", "-f", "lavfi", "-i", "testsrc=s=320x240:r=25:d=4", "-itsoffset", "0.6", "-f", "lavfi", "-i", "sine=440:r=48000:d=3",
      ...(subtitle ? ["-i", join(folder, "lines.srt")] : []), "-map", "0:v", "-map", "1:a", ...(subtitle ? ["-map", "2:s", "-c:s", subtitle] : []),
      "-c:v", video, "-c:a", ...audio, file,
    ]);
    const [want, got] = [here("ffprobe", [...FIELDS, file]), inImage("ffprobe", [...FIELDS, file])].map((o) => JSON.parse(o));
    assert.equal(got.streams.length, want.streams.length);
    for (const [i, w] of want.streams.entries()) {
      const g = got.streams[i];
      assert.deepEqual([g.codec_type, g.codec_name, g.channels], [w.codec_type, w.codec_name, w.channels]);
    }
    // how much later the sound starts than the picture
    const delay = ({ streams: [v, a] }) => a.start_time - v.start_time;
    assert.ok(Math.abs(delay(got) - delay(want)) < 0.03, `the sound starts ${delay(got)} s late instead of ${delay(want)} s`);

    const [a, b] = [here("ffmpeg", DECODE(file)), inImage("ffmpeg", DECODE(file))].map((o) => new Int16Array(o.buffer.slice(o.byteOffset, o.byteOffset + (o.length & ~1))));
    assert.ok(Math.abs(a.length - b.length) < 1600, `${b.length} samples instead of ${a.length}`);
    const loudness = (s) => Math.sqrt(s.reduce((n, x) => n + x * x, 0) / s.length);
    assert.ok(loudness(b) > 100 && Math.abs(loudness(b) / loudness(a) - 1) < 0.1, `loudness ${loudness(b)} instead of ${loudness(a)}`);

    if (subtitle) {
      const extract = ["-nostdin", "-v", "error", "-i", file, "-map", "0:2", "-c:s", "srt", "-f", "srt", "-"];
      const text = inImage("ffmpeg", extract).toString();
      assert.match(text, /00:00:00,500 --> 00:00:01,200/);
      assert.match(text, /One – čtyři[^]*Two\r?\nlines/);
    }
  });
}

test("the default audio track is told apart from one with more channels", { skip }, () => {
  here("ffmpeg", [
    "-nostdin", "-v", "error", "-y", "-f", "lavfi", "-i", "sine=440:r=48000:d=1", "-map", "0:a", "-map", "0:a", "-c:a", "ac3", "-ac:a:1", "6",
    "-disposition:a:0", "default", "-disposition:a:1", "0", "sample.dub.mkv",
  ]);
  const shown = inImage("ffprobe", ["-v", "error", "-of", "json", "-show_entries", "stream=channels:stream_disposition=default,forced", "sample.dub.mkv"]);
  assert.deepEqual(JSON.parse(shown).streams.map((s) => [s.channels, s.disposition.default]), [[1, 1], [6, 0]]);
});
