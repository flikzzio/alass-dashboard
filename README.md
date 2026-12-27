# alass-dashboard

Re-times the subtitles [Bazarr](https://www.bazarr.media) downloads so they match the speech in the video, and shows
what it did in a web dashboard. Everything runs in one small container.

- **New downloads are synced by themselves.** Bazarr calls the dashboard after each download.
- **It listens to the film.** Lines are matched to a transcript of the speech. Where that isn't possible, they are
  aligned with a subtitle that fits, or with speech activity.
- **It leaves good subtitles alone**, and doesn't touch a subtitle when no correction is good enough.
- **Every change can be undone.** The earlier version is kept for 60 days.
- **Problems can be fixed in one go.** Sync or replace every subtitle that is still off or failed, in all libraries.
- **It does next to nothing when idle.** Decoding and transcribing run in separate processes that end with the job.

## Install

```yaml
services:
  alass-dashboard:
    build: https://github.com/flikzzio/alass-dashboard.git
    environment:
      PUID: 1000
      PGID: 1000
    volumes:
      - ./config:/config
      - /path/to/media:/media
    ports:
      - 8899:8899
    restart: unless-stopped
```

`PUID` and `PGID` are the user and group that own your media (99 and 100 on Unraid). The first build takes 5 to 15
minutes, as it compiles ffmpeg, alass and whisper.cpp for your machine's architecture (amd64 or arm64).

1. Start it with `docker compose up -d` and open `http://YOUR-SERVER:8899`.
2. Enter Bazarr's address and API key. The dashboard suggests which folder in `/media` belongs to which folder in
   Bazarr; correct it if needed. Run more than one Bazarr? Add a library for each in **Settings**.
3. Copy the command from **Settings, Sync new downloads** into Bazarr under **Settings, Subtitles, Custom
   Post-Processing**, and turn off Bazarr's own subtitle synchronization. Every library has its own command, so
   don't use one for two Bazarrs. It looks like this:

   ```
   curl -sS -m 10 -H "X-Api-Key: KEY" http://YOUR-SERVER:8899/api/hooks/bazarr/home --data-raw {{episode}} --data-raw {{subtitles}}
   ```

If a call doesn't get through, for example during an update, the dashboard finds the download in Bazarr's history a
few minutes later.

## Settings

| Variable | Default | |
| --- | --- | --- |
| `PUID`, `PGID` | `1000` | User and group for all files |
| `UMASK` | | For example `002` |
| `AUTH_PASSWORD` | | Turns on the login |
| `AUTH_USERNAME` | `admin` | |
| `ALLOWED_HOSTS` | | Names under which the dashboard may be opened, see [Security](#security) |
| `SPEECH_MODEL` | `base` | `tiny`, `base`, `small`, `medium`, `large-v3-turbo`, or `off` to only use speech activity |
| `SPEECH_THREADS` | up to 3 | Processor cores for transcribing |
| `SPEECH_BEAM` | `5` | `1` is faster and needs less memory, but is a little less exact |
| `SYNC_WORKERS` | `1` | Subtitles synced at the same time |
| `CATCH_UP_MINUTES` | `15` | How often to look for missed downloads, `0` turns it off |
| `BACKUP_DAYS` | `60` | How long earlier versions are kept |
| `PORT` | `8899` | |

`/config` holds the database, the backups, the transcripts and the speech model, which is downloaded when it is first
needed (82 MB for `base`).

## How a subtitle is synced

1. The audio track in the original language is transcribed once per video, with the time of every word.
2. A subtitle in the spoken language is matched line by line with these words. This corrects a wrong start, cuts of
   0.4 s or more, and another frame rate. It is also tried when the file's name doesn't tell the language, as in
   `Film.srt`.
3. A subtitle in another language is aligned with one in the spoken language, either next to the video or inside it,
   after that one has been matched to the speech.
4. If too few lines match, the subtitle is compared with speech activity in sections of eight minutes. It is only
   changed when a correction fits clearly better.

Forced subtitles skip steps 2 and 3. Pictures (PGS, VobSub) can't be synced.

## Subtitles with problems

The overview shows how many subtitles are still off or failed right now. **Sync again** tries all of them once more,
for example after an update or with a better speech model. **Replace all** has Bazarr ban the current versions and look
for others, which are then synced. In **Activity** the same buttons only take what matches your search and library.

- The old subtitle stays in place until another one has arrived. Bazarr itself deletes the file when it bans a version,
  so it is put back within a moment. If nothing else is found, the old one is kept as it was, but stays banned.
- A subtitle with work in the queue is left out, and so is one whose show or movie Bazarr doesn't know.
- **Cancel all** in the queue stops the work in every library. Subtitles that have already been replaced are still
  synced.

The queue tells how much time is left, judged by the last 20 tasks of each kind. It says nothing until there have been
three.

## Security

Changing anything takes a session and a matching CSRF token, and the webhook takes its own key, which you can renew in
Settings. API keys never leave the server.

Without `AUTH_PASSWORD`, anyone in your network can use the dashboard. It then only answers to IP addresses and local
names, so that a website can't reach it through a DNS trick. Set `ALLOWED_HOSTS=subs.example.com` when you open it
under a public name, and set a password if it can be reached from outside.

## Moving from the old scripts

1. Set up the container as above, with one library for each of your Bazarr instances.
2. Replace `/config/tools/alass-pp.sh …` in every Bazarr with the new command.
3. To keep your history, import each `alass-pp.log` under **Settings, History from the old version**.
4. To save transcribing everything again, copy the `*.words` files from the old cache folders into `config/cache`.
5. Remove the old containers and the `tools` folders.

| Before | Now |
| --- | --- |
| `BAZARR_1080P`, `BAZARR_4K`, `BAZARR_ANIME` | Libraries in Settings |
| `ASR_MODEL` | `SPEECH_MODEL` |
| `ASR_THREADS` | `SPEECH_THREADS` |

## Development

| Folder | |
| --- | --- |
| `server/` | The server and the sync engine, in Rust |
| `web/` | The interface, in React |
| `transcriber/` | A small program around whisper.cpp that prints words and their times |
| `e2e/` | Tests that run against the finished container |

```sh
cd server && cargo test
cd web && npm install && npm run dev     # expects a server on port 8899
docker build -t alass-dashboard:test .
```

[`build.yml`](.github/workflows/build.yml) shows how the end-to-end tests are started.

## License

MIT. The image also contains alass (GPL-3.0), FFmpeg (LGPL-2.1) and whisper.cpp (MIT), see
[THIRD-PARTY.md](THIRD-PARTY.md).
