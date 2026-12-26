#!/bin/bash
# Delete cache files that belong to videos that no longer exist (deleted, or replaced by a file with a different
# size: the cache key is md5 of "<file name> <size>"), and are older than 7 days.
# Folders: the ASR transcripts (asr/cache) and the hook's cache in each Bazarr tools folder (refcache).
# Every file there starts with the 32-character key of its video. Run daily (Unraid User Scripts, "prune-subsync-cache").
# Usage: prune-cache.sh [--dry-run]
APP=${APP:-/mnt/user/appdata}
MEDIA=${MEDIA:-/mnt/user/data/Media}
LOG=$APP/bazarr/tools/prune-cache.log
DRY=""; [ "$1" = "--dry-run" ] && DRY=1

LIVE=$(mktemp)
trap 'rm -f "$LIVE"' EXIT
find "$MEDIA" -type f \( -iname '*.mkv' -o -iname '*.mp4' -o -iname '*.avi' -o -iname '*.m4v' -o -iname '*.ts' \
    -o -iname '*.mov' -o -iname '*.wmv' \) -printf '%f\t%s\n' 2>/dev/null |
    while IFS=$'\t' read -r name size; do printf '%s %s\n' "$name" "$size" | md5sum | cut -c1-32; done | sort -u > "$LIVE"
n=$(wc -l < "$LIVE")
if [ "$n" -lt 50 ]; then
    echo "$(date '+%F %T') abort: only $n videos found under $MEDIA, nothing deleted" >> "$LOG"
    exit 1
fi

gone=0; bytes=0
for dir in $APP/asr/cache $APP/bazarr/tools/refcache $APP/bazarr-4k/tools/refcache $APP/bazarr-anime/tools/refcache; do
    [ -d "$dir" ] || continue
    while IFS= read -r -d '' f; do
        k=$(basename "$f"); k=${k:0:32}
        grep -qxF "$k" "$LIVE" && continue
        sz=$(stat -c %s "$f"); bytes=$((bytes + sz)); gone=$((gone + 1))
        [ -z "$DRY" ] && rm -f "$f"
    done < <(find "$dir" -maxdepth 1 -type f -regextype posix-extended -regex '.*/[0-9a-f]{32}\..*' -mtime +7 -print0)
done
verb="deleted"; [ -n "$DRY" ] && verb="dry run, would delete"
echo "$(date "+%F %T") $verb $gone files ($((bytes / 1048576)) MB) of videos that no longer exist; $n videos live" | tee -a "$LOG"
