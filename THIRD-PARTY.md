# Third-party software in the image

The programs below are separate executables that the server starts. Their licences are next to this file in the image,
in `/usr/share/licenses/alass-dashboard`.

| Program | Version | Licence | Source |
| --- | --- | --- | --- |
| [alass](https://github.com/kaegi/alass) | 2.0.0, unmodified | GPL-3.0 | https://crates.io/crates/alass-cli/2.0.0 |
| [FFmpeg](https://ffmpeg.org) | 9.0.3, unmodified, built with the options in the `Dockerfile` | LGPL-2.1-or-later | https://ffmpeg.org/releases/ffmpeg-9.0.3.tar.xz |
| [whisper.cpp](https://github.com/ggml-org/whisper.cpp) | 1.9.6, linked into the transcriber | MIT | https://github.com/ggml-org/whisper.cpp/tree/v1.9.6 |

Also included: the [Silero VAD](https://github.com/snakers4/silero-vad) model (MIT) and the
[Onest](https://github.com/simpals/onest) typeface (OFL-1.1). The Whisper speech models (MIT) are downloaded from
[Hugging Face](https://huggingface.co/ggerganov/whisper.cpp) when they are first needed.

The matching of speech activity in `server/src/engine/speech.rs` follows
[ffsubsync](https://github.com/smacke/ffsubsync) (MIT).
