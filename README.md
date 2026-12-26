# alass-dashboard

Re-times the subtitles Bazarr downloads so they match the speech in the video, and shows the results in a
Sonarr-style web dashboard.

| Folder | What it is |
|---|---|
| `hook/` | `alass-pp.sh`, a Bazarr post-processing script. It uses a speech transcript when it can, and otherwise [alass](https://github.com/kaegi/alass) and [ffsubsync](https://github.com/smacke/ffsubsync). The original subtitle is backed up before it is replaced. |
| `asr/` | A small [faster-whisper](https://github.com/SYSTRAN/faster-whisper) service that returns word timings for a video. |
| `dashboard/` | Web UI: sync status per show, episode and movie, with re-sync and re-download buttons. |

## Layout it expects

The dashboard has three libraries, each backed by its own Bazarr instance:

| Library | Bazarr folder | TV | Movies |
|---|---|---|---|
| 1080p | `bazarr` | `Media/TV-Shows/1080p` | `Media/Movies/1080p` |
| 4K | `bazarr-4k` | `Media/TV-Shows/4K` | `Media/Movies/4K` |
| Anime | `bazarr-anime` | `Media/Anime` | `Media/Movies/Anime` |

Inside Bazarr, TV is mounted at `/tv` and movies at `/movies` (`/anime` for anime movies). To change any of this,
edit `INSTANCES` at the top of `dashboard/server.py` and the volumes in `docker-compose.yml`.

## Setup

1. For each Bazarr instance, create a `tools` folder in its appdata folder. With `<appdata>/bazarr` mounted at
   `/config`, that is `<appdata>/bazarr/tools`, seen by Bazarr as `/config/tools`.
2. Copy `hook/alass-pp.sh` and `hook/asrfix.py` into it, add the Linux `alass` binary from the
   [alass releases](https://github.com/kaegi/alass/releases) as `alass`, and make both `alass` and the script
   executable.
3. Copy `hook/asr.conf.example` there as `asr.conf` and set the address and media paths for that library.
4. In Bazarr, turn on custom post-processing with this command, and turn off Bazarr's own subtitle sync:

   ```
   /config/tools/alass-pp.sh {{episode}} {{subtitles}}
   ```

5. Start the services:

   ```sh
   SERVER_IP=192.0.2.10 MEDIA=/path/to/Media APPDATA=/path/to/appdata docker compose up -d --build
   ```

6. Open `http://SERVER_IP:8899`.

The dashboard reads the Sonarr and Radarr addresses and API keys from each Bazarr `config.yaml`, along with its
path mappings. The keys stay on the server.

`hook/prune-cache.sh` is optional: run it daily to delete cached data for videos that no longer exist. Set `APP`
and `MEDIA` to your folders, and try `--dry-run` first.

## Security

Neither the dashboard nor the speech service has a login. Anyone who can reach the dashboard can start jobs that
change subtitle files. Keep both on your local network.

## License

MIT. alass, ffsubsync and faster-whisper have their own licenses.
