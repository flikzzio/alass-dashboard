# asrfix.py <asr.words> <in.srt> <out.srt>: re-time a subtitle in the audio's language from a speech transcript.
# asrfix.py --ref <ref.srt> <in.srt> <out.srt>: re-time a subtitle (already roughly aligned, e.g. by alass) from a
# correctly timed subtitle in another language, using the nearest reference line start for each line.
# asrfix.py --srt <asr.words> <out.srt>: write the transcript itself as a subtitle.
# Each subtitle line whose words match the transcript (same words within 30 s) gives a measured offset. The
# subtitle is cut into blocks at gaps of 1.5 s or more, and a piecewise-constant offset is fitted over the
# blocks (least absolute error over the matched lines, a fixed cost per change of offset, blocks never move past
# each other), so whole parts move together and the timing only changes where the speech shows a real jump
# (a cold open or ad break of a different length). Lines that don't match move with their block.
# Prints "matched=<n>/<total> was=<median error before> err=<after> segments=<start>:<offset>,..." (seconds).
import re, sys, bisect, difflib, statistics as st
import numpy as np

GAP = 1.5          # block boundary: a gap of at least this many seconds
PENALTY = 3.0      # cost of an offset change, in seconds of absolute error
STEP = 0.02        # offset grid (seconds)
MIN_SUPPORT = 4    # matched lines needed for a stretch to keep an offset of its own

def read(p):
    out = []
    for e in re.split(r"\n\s*\n", open(p, encoding="utf-8-sig", errors="replace").read().replace("\r", "").strip()):
        lines = e.split("\n")
        k = next((i for i, l in enumerate(lines) if "-->" in l), None)
        if k is None:
            continue
        m = re.search(r"(\d+):(\d+):(\d+)[,.](\d+)\s*-->\s*(\d+):(\d+):(\d+)[,.](\d+)", lines[k])
        if not m:
            continue
        g = list(map(int, m.groups()))
        body = "\n".join(lines[k + 1:])
        words = NORM.sub(" ", body.lower()).split()
        out.append([(g[0]*3600+g[1]*60+g[2]) + g[3]/1000, (g[4]*3600+g[5]*60+g[6]) + g[7]/1000, words, body])
    return out

NORM = re.compile(r"<[^>]+>|\{[^}]+\}|\[[^\]]+\]|\([^)]+\)|[^\w\s']")

def read_words(p):
    out = []
    for l in open(p, encoding="utf-8"):
        if l.startswith("#"):
            continue
        a, b, w = l.rstrip("\n").split("\t", 2)
        for x in NORM.sub(" ", w.lower()).split():
            out.append((float(a), float(b), x))
    return out

def measure(words, sub):
    """offset (speech time minus subtitle time) of each subtitle line that matches the transcript, else None"""
    first = {}
    for i, (_, _, x) in enumerate(words):
        first.setdefault(x, []).append(i)
    d = [None] * len(sub)
    for n, (a, b, w, _) in enumerate(sub):
        if len(w) < 3:
            continue
        cands = []
        for i in first.get(w[0], []):
            if abs(words[i][0] - a) >= 30:
                continue
            seq = [x for _, _, x in words[i:i + len(w) + 2]]
            sm = difflib.SequenceMatcher(None, w, seq, autojunk=False)
            r = sum(m.size for m in sm.get_matching_blocks()) / len(w)
            if r >= 0.75:
                cands.append((r, i, sm.get_matching_blocks()))
        if not cands:
            continue
        best = max(cands, key=lambda c: c[0])
        # the same words spoken again elsewhere (a flashback, a repeated line): no way to tell which is meant
        if any(c[0] >= best[0] - 0.1 and abs(words[c[1]][0] - words[best[1]][0]) > 1.5 for c in cands):
            continue
        # each matched word: its spoken start minus where it would sit if the line's words were spread evenly
        _, i, blocks = best
        ds = sorted(words[i + m.b + k][0] - (a + (b - a) * (m.a + k) / len(w))
                    for m in blocks for k in range(m.size))
        if ds[-1] - ds[0] < 3:                      # words placed consistently (no stray timestamps)
            d[n] = ds[len(ds) // 2]
    return d

def measure_ref(ref, sub):
    """offset to the nearest line start of a correctly timed reference subtitle (other language): only lines
    within 1.5 s of exactly one reference start count"""
    starts = sorted(r[0] for r in ref)
    d = [None] * len(sub)
    for n, (a, b, w, _) in enumerate(sub):
        if not w:
            continue
        i = bisect.bisect(starts, a)
        c = sorted((starts[j] - a for j in (i - 2, i - 1, i, i + 1) if 0 <= j < len(starts)), key=abs)
        if c and abs(c[0]) <= 1.5 and (len(c) < 2 or abs(c[1]) - abs(c[0]) > 0.8):
            d[n] = c[0]
    return d

def fit(sub, d):
    order = sorted(range(len(sub)), key=lambda n: sub[n][0])
    blocks, end = [], -1e9
    for n in order:
        if not blocks or sub[n][0] - end >= GAP:
            blocks.append([])
        blocks[-1].append(n)
        end = max(end, sub[n][1])
    vals = [x for x in d if x is not None]
    lo, hi = min(vals) - 1, max(vals) + 1
    offs = np.arange(lo, hi + STEP, STEP)
    cost = np.zeros((len(blocks), len(offs)))
    for k, blk in enumerate(blocks):
        m = np.array([d[n] for n in blk if d[n] is not None])
        if len(m):
            cost[k] = np.abs(m[:, None] - offs[None, :]).sum(0)
    best = cost[0].copy()
    back = np.zeros(cost.shape, dtype=np.int64)
    for k in range(1, len(blocks)):
        gap = min(sub[n][0] for n in blocks[k]) - max(sub[n][1] for n in blocks[k - 1])
        # moving from offset p to q is allowed if q - p >= -gap (blocks keep their order)
        lim = np.searchsorted(offs, offs + gap, side="right") - 1
        pm, am = np.minimum.accumulate(best), np.zeros(len(offs), dtype=np.int64)
        m = 0
        for p in range(len(offs)):
            if best[p] < best[m]:
                m = p
            am[p] = m
        chg = np.where(lim >= 0, pm[np.maximum(lim, 0)] + PENALTY, np.inf)
        stay = best
        take = stay <= chg
        back[k] = np.where(take, np.arange(len(offs)), am[np.maximum(lim, 0)])
        best = np.where(take, stay, chg) + cost[k]
    q = int(np.argmin(best))
    path = [q]
    for k in range(len(blocks) - 1, 0, -1):
        q = int(back[k][q])
        path.append(q)
    path.reverse()
    # a stretch with its own offset needs MIN_SUPPORT matched lines behind it; otherwise it follows the stretch
    # before it (or after it, at the start)
    runs = []
    for k in range(len(blocks)):
        if runs and path[k] == path[runs[-1][0]]:
            runs[-1].append(k)
        else:
            runs.append([k])
    support = [sum(d[n] is not None for k in r for n in blocks[k]) for r in runs]
    for j, r in enumerate(runs):
        if support[j] < MIN_SUPPORT and len(runs) > 1:
            src = runs[j - 1] if j > 0 else runs[j + 1]
            for k in r:
                path[k] = path[src[0]]
    # that can leave a block starting before the previous one ends: it then keeps the previous offset
    for k in range(1, len(blocks)):
        gap = min(sub[n][0] for n in blocks[k]) - max(sub[n][1] for n in blocks[k - 1])
        if offs[path[k]] - offs[path[k - 1]] < -gap:
            path[k] = path[k - 1]
    shift = [0.0] * len(sub)
    changes = []
    for k, blk in enumerate(blocks):
        o = float(offs[path[k]])
        for n in blk:
            shift[n] = o
        if k == 0 or path[k] != path[k - 1]:
            changes.append("%d:%+.2f" % (sub[blk[0]][0], o))
    return shift, changes

def fmt(s):
    ms = max(0, int(round(s * 1000)))
    return "%02d:%02d:%02d,%03d" % (ms // 3600000, ms // 60000 % 60, ms // 1000 % 60, ms % 1000)

def words_srt(words_file, dst):
    """the transcript as a subtitle: a new line after a pause of 0.6 s or more, or after 7 s"""
    lines, cur = [], []
    for l in open(words_file, encoding="utf-8"):
        if l.startswith("#"):
            continue
        a, b, w = l.rstrip("\n").split("\t", 2)
        a, b = float(a), float(b)
        if cur and (a - cur[-1][1] >= 0.6 or b - cur[0][0] > 7):
            lines.append(cur)
            cur = []
        cur.append((a, b, w))
    if cur:
        lines.append(cur)
    with open(dst, "w", encoding="utf-8") as f:
        for i, c in enumerate(lines):
            f.write("%d\n%s --> %s\n%s\n\n" % (i + 1, fmt(c[0][0]), fmt(c[-1][1]), " ".join(w for _, _, w in c)))

if __name__ == "__main__":
    if sys.argv[1] == "--srt":
        words_srt(sys.argv[2], sys.argv[3])
        sys.exit(0)
    if sys.argv[1] == "--ref":
        sub = read(sys.argv[3])
        d = measure_ref(read(sys.argv[2]), sub)
        out = sys.argv[4]
    else:
        sub = read(sys.argv[2])
        d = measure(read_words(sys.argv[1]), sub)
        out = sys.argv[3]
    n = sum(x is not None for x in d)
    if n < 20:
        print("matched %d/%d too few" % (n, len(sub)))
        sys.exit(2)
    shift, changes = fit(sub, d)
    left = [abs(d[i] - shift[i]) for i in range(len(sub)) if d[i] is not None]
    was = [abs(x) for x in d if x is not None]
    print("matched=%d/%d was=%.2f err=%.2f segments=%s" % (n, len(sub), st.median(was), st.median(left), ",".join(changes)))
    with open(out, "w", encoding="utf-8") as f:
        for i, (a, b, _, body) in enumerate(sub):
            f.write("%d\n%s --> %s\n%s\n\n" % (i + 1, fmt(a + shift[i]), fmt(b + shift[i]), body))
