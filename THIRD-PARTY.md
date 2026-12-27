# Third-party software in the image

The programs below are separate executables that the server starts. Their licences are next to this file in the image,
in `/usr/share/licenses/alass-dashboard`.

| Program | Version | Licence | Source |
| --- | --- | --- | --- |
| [alass](https://github.com/kaegi/alass) | 2.0.0, unmodified | GPL-3.0 | [with all its crates](https://github.com/flikzzio/alass-dashboard/releases/download/v2.0.0/alass-cli-2.0.0-source.tar.gz), [crates.io](https://crates.io/crates/alass-cli/2.0.0) |
| [FFmpeg](https://ffmpeg.org) | 9.0.3, unmodified | LGPL-2.1-or-later | [our copy](https://github.com/flikzzio/alass-dashboard/releases/download/v2.0.0/ffmpeg-9.0.3.tar.xz), [ffmpeg.org](https://ffmpeg.org/releases/ffmpeg-9.0.3.tar.xz) |
| [whisper.cpp](https://github.com/ggml-org/whisper.cpp) | 1.9.6 with two changes, for [less memory](https://github.com/flikzzio/alass-dashboard/blob/main/transcriber/encoder.patch) and for [a smaller image](https://github.com/flikzzio/alass-dashboard/blob/main/transcriber/variants.patch), linked into the transcriber | MIT | https://github.com/ggml-org/whisper.cpp/tree/v1.9.6 |

The [`Dockerfile`](https://github.com/flikzzio/alass-dashboard/blob/main/Dockerfile) has the commands and options they
are built with. `docker build --target source -o source .` collects the source of alass and FFmpeg again.

Also included:

- The [Silero VAD](https://github.com/snakers4/silero-vad) model (MIT) and the
  [Onest](https://github.com/simpals/onest) typeface (OFL-1.1).
- The Rust crates in the server and in alass, listed with their licences in `server-crates.txt` and
  `alass-crates.txt`, and the packages of the web interface, listed in `web.md`.
- [musl](https://musl.libc.org) (MIT, Copyright © 2005-2020 Rich Felker, et al.), linked into the server and alass and
  used by the other programs as a library, as is [zlib](https://zlib.net) (Zlib) by FFmpeg.
- A few packages of [Alpine Linux](https://alpinelinux.org) 3.25, among others BusyBox (GPL-2.0) and libstdc++ (GPL-3.0
  with the GCC runtime library exception). Alpine publishes the
  [source of its packages](https://gitlab.alpinelinux.org/alpine/aports/-/tree/3.25-stable).

The Whisper speech models (MIT) are not in the image. They are downloaded from
[Hugging Face](https://huggingface.co/ggerganov/whisper.cpp) when they are first needed.

The matching of speech activity in `server/src/engine/speech.rs` follows
[ffsubsync](https://github.com/smacke/ffsubsync) (MIT).
