# Reference cases

`tests/parity.rs` compares the engine with the tools it replaced: the transcript matcher that used to be
`hook/asrfix.py` and [ffsubsync](https://github.com/smacke/ffsubsync) 0.5.1. Their answers are in `cases.json`.

| File | What it is |
| --- | --- |
| `<language>.plain.srt` | the film's own subtitle |
| `<language>.<error>.srt` | the same with a known error: late, early, a cut at 5:00, several cuts, another frame rate, drift |
| `film.words` | transcript of the film, `start<TAB>end<TAB>word` |
| `film.speech` | speech activity of the film as ffsubsync hears it, one bit per 10 ms |

The film is [Tears of Steel](https://mango.blender.org) by the Blender Foundation, licensed under
[CC BY 3.0](https://creativecommons.org/licenses/by/3.0/). `e2e/media/film.mkv` holds its sound at a low bitrate next
to a black picture, with the sound starting 0.834 s late. `en.srt` and `de.srt` next to it are made from `film.words` and
the German subtitle, with a line for every four words.
