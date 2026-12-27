# alass-dashboard

Re-times the subtitles [Bazarr](https://www.bazarr.media) downloads so they match the speech in the video, and shows
what it did in a web dashboard. Everything runs in one small container.

- **New downloads are synced by themselves.** Bazarr calls the dashboard after each download.
- **It listens to the film.** Lines are matched to a transcript of the speech. Where that isn't possible, they are
  aligned with a subtitle that fits, or with speech activity.
- **It leaves good subtitles alone**, and doesn't touch a subtitle when no correction is good enough.
- **Every change can be undone.** Earlier versions are kept for 60 days and can be put back.
- **Bad subtitles can be replaced.** Bazarr looks for another one, and the old one is kept until it has arrived.
- **Problems can be fixed in one go.** Sync or replace every subtitle that is still off or failed, in all libraries.
- **It tells how long the queue will take**, judged by earlier tasks.
- **It works with several Bazarrs**, for example one for 1080p and one for 4K.

## How light it is

| | amd64 | arm64 |
| --- | --- | --- |
| Download | 25.2 MB | 21.2 MB |
| Image on disk | 58.7 MB | 43.9 MB |
| Memory when idle | 6.5 MB | 5.8 MB |

When idle, one process runs and waits. ffmpeg, alass and the transcriber are only started for a job and end with it.
The speech model (82 MB for `base`) is downloaded when it is first needed.

## Install

```yaml
services:
  alass-dashboard:
    image: ghcr.io/flikzzio/alass-dashboard:latest
    container_name: alass-dashboard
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

`PUID` and `PGID` are the user and group that own your media. The image is made for amd64 and arm64, and can also be
pinned to a version such as `2.0.0` or `2.0`.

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

### Unraid

Search for **alass-dashboard** in **Apps**. If it isn't there, run this in Unraid's terminal, then choose
**alass-dashboard** under **Docker, Add Container, Template**:

```sh
wget -O /boot/config/plugins/dockerMan/templates-user/my-alass-dashboard.xml https://raw.githubusercontent.com/flikzzio/alass-dashboard/main/unraid/alass-dashboard.xml
```

Set **Media** to the folder that holds your shows and movies. The user and group are already 99 and 100, as usual on
Unraid. Then go on with step 2 above.

### Build it yourself

Replace the `image` line with this one. The first build takes 5 to 15 minutes, as it compiles ffmpeg, alass and
whisper.cpp for your machine.

```yaml
    build: https://github.com/flikzzio/alass-dashboard.git
```

## Settings

| Variable | Default | |
| --- | --- | --- |
| `PUID`, `PGID` | `1000` | User and group for all files |
| `UMASK` | | For example `002` |
| `AUTH_PASSWORD` | | Turns on the login |
| `AUTH_USERNAME` | `admin` | |
| `ALLOWED_HOSTS` | | Names under which the dashboard may be opened, separated by commas, see [Security](#security) |
| `SPEECH_MODEL` | `base` | `tiny`, `base`, `small`, `medium`, `large-v3-turbo`, or `off` to only use speech activity |
| `SPEECH_THREADS` | up to 3 | Processor cores for transcribing |
| `SPEECH_BEAM` | `5` | 1 to 8. `1` is faster and needs less memory, but is a little less exact |
| `SYNC_WORKERS` | `1` | Subtitles synced at the same time, up to 16 |
| `CATCH_UP_MINUTES` | `15` | How often to look for missed downloads, `0` turns it off |
| `BACKUP_DAYS` | `60` | How long earlier versions are kept |
| `PORT` | `8899` | The port inside the container |

| Volume | |
| --- | --- |
| `/config` | The database, the backups, the transcripts and the speech model |
| `/media` | Your shows and movies. It has to be writable, as subtitles are changed in place |

An empty variable counts as not set. Times are shown in your browser's time zone, so there is no `TZ`.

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

- The old subtitle is kept until another one has arrived. Bazarr itself deletes the file when it bans a version, and
  the dashboard puts it back within a moment. If nothing else is found, the old one stays as it was.
- Banned versions stay banned in Bazarr, even if the old file was kept or is put back later.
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
| `server/` | The server and the sync engine: Rust, axum, tokio and SQLite |
| `web/` | The interface: TypeScript, React and Vite |
| `transcriber/` | A small C++ program around whisper.cpp and Silero VAD that prints words and their times |
| `e2e/` | Tests that run against the finished container, with Node |
| `unraid/` | The template for Unraid |

```sh
cd server && cargo test
cd web && npm install && npm run dev     # expects a server on port 8899
docker build -t alass-dashboard:test .
```

Outside the container, `CONFIG_DIR`, `WEB_DIR`, `FFMPEG`, `FFPROBE`, `ALASS`, `TRANSCRIBER` and `VAD_MODEL` tell the
server where its parts are.

[`build.yml`](.github/workflows/build.yml) shows how the end-to-end tests are started. For a version tag such as
`v2.0.0`, which has to match `server/Cargo.toml`, it also publishes the image once all tests have passed. The run keeps
the source of alass and FFmpeg as an artifact named `source`, to be attached to the release.

## License

MIT. The image also contains alass (GPL-3.0), FFmpeg (LGPL-2.1) and whisper.cpp (MIT), see
[THIRD-PARTY.md](THIRD-PARTY.md).
