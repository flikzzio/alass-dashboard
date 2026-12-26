#!/bin/sh
# Bazarr post-processing hook: re-time a downloaded subtitle as accurately as possible.
# Usage (Bazarr post-processing command): /config/tools/alass-pp.sh {{episode}} {{subtitles}}
#
# Nothing is trusted blindly, not the subtitle, not the English track inside the video, not another subtitle.
# First choice is a speech transcript of the video (see "1. speech transcript" below), which tells when each line
# is actually spoken. Without a usable one (service down, too few lines match), the speech-activity method:
# The judge is the video's speech, extracted once per video with ffsubsync (cached in tools/refcache). A
# subtitle is measured in ~8-minute sections: ffsubsync finds how far each section is from the speech.
#   bad    - sections more than 1 s off. Some sections can't be measured in any version of the subtitle (music,
#            action, credits), so candidates are compared with each other rather than held to zero.
#   median - the typical distance from the speech
# Audio tracks often start a little after the video (a delay stored in the file, which players honour, e.g.
# 0.834 s); audio pulled out of the file loses it, so every audio measurement and audio-based result is
# corrected by that delay.
# Candidates, the best (fewest bad sections, then lowest median; a tie keeps the original) wins:
#   orig   - the subtitle as it is (kept straight away when no section is off and the median is within 0.3 s)
#   ref    - aligned with alass, section by section and with frame-rate guessing, to the best English reference:
#            the English track inside the video or the English subtitle next to it, as is or corrected by
#            ffsubsync, whichever measures best, and only if it measures well itself
#   ffsync - corrected as a whole by ffsubsync (offset + frame rate)
#   audio  - aligned with alass section by section against the audio
# A candidate is dropped if a block moved by a minute or more or the line count changed.
# The original is backed up before it is replaced. Log: kept=<candidate> err=<median>s bad=<n>/<sections>.
# ALASS_LOG_SUB, when set, is the path written to the log instead of the subtitle's own path.
# Transcript results log kept=asr err=<median distance from the speech>s (was <median move>s) matched=<lines>.

VIDEO="$1"
SUB="$2"
TOOLS="$(dirname "$0")"
ALASS="$TOOLS/alass"
LOG="$TOOLS/alass-pp.log"
BACKUPS="$TOOLS/backups"
CACHE="$TOOLS/refcache"
LOGSUB="${ALASS_LOG_SUB:-$SUB}"

log() { echo "$(date '+%Y-%m-%d %H:%M:%S') $*" >> "$LOG"; }

if [ ! -f "$VIDEO" ] || [ ! -f "$SUB" ]; then
    log "SKIP missing file: video='$VIDEO' sub='$LOGSUB'"
    echo "alass: skipped, missing file"
    exit 0
fi
case "${SUB##*.}" in
    srt) ;;
    *) log "SKIP unsupported format: $LOGSUB"; echo "alass: skipped .${SUB##*.} (only .srt is re-timed)"; exit 0 ;;
esac

# A video still being written (Sonarr copying a remux, which can take an hour) would be transcribed from its
# first minutes only and the subtitle re-timed from that. Wait until the file has not changed for 60 s (last
# write more than a minute ago and the same size 3 s apart); after 90 minutes give up and leave the subtitle alone.
wait_stable() {
    limit=$(( $(date +%s) + 5400 ))
    while [ -f "$VIDEO" ]; do
        s1=$(stat -c %s "$VIDEO"); m=$(stat -c %Y "$VIDEO")
        if [ $(( $(date +%s) - m )) -ge 60 ]; then
            sleep 3
            [ "$(stat -c %s "$VIDEO" 2>/dev/null)" = "$s1" ] && return 0
        fi
        [ "$(date +%s)" -ge "$limit" ] && return 1
        sleep 15
    done
    return 1
}
if ! wait_stable; then
    log "SKIP video still being written or gone: video='$VIDEO' sub='$LOGSUB'"
    echo "alass: skipped, the video is still being written"
    exit 0
fi

# ffsubsync: Bazarr's bundled copy, or one installed for the system python (the dashboard container)
if [ -x /lsiopy/bin/python ] && [ -d /app/bazarr/bin/libs/ffsubsync ]; then
    ffs() { PYTHONPATH=/app/bazarr/bin/libs /lsiopy/bin/python -m ffsubsync.ffsubsync "$@"; }
else
    ffs() { python3 -m ffsubsync.ffsubsync "$@"; }
fi

count_lines() { grep -c -- '-->' "$1"; }
key() { echo "$(basename "$1") $(stat -c %s "$1")" | md5sum | cut -c1-32; }
fresh() { [ -s "$1" ] && [ "$1" -nt "$2" ] && { [ -z "$3" ] || [ "$1" -nt "$3" ]; }; }
lt() { awk -v a="$1" -v b="$2" 'BEGIN { exit !(a + 0 < b + 0) }'; }
# hms 1.62 -> 0:00:01.620, the shift format alass prints
hms() { awk -v x="$1" 'BEGIN { s = ""; if (x < 0) { s = "-"; x = -x }
    printf "%s%d:%02d:%06.3f", s, int(x / 3600), int((x % 3600) / 60), x - int(x / 60) * 60 }'; }

# shift_srt <file> <seconds>: move every line by that much, in place
shift_srt() {
    awk -v d="$2" '
        function ms(t,  a) { split(t, a, /[:,.]/); return ((a[1] * 60 + a[2]) * 60 + a[3]) * 1000 + a[4] }
        function fmt(x) { x = int(x + 0.5); if (x < 0) x = 0
            return sprintf("%02d:%02d:%02d,%03d", int(x / 3600000), int(x / 60000) % 60, int(x / 1000) % 60, x % 1000) }
        / --> / { split($0, p, / --> /); sub(/\r$/, "", p[2]); split(p[2], q, / /)
                  r = fmt(ms(p[1]) + d * 1000) " --> " fmt(ms(q[1]) + d * 1000)
                  for (i = 2; i in q; i++) r = r " " q[i]
                  print r; next }
        { print }' "$1" > "$1.shift" && mv "$1.shift" "$1"
}

# checks <original> <candidate> <shifts>: "" when the candidate passes, else why not
checks() {
    [ -s "$2" ] || { echo "no output"; return; }
    big=$(echo "$3" | tr " " "\n" | grep -E "^-?0?:?[0-9]+:[0-9]{2}:[0-9]{2}" | grep -vE "^-?0:00:" | head -1)
    [ -n "$big" ] && { echo "big shift $big"; return; }
    b=$(count_lines "$1"); a=$(count_lines "$2")
    { [ "$b" -ne "$a" ] || [ "$a" -eq 0 ]; } && { echo "line count $b -> $a"; return; }
    echo ""
}

# run_alass <reference> <input> <output> [options]: sets SHIFTS and RATIO
run_alass() {
    r="$1" i="$2" o="$3"; shift 3
    OUT=$(timeout 1800 "$ALASS" "$@" "$r" "$i" "$o" 2>&1)
    SHIFTS=$(echo "$OUT" | grep -o 'by [-0-9:.]*' | sed 's/by //' | tr '\n' ' ')
    RATIO=$(echo "$OUT" | sed -n "s/.*ratio is \([0-9./]*\).*/\1/p" | head -1)
    [ -z "$RATIO" ] && RATIO=1
}

# ffs_fix <input> <output>: whole-file correction against the speech; sets FOFF (true offset) and FSCALE
ffs_fix() {
    o=$(ffs "$SPEECH" -i "$1" -o "$2" --gss 2>&1)
    FOFF=$(echo "$o" | sed -n 's/.*offset seconds: *\([-0-9.]*\).*/\1/p' | tail -1)
    FSCALE=$(echo "$o" | sed -n 's/.*framerate scale factor: *\([-0-9.]*\).*/\1/p' | tail -1)
    if [ -n "$FOFF" ] && [ -s "$2" ]; then
        FOFF=$(awk -v a="$FOFF" -v d="$DELAY" 'BEGIN { printf "%.3f", a + d }')
        [ "$DELAY" != 0 ] && shift_srt "$2" "$DELAY"
        lt "${FOFF#-}" 60 || rm -f "$2"
    else
        rm -f "$2"
    fi
}

# err <srt>: prints "<bad> <sections> <median> <offsets...>" (offsets corrected for the audio delay),
# or nothing if fewer than two sections could be measured
err() {
    tr -d '\r' < "$1" | awk -v RS= -F '\n' -v dir="$WORK" '
        { for (i = 1; i <= NF; i++) if ($i ~ /-->/) {
              split($i, t, /[:,]/); w = int((t[1] * 3600 + t[2] * 60 + t[3]) / 480)
              f = dir "/win." w ".srt"; n[w]++; print n[w] > f
              for (j = i; j <= NF; j++) print $j > f
              print "" > f; break } }
        END { for (w in n) if (n[w] < 8) system("rm -f " dir "/win." w ".srt") }'
    w=0
    while [ $w -le 40 ]; do
        f="$WORK/win.$w.srt"; w=$((w + 1)); [ -f "$f" ] || continue
        ffs "$SPEECH" -i "$f" -o "$WORK/winout.srt" --no-fix-framerate --max-offset-seconds 20 2>&1 \
            | sed -n 's/.*offset seconds: *\([-0-9.]*\).*/\1/p' | tail -1
        rm -f "$f"
    done | awk -v d="$DELAY" '
        { x = $1 + d; a = x < 0 ? -x : x; v[++n] = a; if (a > 1) bad++; l = l sprintf(" %.2f", x) }
        END { if (n < 2) exit
              for (i = 1; i <= n; i++) for (j = i + 1; j <= n; j++) if (v[j] < v[i]) { t = v[i]; v[i] = v[j]; v[j] = t }
              med = n % 2 ? v[(n + 1) / 2] : (v[n / 2] + v[n / 2 + 1]) / 2
              printf "%d %d %.2f%s\n", bad, n, med, l }'
}

mkdir -p "$CACHE" "$BACKUPS"
WORK="/tmp/alass-pp.$$"; mkdir -p "$WORK"
trap 'rm -rf "$WORK"' EXIT
START=$(date +%s)

NAME="${SUB%.*}"
case "$NAME" in *.hi|*.forced|*.sdh|*.cc) NAME="${NAME%.*}";; esac
LANG_CODE="${NAME##*.}"
FORCED=""; case "$SUB" in *.forced.*) FORCED=1 ;; esac
VKEY=$(key "$VIDEO")

# audio delay: start of the audio stream ffmpeg picks by default (most channels) minus the start of the video
DELAY=$(ffprobe -v error -show_entries stream=codec_type,channels,start_time -of csv=p=0 "$VIDEO" 2>/dev/null | awk -F, '
    $1 == "video" && v == "" { v = $NF }
    $1 == "audio" && ($2 > ch || a == "") { ch = $2; a = $NF }
    END { if (a == "" || a == "N/A") a = 0; if (v == "" || v == "N/A") v = 0; d = a - v
          if (d < 0.005 && d > -0.005) d = 0; printf "%.3f", d }')
[ "$DELAY" = 0.000 ] && DELAY=0
[ -z "$DELAY" ] && DELAY=0

# embedded English text track, once per video ($CACHE/$VKEY.emb.srt, or .emb.none)
EMB="$CACHE/$VKEY.emb.srt"
extract_emb() {
    fresh "$EMB" "$VIDEO" || [ -e "$CACHE/$VKEY.emb.none" ] && return
    IDX=$(ffprobe -v error -select_streams s \
          -show_entries stream=index,codec_name:stream_disposition=forced:stream_tags=language,title \
          -of compact=p=0 "$VIDEO" 2>/dev/null \
          | grep -E 'codec_name=(subrip|ass|ssa|mov_text|webvtt|text)\|' | grep -E 'tag:language=(eng|en)(\||$)' \
          | grep -v 'disposition:forced=1' | grep -vi 'title=[^|]*forced' | head -1 | sed -n 's/^index=\([0-9]*\).*/\1/p')
    if [ -n "$IDX" ] && ffmpeg -nostdin -v error -y -i "$VIDEO" -map "0:$IDX" -c:s srt "$WORK/emb.srt" 2>/dev/null \
       && [ "$(count_lines "$WORK/emb.srt")" -gt 20 ]; then
        mv "$WORK/emb.srt" "$EMB"
    else
        touch "$CACHE/$VKEY.emb.none"
    fi
}

# --- 1. speech transcript: the most accurate method, used whenever it works ---
# The asr service (../asr, faster-whisper) transcribes the video once, with word times
# ($CACHE/$VKEY.words). asrfix.py then re-times the subtitle in blocks:
#   same language as the audio - each line is matched by its words to the moment it is spoken
#   other language             - aligned with alass (frame-rate guessing) to a reference in the audio's language
#                                re-timed the same way (a subtitle next to the video or the embedded track, the
#                                best match), else to the transcript itself, then line starts are matched to it
# Used when enough lines match (a quarter by words, 40% by reference); otherwise the speech-activity method below.
# asr.conf next to this script sets ASR_URL and where /tv and /movies are under /media in the asr container.
ASR_URL=""; [ -f "$TOOLS/asr.conf" ] && . "$TOOLS/asr.conf"
if [ -x /lsiopy/bin/python ]; then py() { /lsiopy/bin/python "$@"; }; else py() { python3 "$@"; }; fi
WORDS="$CACHE/$VKEY.words"
if [ -n "$ASR_URL" ] && [ -z "$FORCED" ] && ! fresh "$WORDS" "$VIDEO"; then
    case "$VIDEO" in
        /tv/*) HP="$ASR_TV${VIDEO#/tv}" ;;
        /movies/*) HP="$ASR_MOVIES${VIDEO#/movies}" ;;
        /anime/*) HP="$ASR_MOVIES${VIDEO#/anime}" ;;
        *) HP="$VIDEO" ;;
    esac
    # the service unreachable (restarting, the nightly backup): retry for up to 10 minutes
    py -c 'import sys, time, urllib.error, urllib.parse, urllib.request
for i in range(21):
    try:
        r = urllib.request.urlopen(sys.argv[1] + "/words?path=" + urllib.parse.quote(sys.argv[2]), timeout=7200)
        break
    except urllib.error.HTTPError:
        raise
    except OSError:
        if i == 20:
            raise
        time.sleep(30)
open(sys.argv[3], "wb").write(r.read())' "$ASR_URL" "$HP" "$WORK/words" 2>/dev/null \
        && grep -q '^#lang=' "$WORK/words" && mv "$WORK/words" "$WORDS"
fi

# asr_res <asrfix output> <name>: sets <name>_N (matched), <name>_T (lines), <name>_E (error), <name>_S (segments)
asr_res() {
    eval "$(echo "$1" | sed -n 's/^matched=\([0-9]*\)\/\([0-9]*\) was=[0-9.]* err=\([0-9.]*\) segments=\(.*\)$/'"$2"'_N=\1 '"$2"'_T=\2 '"$2"'_E=\3 '"$2"'_S="\4"/p')"
}
# asr_same <in> <out>: re-time from the transcript, as it is and after alass to the transcript (frame rate);
# keeps the better (lower error by more than 0.05 s) and sets A_N A_T A_E A_S A_FPS, or returns 1
asr_same() {
    A_N=""; B_N=""; A_FPS=1
    asr_res "$(py "$TOOLS/asrfix.py" "$WORDS" "$1" "$2" 2>/dev/null)" A
    run_alass "$TRSRT" "$1" "$WORK/pre.srt"
    if [ "$RATIO" != 1 ] && [ -z "$(checks "$1" "$WORK/pre.srt" "$SHIFTS")" ]; then
        asr_res "$(py "$TOOLS/asrfix.py" "$WORDS" "$WORK/pre.srt" "$2.b" 2>/dev/null)" B
        if [ -n "$B_N" ] && { [ -z "$A_N" ] || lt "$B_E" "$(awk -v e="$A_E" 'BEGIN { print e - 0.05 }')"; }; then
            mv "$2.b" "$2"; A_N=$B_N; A_T=$B_T; A_E=$B_E; A_S=$B_S; A_FPS=$RATIO
        fi
        rm -f "$2.b"
    fi
    [ -n "$A_N" ] && [ "$A_N" -ge 20 ] && [ $((A_N * 4)) -ge "$A_T" ]
}

if [ -s "$WORDS" ] && [ -z "$FORCED" ]; then
    ALANG=$(sed -n '1s/^#lang=\([a-z]*\).*/\1/p' "$WORDS")
    TRSRT="$WORK/transcript.srt"
    py "$TOOLS/asrfix.py" --srt "$WORDS" "$TRSRT" 2>/dev/null
    ASR_OK=""; AREF=""
    if [ "$LANG_CODE" = "$ALANG" ]; then
        asr_same "$SUB" "$WORK/asr.srt" && ASR_OK=1 && AREF="words"
    elif [ -s "$TRSRT" ]; then
        # reference in the audio's language, re-timed from the transcript and cached per reference file
        : > "$WORK/arefs"
        VBASE="${VIDEO%.*}"
        for c in "$VBASE.$ALANG.srt" "$VBASE.$ALANG.hi.srt" "$VBASE.$ALANG.sdh.srt" "$VBASE.$ALANG.cc.srt"; do
            [ -s "$c" ] && [ "$c" != "$SUB" ] && echo "$ALANG|$c" >> "$WORK/arefs"
        done
        [ "$ALANG" = en ] && { extract_emb; fresh "$EMB" "$VIDEO" && echo "embedded|$EMB" >> "$WORK/arefs"; }
        BEST_E=""
        while IFS='|' read -r kind f; do
            c="$CACHE/$VKEY.aref.$kind.$(key "$f")"
            if ! { [ -s "$c.res" ] && [ "$c.res" -nt "$f" ] && [ "$c.res" -nt "$WORDS" ]; }; then
                if asr_same "$f" "$c.srt"; then echo "$A_E" > "$c.res"; else echo "-" > "$c.res"; fi
            fi
            e=$(cat "$c.res")
            [ "$e" != - ] && { [ -z "$BEST_E" ] || lt "$e" "$BEST_E"; } && { AREF="$kind(${e}s)"; BEST_E="$e"; REFSRT="$c.srt"; }
        done < "$WORK/arefs"
        [ -z "$AREF" ] && { AREF="transcript"; REFSRT="$TRSRT"; }
        run_alass "$REFSRT" "$SUB" "$WORK/pre.srt"
        # The line starts of a well-aligned subtitle sit within a few tenths of a second of the reference's
        # (err 0.11 to 0.31 s on 21 real cases); a wrong alignment gives 0.5 s or more, whatever share of
        # lines "match". So the error decides too, not only the share:
        #   normal shift - 40% of lines match, or 25% with err within 0.30 s
        #   a shift of a minute or more (a recap of another length, a two-part subtitle) - normally dropped as
        #   a wrong-scene match; kept only when half the lines (100 or more) match with err within 0.35 s
        # The two new cases need alass to have used at most two shifts: with many cuts it snaps each piece onto
        # the reference, and the match then proves nothing (a 62-line subtitle "matched" 61 lines that way).
        CHK=$(checks "$SUB" "$WORK/pre.srt" "$SHIFTS"); BIG=""
        case "$CHK" in "big shift"*) BIG=1 ;; esac
        NSHIFT=$(echo $SHIFTS | wc -w)
        if [ -z "$CHK" ] || [ -n "$BIG" ]; then
            A_N=""; A_FPS=$RATIO
            asr_res "$(py "$TOOLS/asrfix.py" --ref "$REFSRT" "$WORK/pre.srt" "$WORK/asr.srt" 2>/dev/null)" A
            if [ -n "$A_N" ] && [ "$A_N" -ge 20 ]; then
                if [ -n "$BIG" ]; then
                    [ "$NSHIFT" -le 2 ] && [ "$A_N" -ge 100 ] && [ $((A_N * 2)) -ge "$A_T" ] && ! lt 0.35 "$A_E" \
                        && ASR_OK=1 && AREF="$AREF big=[$SHIFTS]"
                elif [ $((A_N * 10)) -ge $((A_T * 4)) ]; then
                    ASR_OK=1
                elif [ "$NSHIFT" -le 2 ] && [ $((A_N * 4)) -ge "$A_T" ] && ! lt 0.30 "$A_E"; then
                    ASR_OK=1
                fi
            fi
        fi
    fi
    if [ -n "$ASR_OK" ] && [ -z "$(checks "$SUB" "$WORK/asr.srt" "")" ]; then
        SECS=$(( $(date +%s) - START ))
        # how far the lines moved: median and largest change of start time
        MOVED=$(awk '/-->/ { split($1, t, /[:,.]/); s = t[1] * 3600 + t[2] * 60 + t[3] + t[4] / 1000
                             if (FNR == NR) a[++n] = s; else { d = s - a[++m]; v[m] = d < 0 ? -d : d } }
                     END { for (i = 1; i <= m; i++) for (j = i + 1; j <= m; j++) if (v[j] < v[i]) { x = v[i]; v[i] = v[j]; v[j] = x }
                           printf "%.2f %.2f", m % 2 ? v[(m + 1) / 2] : (v[m / 2] + v[m / 2 + 1]) / 2, v[m] }' "$SUB" "$WORK/asr.srt")
        set -- $MOVED
        INFO="matched=$A_N/$A_T ref=$AREF fps=$A_FPS segments=[$A_S]"
        if lt "$2" 0.1; then
            log "OK ${SECS}s kept=orig err=${A_E}s $INFO shifts=[ ] $LOGSUB"
            echo "alass: already in sync by the transcript (err=${A_E}s), left unchanged"
            exit 0
        fi
        cp "$SUB" "$BACKUPS/$(date +%Y%m%d-%H%M%S).$(basename "$SUB")"
        find "$BACKUPS" -type f -mtime +60 -delete 2>/dev/null
        cat "$WORK/asr.srt" > "$SUB"
        log "OK ${SECS}s kept=asr err=${A_E}s (was ${1}s) $INFO $LOGSUB"
        echo "alass: synced in ${SECS}s from the speech transcript, err=${A_E}s (was ${1}s)"
        exit 0
    fi
fi

# --- 2. speech activity, when there is no usable transcript ---
# --- speech of the video, once per video ---
SPEECH="$CACHE/$VKEY.npz"
if ! fresh "$SPEECH" "$VIDEO"; then
    ln -s "$VIDEO" "$WORK/video.${VIDEO##*.}"
    ffs "$WORK/video.${VIDEO##*.}" --vad webrtc --serialize-speech -i "$SUB" -o "$WORK/first.srt" >/dev/null 2>&1
    if [ -s "$WORK/video.npz" ]; then mv "$WORK/video.npz" "$SPEECH"; else SPEECH=""; fi
fi
if [ -z "$SPEECH" ]; then
    log "FAIL rc=1 $(( $(date +%s) - START ))s $LOGSUB :: could not extract speech from the video"
    echo "alass: failed (no speech extracted), subtitle left unchanged"
    exit 0
fi

# --- candidates: "kind|file|bad|sections|median|detail" per line in $WORK/cands ---
: > "$WORK/cands"
add() {  # add <kind> <file> <detail>: measure and record a candidate; returns 0 if it is good enough to stop
    e=$(err "$2")
    [ -z "$e" ] && return 1
    set -- "$1" "$2" "$3" $e
    echo "$1|$2|$4|$5|$6|$3" >> "$WORK/cands"
    [ "$4" -eq 0 ] && ! lt 0.3 "$6"
}
better() {  # better "<bad> <n> <median> ..." "<bad> <n> <median> ...": the first measures better
    awk -v a="$1" -v b="$2" 'BEGIN { split(a, x, " "); split(b, y, " "); exit !(x[1] < y[1] || (x[1] == y[1] && x[3] < y[3] - 0.05)) }'
}
pick() {  # fewest bad sections, then lowest median (more than 0.05 s lower); ties go to the earlier candidate
    awk -F '|' 'NR == 1 || $3 < bb || ($3 == bb && $5 < bm - 0.05) { bb = $3; bm = $5; b = $0 } END { print b }' "$WORK/cands"
}

DONE=""
add orig "$SUB" "" && DONE=1
ORIG=$(head -1 "$WORK/cands" | awk -F '|' '{ print $5 "s bad=" $3 "/" $4 }')

# ref: the best English reference, measured and cached per video
if [ -z "$DONE" ] && [ -z "$FORCED" ]; then
    extract_emb
    : > "$WORK/refs"
    fresh "$EMB" "$VIDEO" && echo "embedded|$EMB" >> "$WORK/refs"
    if [ "$LANG_CODE" != en ]; then
        VBASE="${VIDEO%.*}"
        for c in "$VBASE.en.srt" "$VBASE.en.hi.srt" "$VBASE.en.sdh.srt" "$VBASE.en.cc.srt"; do
            if [ -s "$c" ] && [ "$c" != "$SUB" ]; then echo "en|$c" >> "$WORK/refs"; break; fi
        done
    fi
    # a reference is usable when at most 1 in 3 sections (at least 1) is off and its median is within 0.3 s
    BEST_REF=""; BEST_REF_M=""; BEST_REF_KIND=""
    while IFS='|' read -r kind f; do
        c="$CACHE/$VKEY.ref2.$kind.$(key "$f")"
        if ! { [ -e "$c.err" ] && [ "$c.err" -nt "$f" ] && [ "$c.err" -nt "$SPEECH" ]; }; then
            m1=$(err "$f"); m2=""
            ffs_fix "$f" "$WORK/reffix.srt"
            [ -s "$WORK/reffix.srt" ] && m2=$(err "$WORK/reffix.srt")
            if [ -n "$m2" ] && { [ -z "$m1" ] || better "$m2" "$m1"; }; then
                cp "$WORK/reffix.srt" "$c.srt"; m1="$m2"
            else
                cp "$f" "$c.srt"
            fi
            echo "${m1:-99 1 99}" > "$c.err"
        fi
        set -- $(cat "$c.err")
        ok=$(awk -v b="$1" -v n="$2" -v m="$3" 'BEGIN { lim = int(n / 3); if (lim < 1) lim = 1; print (b <= lim && m <= 0.3) ? 1 : 0 }')
        if [ "$ok" = 1 ] && { [ -z "$BEST_REF_M" ] || lt "$3" "$BEST_REF_M"; }; then
            BEST_REF="$c.srt"; BEST_REF_M="$3"; BEST_REF_KIND="$kind"
        fi
    done < "$WORK/refs"
    if [ -n "$BEST_REF" ]; then
        run_alass "$BEST_REF" "$SUB" "$WORK/ref.srt"
        [ -z "$(checks "$SUB" "$WORK/ref.srt" "$SHIFTS")" ] \
            && add ref "$WORK/ref.srt" "ref=$BEST_REF_KIND(${BEST_REF_M}s) fps=$RATIO shifts=[$SHIFTS]" && DONE=1
    fi
fi

# ffsync: corrected as a whole
if [ -z "$DONE" ]; then
    ffs_fix "$SUB" "$WORK/ffsync.srt"
    if [ -s "$WORK/ffsync.srt" ] && [ -z "$(checks "$SUB" "$WORK/ffsync.srt" "")" ]; then
        fps=1; [ "$FSCALE" != "1.000" ] && fps="x$FSCALE"
        add ffsync "$WORK/ffsync.srt" "fps=$fps shifts=[$(hms "$FOFF") ]" && DONE=1
    fi
fi

# audio: alass section by section against the audio (slow: it decodes the audio again)
if [ -z "$DONE" ]; then
    run_alass "$VIDEO" "$SUB" "$WORK/audio.srt" --disable-fps-guessing
    if [ -z "$(checks "$SUB" "$WORK/audio.srt" "$SHIFTS")" ]; then
        [ "$DELAY" != 0 ] && shift_srt "$WORK/audio.srt" "$DELAY"
        add audio "$WORK/audio.srt" "shifts=[$SHIFTS]"
    fi
fi

SECS=$(( $(date +%s) - START ))
BEST=$(pick)
if [ -z "$BEST" ]; then
    log "FAIL rc=1 ${SECS}s $LOGSUB :: could not measure the subtitle against the speech"
    echo "alass: failed (could not measure), subtitle left unchanged"
    exit 0
fi
KIND=$(echo "$BEST" | cut -d'|' -f1); FILE=$(echo "$BEST" | cut -d'|' -f2); DETAIL=$(echo "$BEST" | cut -d'|' -f6)
NOW=$(echo "$BEST" | awk -F '|' '{ print $5 "s bad=" $3 "/" $4 }')
TRIED=$(awk -F "|" "{ printf(\"%s%s=%s/%d\", (NR > 1 ? \" \" : \"\"), \$1, \$5, \$3) }" "$WORK/cands")
[ "$DELAY" != 0 ] && DETAIL="$DETAIL audio-delay=${DELAY}s"

if [ "$KIND" = orig ]; then
    if echo "$BEST" | awk -F '|' '{ exit !($5 > 1 || $3 > $4 / 3) }'; then
        log "REJECT still off err=$NOW, nothing better found (tried: $TRIED) ${SECS}s shifts=[ ] $LOGSUB"
        echo "alass: still off (err=$NOW) and nothing better found (tried: $TRIED), left unchanged"
    else
        log "OK ${SECS}s kept=orig err=$NOW shifts=[ ] $LOGSUB"
        echo "alass: already in sync (err=$NOW), left unchanged"
    fi
    exit 0
fi

# a correction that is itself still off (typical distance over 1 s, or more than a third of the sections off) is
# not written: half of the fallback changes logged in November 2026 left the subtitle wrong in a new way, and a
# later run then started from that
if echo "$BEST" | awk -F '|' '{ exit !($5 > 1 || $3 > $4 / 3) }'; then
    log "REJECT still off err=$ORIG, best correction ($KIND err=$NOW) not good enough (tried: $TRIED) ${SECS}s shifts=[ ] $LOGSUB"
    echo "alass: still off (err=$ORIG) and the best correction ($KIND, err=$NOW) is not good enough, left unchanged"
    exit 0
fi

cp "$SUB" "$BACKUPS/$(date +%Y%m%d-%H%M%S).$(basename "$SUB")"
find "$BACKUPS" -type f -mtime +60 -delete 2>/dev/null
# write in place so ownership and permissions stay the same
cat "$FILE" > "$SUB"
log "OK ${SECS}s kept=$KIND err=$NOW (was $ORIG) $DETAIL $LOGSUB"
echo "alass: synced in ${SECS}s with $KIND, err=$NOW (was $ORIG)"
exit 0
