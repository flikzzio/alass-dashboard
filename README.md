<div align="center">

<img src="web/public/favicon.svg" width="80" alt="">

# alass-dashboard

**Re-times the subtitles [Bazarr](https://www.bazarr.media) downloads to the speech in the video.**<br>
One small container with a web dashboard.

[![Release](https://img.shields.io/github/v/release/flikzzio/alass-dashboard?style=flat-square&labelColor=1d2326&color=ffd24a)](https://github.com/flikzzio/alass-dashboard/releases)
[![Tests](https://img.shields.io/github/actions/workflow/status/flikzzio/alass-dashboard/build.yml?branch=main&label=tests&style=flat-square&labelColor=1d2326)](https://github.com/flikzzio/alass-dashboard/actions/workflows/build.yml)
[![Image size](https://img.shields.io/badge/image-16_MB-ffd24a?style=flat-square&labelColor=1d2326&logo=docker&logoColor=white)](https://github.com/flikzzio/alass-dashboard/pkgs/container/alass-dashboard)
[![License](https://img.shields.io/github/license/flikzzio/alass-dashboard?style=flat-square&labelColor=1d2326&color=ffd24a)](LICENSE)
![Rust](https://img.shields.io/badge/Rust-1d2326?style=flat-square&logo=rust&logoColor=ffd24a)
![React and TypeScript](https://img.shields.io/badge/React_%2B_TypeScript-1d2326?style=flat-square&logo=react&logoColor=ffd24a)

[Features](#features) ·
[Quick start](#quick-start) ·
[Unraid](#unraid) ·
[Configuration](#configuration) ·
[How it works](#how-it-works) ·
[Security](#security)

<br>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/overview-dark.png">
  <img src="docs/overview-light.png" width="860" alt="The overview: how many subtitles are in sync, the last 30 days, how far off they were, and the latest results">
</picture>

<sub>A demo library of open films</sub>

</div>

## At a glance

| Measured | amd64 | arm64 |
| --- | ---: | ---: |
| Download | 16.3 MB | 14.5 MB |
| Image on disk | 36.2 MB | 29.5 MB |
| Memory when idle | 5.4 MB | 4.8 MB |
| Memory of the transcriber, only while it runs | 283 MB | 282 MB |

- **One container.** No database server, no sidecars. The backend is Rust, the interface React and TypeScript.
- **One process when idle.** ffmpeg, alass and the transcriber start for a job and end with it, which frees their memory.
- **Transcribes locally.** Speech is transcribed on your own processor. The model (82 MB for `base`) is downloaded once,
  when it is first needed.

<sub>Measured in the tests of this image. The transcriber's peak is for the `base` model with three threads, as set by
default. Larger models need more.</sub>

## Features

**Syncing**

- **Automatic.** Bazarr calls the dashboard after each download. Calls that got lost are caught up from its history.
- **By the speech itself.** Lines are matched to a transcript, then to a subtitle that fits, then to speech activity.
- **Careful.** Good subtitles are left alone, and so is one that no correction makes clearly better.
- **More than a shift.** Corrects a wrong start, cuts and another frame rate.

**Fixing**

- **Safe replacing.** The old subtitle is backed up and kept until Bazarr has found another one.
- **Everything can be undone.** Earlier versions are kept for 60 days and can be put back.
- **Problems in one go.** Sync or replace every subtitle that is still off or failed.

**Keeping track**

- **Live queue** with progress and the time left for every job.
- **Several Bazarrs**, for example one for 1080p and one for 4K, each as its own library.
- **History and reasons.** Each result says how far off the subtitle was, how it was fixed and what else was tried.

<div align="center">
<br>
<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/queue-dark.png">
  <img src="docs/queue-light.png" width="860" alt="The queue: a running sync with its progress, and the time left for each job">
</picture>
</div>

## Quick start

**1. Start the container.** Save this as `docker-compose.yml`, set your media folder, and run `docker compose up -d`.

```yaml
services:
  alass-dashboard:
    image: ghcr.io/flikzzio/alass-dashboard:latest
    container_name: alass-dashboard
    environment:
      PUID: 1000                    # the user and group that own your media
      PGID: 1000
    volumes:
      - ./config:/config
      - /path/to/media:/media       # the folder that holds your shows and movies
    ports:
      - 8899:8899
    restart: unless-stopped
    read_only: true
    tmpfs: /tmp
    security_opt: ["no-new-privileges:true"]
    cap_drop: [ALL]
    cap_add: [CHOWN, DAC_OVERRIDE, SETGID, SETUID]
```

**2. Connect Bazarr.** Open `http://YOUR-SERVER:8899` and enter Bazarr's address and API key. The dashboard suggests which
folder in `/media` belongs to which folder in Bazarr.

**3. Let Bazarr call the dashboard.** Copy the command from **Settings, Sync new downloads** into Bazarr under **Settings,
Subtitles, Custom Post-Processing**, and turn off Bazarr's own subtitle synchronization. It looks like this:

```sh
curl -sS -m 10 -H "X-Api-Key: KEY" http://YOUR-SERVER:8899/api/hooks/bazarr/home --data-raw {{episode}} --data-raw {{subtitles}}
```

> [!TIP]
> More than one Bazarr? Add a library for each in **Settings**. Every library has its own command, so don't use one for
> two Bazarrs.

<details>
<summary><b>Build it from source instead</b></summary>

<br>

Replace the `image` line with this one. The first build takes 5 to 15 minutes, as it compiles ffmpeg, alass and
whisper.cpp for your machine (amd64 or arm64).

```yaml
    build: https://github.com/flikzzio/alass-dashboard.git
```

</details>

## Unraid

**From Community Applications:** search for **alass-dashboard** under **Apps**.

**By hand**, if it isn't listed there: run this in Unraid's terminal, then pick **alass-dashboard** under **Docker, Add
Container, Template**.

```sh
wget -O /boot/config/plugins/dockerMan/templates-user/my-alass-dashboard.xml https://raw.githubusercontent.com/flikzzio/alass-dashboard/main/unraid/alass-dashboard.xml
```

| Field | Value |
| --- | --- |
| Media | The folder that holds your shows and movies, for example `/mnt/user/media` |
| Port | `8899` |
| Appdata | `/mnt/user/appdata/alass-dashboard` |
| PUID, PGID | `99` and `100`, as usual on Unraid |

Then go on with step 2 of the [quick start](#quick-start).

> [!NOTE]
> Leave **Use Tailscale** off. Unraid would install Tailscale with the image's package manager, and this image has none. With
> the Tailscale plugin on the server itself, the dashboard is reachable at the server's Tailscale IP address.

## Configuration

Libraries are set up in the dashboard. Everything else is an environment variable, and all of them are optional.

| Variable | Default | Description |
| --- | --- | --- |
| `PUID`, `PGID` | `1000` | User and group for all files |
| `UMASK` | | Permissions that new files don't get, for example `002` |
| `AUTH_PASSWORD` | | Turns on the login |
| `AUTH_USERNAME` | `admin` | Name for the login, only used with a password |
| `ALLOWED_HOSTS` | | Names under which the dashboard may be opened, separated by commas. See [Security](#security) |
| `SPEECH_MODEL` | `base` | `tiny`, `base`, `small`, `medium`, `large-v3-turbo`, or `off` to only use speech activity |
| `SPEECH_THREADS` | up to 3 | Processor cores for transcribing |
| `SPEECH_BEAM` | `5` | 1 to 8. `1` is faster and needs less memory, but is a little less exact |
| `SYNC_WORKERS` | `1` | Subtitles synced at the same time, up to 16 |
| `CATCH_UP_MINUTES` | `15` | How often to look for missed downloads of the last 30 days. `0` turns it off |
| `BACKUP_DAYS` | `60` | How long earlier versions are kept |
| `PORT` | `8899` | Port inside the container |

| Volume | Description |
| --- | --- |
| `/config` | Database, backups, transcripts and the speech model |
| `/media` | Your shows and movies. It has to be writable, as subtitles are changed in place |

An empty variable counts as not set. Times are shown in your browser's time zone, so there is no `TZ`.

## How it works

```mermaid
flowchart LR
    A[New subtitle] --> B{In the spoken<br>language?}
    B -- yes --> C[Match its words<br>with the transcript]
    B -- no --> D[Align it with a subtitle<br>that fits the speech]
    C -- too few match --> E[Compare it with<br>speech activity]
    D -- too few match --> E
    C --> F([Keep the<br>better timing])
    D --> F
    E --> F
```

The audio is transcribed once per video, with the time of every word. Later syncs of the same video reuse it. If the
speech model can't be downloaded, syncs wait and try again for up to a day.

<details>
<summary><b>The steps and thresholds in detail</b></summary>

<br>

1. The default audio track is transcribed. If none or several are marked as default, it is the one with the most
   channels.
2. A subtitle in the spoken language is matched line by line with these words. It is accepted when at least 20 lines and a
   quarter of them all match. This corrects a wrong start, cuts of 0.4 s or more, and another frame rate. It is also tried
   when the file's name doesn't tell the language, as in `Film.srt`.
3. A subtitle in another language is aligned with one in the spoken language, either next to the video or inside it, after
   that one has been matched to the speech. If there is none, the transcript itself takes its place. At least 20 lines and
   usually 40% of them all have to match.
4. If too few lines match, the subtitle is compared with speech activity in sections of eight minutes. A section is off
   when it is more than 1 s from the speech. A correction is only used when fewer sections are off, or the typical distance
   is more than 0.05 s smaller.

If no line would move by 0.1 s or more, the subtitle counts as in sync and the file isn't touched. If the best correction
is still off, it is thrown away.

Forced subtitles skip steps 2 and 3. Pictures (PGS, VobSub) can't be synced.

</details>

### Replacing subtitles

**Sync again** tries all subtitles that are still off or failed once more, for example after an update or with a better
speech model. **Replace all** has Bazarr ban the current versions and look for others, which are then synced. In
**Activity**, the same buttons only take what matches your search and library.

> [!NOTE]
> Bazarr itself deletes the file when it bans a version. The dashboard has a backup by then and puts the file back within a
> moment. If nothing else is found, the old subtitle stays as it was. Banned versions stay banned in Bazarr either way.

<details>
<summary><b>What is left out, cancelling, and the time left</b></summary>

<br>

- A subtitle with work in the queue is left out, and so is one whose show or movie Bazarr doesn't know.
- **Cancel all** in the queue stops the work in every library. Subtitles that have already been replaced are still synced.
- After a crash or a restart, a subtitle that is missing is put back and the queue goes on.
- The time left is judged by the last 20 tasks of each kind. Nothing is shown until there have been three.

</details>

## Security

- Changing anything takes a session and a matching CSRF token. The webhook takes its own key, which you can renew in
  **Settings**. API keys never leave the server.
- Without a password, the dashboard only answers to IP addresses and local names, so that a website can't reach it through
  a DNS trick. Set `ALLOWED_HOSTS=subs.example.com` when you open it under a public name.
- The container has a read-only file system and only the rights it needs to hand `/config` over to `PUID` and `PGID`. Then
  the server runs as that user. An update doesn't change the options of a container that already exists: add those of the
  [compose file](docker-compose.yml) to yours, or `ExtraParams` of the [template](unraid/alass-dashboard.xml) to **Extra
  Parameters** on Unraid.

> [!IMPORTANT]
> Without `AUTH_PASSWORD`, anyone in your network can use the dashboard. Set one if it can be reached from outside.

## More

<details>
<summary><b>Moving from the old scripts</b></summary>

<br>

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

</details>

<details>
<summary><b>Development</b></summary>

<br>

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
IMAGE=alass-dashboard:test node --test e2e/     # on Linux, with a complete ffmpeg to compare with
```

Outside the container, `CONFIG_DIR`, `WEB_DIR`, `FFMPEG`, `FFPROBE`, `ALASS`, `TRANSCRIBER` and `VAD_MODEL` tell the server
where its parts are.

[`build.yml`](.github/workflows/build.yml) tests every push, unless the same code has been tested before. For a version tag
such as `v2.1.0`, which has to match `server/Cargo.toml`, it publishes the images that were tested. Every run also keeps
the source of alass and FFmpeg for a week as an artifact named `source`, to be attached to a release that has other
versions of them than the last one.

</details>

## License

[MIT](LICENSE). The image also contains alass (GPL-3.0), FFmpeg (LGPL-2.1) and whisper.cpp (MIT), see
[THIRD-PARTY.md](THIRD-PARTY.md).
