"""alass dashboard: an arr-style view of how alass re-timed subtitles, per show, episode and movie.

Reads (all mounted read-only):
  /data/<inst>/tools/   alass-pp.log, restored-big-shift.txt, run-library.log, resume lists, alass-scores.tsv
  /data/<inst>/config/  Bazarr's config.yaml, for the Sonarr/Radarr address and API key
  /media/               the media folders, to find subtitle files alass hasn't touched
Sonarr/Radarr API keys stay on the server; the browser only sees proxied posters.
"""
import gzip
import itertools
import json
import os
import queue
import re
import shutil
import subprocess
import threading
import time
import urllib.parse
import urllib.request
from datetime import datetime
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

PORT = int(os.environ.get("PORT", "8899"))
APP = os.path.dirname(os.path.abspath(__file__))
INSTANCES = {
    "1080p": {"tools": "/data/1080p/tools", "config": "/data/1080p/config/config.yaml",
              "tv": "/media/TV-Shows/1080p", "movies": "/media/Movies/1080p", "run_list": "resume-1080p.txt",
              "run_marker": "resume 1080p", "bazarr": os.environ.get("BAZARR_1080P", "http://bazarr:6767")},
    "4K": {"tools": "/data/4k/tools", "config": "/data/4k/config/config.yaml",
           "tv": "/media/TV-Shows/4K", "movies": "/media/Movies/4K", "run_list": "resume-4k.txt",
           "run_marker": "start 4K", "bazarr": os.environ.get("BAZARR_4K", "http://bazarr-4k:6767")},
    # anime Bazarr mounts movies at /anime; it has no library-wide runs, so the marker matches nothing
    "Anime": {"tools": "/data/anime/tools", "config": "/data/anime/config/config.yaml",
              "tv": "/media/Anime", "movies": "/media/Movies/Anime", "movies_prefix": "anime",
              "run_list": "resume-anime.txt", "run_marker": "start anime",
              "bazarr": os.environ.get("BAZARR_ANIME", "http://bazarr-anime:6767")},
}
VIDEO_EXTS = (".mkv", ".mp4", ".avi", ".m4v")
SUB_EXTS = (".srt", ".ass", ".ssa", ".vtt")
LINE = re.compile(r"^(\d{4}-\d\d-\d\d \d\d:\d\d:\d\d) (OK|REJECT|FAIL|SKIP) (.*)$")
SHIFT = re.compile(r"(-?)(\d+):(\d\d):(\d\d(?:\.\d+)?)")
SUB_PATH = re.compile(r"(/(?:tv|movies|anime)/.*?\.(?:srt|ass|ssa|vtt))(?:\s|$)")
TS_FMT = "%Y-%m-%d %H:%M:%S"


def read(path):
    try:
        with open(path, encoding="utf-8", errors="replace") as f:
            return f.read()
    except OSError:
        return ""


def cached(seconds):
    """Cache a function's result per argument tuple for a number of seconds."""
    def wrap(fn):
        store, lock = {}, threading.Lock()

        def inner(*args):
            now = time.time()
            with lock:
                hit = store.get(args)
                if hit and now - hit[0] < seconds:
                    return hit[1]
            value = fn(*args)
            with lock:
                store[args] = (now, value)
            return value
        return inner
    return wrap


# ---------- subtitle names ----------

def split_sub(name):
    """'Show - S01E01 [x].en.hi.srt' -> ('Show - S01E01 [x]', 'en.hi')"""
    stem = os.path.splitext(name)[0]
    flag = ""
    for f in (".hi", ".forced", ".sdh"):
        if stem.endswith(f):
            stem, flag = stem[: -len(f)], f
            break
    base, dot, lang = stem.rpartition(".")
    if not dot or not re.fullmatch(r"[a-z]{2,3}(?:-[A-Za-z]{2,4})?", lang):
        return stem, (flag[1:] or "?")
    return base, lang + flag


def seconds(shift):
    m = SHIFT.fullmatch(shift)
    if not m:
        return None
    s = int(m[2]) * 3600 + int(m[3]) * 60 + float(m[4])
    return -s if m[1] else s


def item_root(path):
    """'/tv/Show (2000) {tvdb-1}/Season 01/x.srt' -> '/tv/Show (2000) {tvdb-1}'"""
    return "/".join(path.split("/")[:3])


# ---------- alass log ----------

@cached(15)
def parse_log(inst):
    tools = INSTANCES[inst]["tools"]
    restored = {l.split(" ", 1)[1].strip() for l in read(f"{tools}/restored-big-shift.txt").splitlines()
                if l.startswith("restored ")}
    scores = {}
    for l in read(f"{tools}/alass-scores.tsv").splitlines():
        p = l.split("\t")
        if len(p) >= 4:
            try:
                scores[(p[3], p[0])] = (float(p[1]), float(p[2]))
            except ValueError:
                pass
    history = {}
    for line in read(f"{tools}/alass-pp.log").splitlines():
        m = LINE.match(line)
        if not m:
            continue
        ts, status, rest = m.groups()
        p = SUB_PATH.search(rest)
        if status == "SKIP" or not p:
            continue
        path = p[1]
        shifts = []
        if "shifts=[" in rest:
            raw = rest.split("shifts=[", 1)[1].split("]")[0]
            shifts = [s for s in (seconds(x) for x in raw.split()) if s is not None]
        elif "segments=[" in rest:
            # transcript re-timing: "<start s>:<offset s>,..." per block, show the offsets
            raw = rest.split("segments=[", 1)[1].split("]")[0]
            shifts = [float(x.split(":")[1]) for x in raw.replace(",", " ").split() if ":" in x]
        took = re.search(r"\b(\d+)s\b", rest.split("shifts=")[0])
        ref = re.search(r"\bref=(\S+)", rest)
        fps = re.search(r"\bfps=(\S+)", rest)
        kept = re.search(r"\bkept=(\w+)", rest)
        err = re.search(r"\berr=([0-9.]+)s", rest)
        was = re.search(r"\(was ([0-9.]+)s", rest)
        bad = re.search(r"\berr=[0-9.]+s bad=(\d+)/(\d+)", rest)
        reason = ""
        if status == "REJECT":
            reason = ("a block moved by a minute or more" if rest.startswith("big shift")
                      else "still off, and nothing better was found" if rest.startswith("still off")
                      else "line count changed")
        elif status == "FAIL":
            rc = re.search(r"rc=(\d+)", rest)
            reason = "timed out after 30 min" if rc and rc[1] == "124" else f"alass error (rc={rc[1] if rc else '?'})"
        name = os.path.basename(path)
        if status == "OK" and name in restored:
            status, reason = "RESTORED", "put back by hand after a big shift"
        score = scores.get((name, ts))
        history.setdefault(path, []).append({
            "ts": ts, "status": status, "reason": reason, "took": int(took[1]) if took else None,
            "shifts": shifts, "shift": max((abs(s) for s in shifts), default=None),
            "ref": ref[1] if ref else None, "fps": fps[1] if fps and fps[1] != "1" else None,
            "kept": kept[1] if kept else None, "err": float(err[1]) if err else None,
            "was": float(was[1]) if was else None,
            "bad": [int(bad[1]), int(bad[2])] if bad else None,
            "score": {"before": score[0], "after": score[1]} if score else None,
        })
    return history


def run_info(inst):
    """Start time of this instance's part of the latest run, and its subtitle list."""
    cfg = INSTANCES[inst]
    starts = {}
    for line in read(f"{INSTANCES['1080p']['tools']}/run-library.log").splitlines():
        tok = line.split()
        if len(tok) < 7:
            continue
        try:
            ts = datetime.strptime(" ".join(tok[:4] + tok[5:6]), "%a %b %d %H:%M:%S %Y").timestamp()
        except ValueError:
            continue
        msg = " ".join(tok[6:])
        for name, c in INSTANCES.items():
            if msg.startswith(c["run_marker"]):
                starts[name] = ts
    # the 4K part only belongs to this run if it started after the 1080p part did
    if starts.get("4K", 0) < starts.get("1080p", 0):
        starts.pop("4K", None)
    names = [l.strip() for l in read(f"{cfg['tools']}/{cfg['run_list']}").splitlines() if l.strip()]
    return starts.get(inst), names


def epoch(ts):
    return datetime.strptime(ts, TS_FMT).timestamp()


def sub_status(hist, pending):
    if hist:
        return hist[-1]["status"]
    return "PENDING" if pending else "NONE"


# ---------- media scan ----------

def to_host(inst, path):
    kind, rest = path.split("/", 2)[1:]
    return os.path.join(INSTANCES[inst]["tv" if kind == "tv" else "movies"], rest)


@cached(180)
def scan(inst):
    """Every subtitle file on disk, as container paths ('/tv/...'), grouped by show or movie folder."""
    found = {}
    for kind in ("tv", "movies"):
        root = INSTANCES[inst][kind]
        for dirpath, dirnames, filenames in os.walk(root):
            dirnames[:] = [d for d in dirnames if not d.startswith(".")]
            for f in filenames:
                if f.lower().endswith(SUB_EXTS):
                    rel = os.path.relpath(os.path.join(dirpath, f), root)
                    p = f"/{INSTANCES[inst].get(kind + '_prefix', kind)}/{rel}"
                    found.setdefault(item_root(p), []).append(p)
    return found


# ---------- Sonarr / Radarr ----------

def conf_section(inst, name):
    """Top-level section of Bazarr's config.yaml as a flat dict of its scalar keys."""
    section, out = None, {}
    for line in read(INSTANCES[inst]["config"]).splitlines():
        if re.match(r"^\S", line):
            section = line.rstrip(":").strip()
            continue
        m = re.match(r"^  (\w+): ?(.*)$", line)
        if section == name and m:
            out[m[1]] = m[2].strip().strip("'\"")
    return out


def local_path(inst, kind, path):
    """A Sonarr/Radarr path as Bazarr (and the logs) know it, using the path mappings in Bazarr's config.yaml."""
    key = "path_mappings_movie" if kind == "movies" else "path_mappings"
    block = re.search(rf"^  {key}:\r?\n((?:  - - .*\r?\n    - .*\r?\n)+)", read(INSTANCES[inst]["config"]), re.M)
    for src, dst in re.findall(r"^  - - (.*)\n    - (.*)$", block[1] if block else "", re.M):
        src, dst = src.strip().strip("'\""), dst.strip().strip("'\"")
        if src and path.startswith(src):
            return dst + path[len(src):]
    return path


def arr_conf(inst, app):
    out = conf_section(inst, app)
    scheme = "https" if out.get("ssl") == "true" else "http"
    return f"{scheme}://{out.get('ip')}:{out.get('port')}{out.get('base_url', '')}", out.get("apikey", "")


def arr_get(inst, app, path, raw=False):
    base, key = arr_conf(inst, app)
    req = urllib.request.Request(base + path, headers={"X-Api-Key": key})
    with urllib.request.urlopen(req, timeout=15) as r:
        data = r.read()
        return (data, r.headers.get("Content-Type", "image/jpeg")) if raw else json.loads(data)


@cached(300)
def arr_items(inst, kind):
    app = "sonarr" if kind == "series" else "radarr"
    try:
        items = arr_get(inst, app, "/api/v3/series" if kind == "series" else "/api/v3/movie")
    except Exception as e:  # noqa: BLE001 - shown in the UI
        return {"error": f"{app} ({inst}) unreachable: {e}", "items": []}
    out = []
    for it in items:
        out.append({
            "id": it["id"], "title": it.get("title", ""), "year": it.get("year"), "path": local_path(inst, kind, it.get("path", "").rstrip("/")),
            "sortTitle": it.get("sortTitle") or it.get("title", "").lower(),
            "network": it.get("network") or it.get("studio") or "", "overview": it.get("overview", ""),
            "runtime": it.get("runtime"), "status": it.get("status", ""),
            "hasFile": it.get("hasFile", True) if kind == "movies" else (it.get("statistics", {}).get("episodeFileCount", 0) > 0),
        })
    return {"error": None, "items": out}


@cached(3600)
def poster(inst, kind, item_id, art):
    app = "sonarr" if kind == "series" else "radarr"
    size = "poster-250.jpg" if art == "poster" else "fanart-360.jpg"
    try:
        return arr_get(inst, app, f"/api/v3/mediacover/{int(item_id)}/{size}", raw=True)
    except Exception:  # noqa: BLE001 - the UI falls back to a placeholder
        return None


# ---------- API builders ----------

def summarize(subs, hist, pending_set):
    counts = {k: 0 for k in ("OK", "RESTORED", "REJECT", "FAIL", "PENDING", "NONE")}
    shifts, last = [], None
    for p in subs:
        h = hist.get(p)
        counts[sub_status(h, p in pending_set)] += 1
        if h:
            if h[-1]["status"] == "OK" and h[-1]["shift"] is not None:
                shifts.append(h[-1]["shift"])
            last = max(last or "", h[-1]["ts"])
    shifts.sort()
    med = shifts[len(shifts) // 2] if shifts else None
    return {"counts": counts, "subs": len(subs), "median_shift": med, "last": last}


def pending_set(inst, hist):
    start, names = run_info(inst)
    if not names:
        return set()
    return {n for n in names if n not in hist}


def api_library(inst, kind):
    arr = arr_items(inst, kind)
    files = scan(inst)
    hist = parse_log(inst)
    pend = pending_set(inst, hist)
    items = []
    for it in arr["items"]:
        subs = files.get(it["path"], [])
        items.append({**{k: it[k] for k in ("id", "title", "year", "sortTitle", "network", "hasFile")},
                      **summarize(subs, hist, pend)})
    return {"error": arr["error"], "items": items}


def sub_record(p, hist, pend):
    name = os.path.basename(p)
    base, lang = split_sub(name)
    h = hist.get(p, [])
    return {"path": p, "name": name, "base": base, "lang": lang, "status": sub_status(h, p in pend), "history": h}


def scan_item(inst, path):
    """Subtitle files under one show or movie folder, read fresh from disk."""
    found = []
    host = to_host(inst, path)
    for dirpath, dirnames, filenames in os.walk(host):
        dirnames[:] = [d for d in dirnames if not d.startswith(".")]
        for f in filenames:
            if f.lower().endswith(SUB_EXTS):
                found.append(path + "/" + os.path.relpath(os.path.join(dirpath, f), host))
    return sorted(found)


def item_targets(inst, kind, it):
    """Video files of a show (one per episode) or a movie: [{episodeId, season, number, title, airDate, base, path}]."""
    if kind == "movies":
        files = arr_get(inst, "radarr", f"/api/v3/moviefile?movieId={it['id']}")
        return [{"episodeId": None, "season": None, "number": None, "title": it["title"], "airDate": None,
                 "base": os.path.splitext(os.path.basename(f["path"]))[0], "path": local_path(inst, kind, f["path"])} for f in files]
    eps = arr_get(inst, "sonarr", f"/api/v3/episode?seriesId={it['id']}")
    efs = {f["id"]: f for f in arr_get(inst, "sonarr", f"/api/v3/episodefile?seriesId={it['id']}")}
    out = []
    for e in eps:
        f = efs.get(e.get("episodeFileId"))
        if f:
            out.append({"episodeId": e["id"], "season": e["seasonNumber"], "number": e["episodeNumber"],
                        "title": e.get("title", ""), "airDate": e.get("airDate"),
                        "base": os.path.splitext(os.path.basename(f["path"]))[0], "path": local_path(inst, kind, f["path"])})
    return sorted(out, key=lambda e: (e["season"], e["number"]))


def api_item(inst, kind, item_id):
    arr = arr_items(inst, kind)
    it = next((x for x in arr["items"] if x["id"] == item_id), None)
    if not it:
        return {"error": arr["error"] or "not found"}
    hist = parse_log(inst)
    pend = pending_set(inst, hist)
    subs = [sub_record(p, hist, pend) for p in scan_item(inst, it["path"])]
    out = {"item": it, "summary": summarize([s["path"] for s in subs], hist, pend), "subs": subs, "episodes": [],
           "profile": [], "jobs": [job_view(j) for j in jobs_for(inst, kind, item_id)]}
    try:
        out["profile"] = item_profile(inst, kind, item_id)
    except Exception as e:  # noqa: BLE001
        out["error"] = f"bazarr ({inst}) unreachable: {e}"
    if kind == "series":
        try:
            out["episodes"] = item_targets(inst, kind, it)
        except Exception as e:  # noqa: BLE001
            out["error"] = f"sonarr ({inst}) unreachable: {e}"
    return out


# ---------- Bazarr ----------

def bazarr(inst, method, path, params=None, timeout=60):
    key = conf_section(inst, "auth").get("apikey", "")
    q = urllib.parse.urlencode(params or {}, doseq=True)
    url, data = INSTANCES[inst]["bazarr"] + path, None
    headers = {"X-API-KEY": key}
    if method == "POST":
        data = q.encode()
        headers["Content-Type"] = "application/x-www-form-urlencoded"
    elif q:
        url += "?" + q
    req = urllib.request.Request(url, data=data, method=method, headers=headers)
    with urllib.request.urlopen(req, timeout=timeout) as r:
        body = r.read()
    try:
        return json.loads(body) if body.strip() else None
    except ValueError:
        return body.decode(errors="replace")


@cached(300)
def profiles(inst):
    return {p["profileId"]: p for p in bazarr(inst, "GET", "/api/system/languages/profiles")}


def item_profile(inst, kind, item_id):
    """The languages in the Bazarr language profile of a show or movie: [{code, hi, forced}]."""
    if kind == "series":
        data = bazarr(inst, "GET", "/api/series", {"seriesid[]": item_id})["data"]
    else:
        data = bazarr(inst, "GET", "/api/movies", {"radarrid[]": item_id})["data"]
    pid = data[0].get("profileId") if data else None
    prof = profiles(inst).get(pid)
    if not prof:
        return []
    return [{"code": i["language"], "hi": i.get("hi") == "True", "forced": i.get("forced") == "True"} for i in prof["items"]]


def bazarr_wait(inst, started, limit=1200):
    """Wait until Bazarr's job queue has nothing pending or running (its searches and post-processing run there)."""
    time.sleep(3)
    while time.time() - started < limit:
        jobs = bazarr(inst, "GET", "/api/system/jobs").get("data", [])
        if not any(j.get("status") in ("pending", "running") for j in jobs):
            return True
        time.sleep(5)
    return False


# ---------- alass ----------

def find_video(inst, sub_path):
    base, _ = split_sub(os.path.basename(sub_path))
    folder = os.path.dirname(to_host(inst, sub_path))
    for ext in VIDEO_EXTS:
        v = os.path.join(folder, base + ext)
        if os.path.exists(v):
            return v
    return None


def resync(inst, sub_path):
    """Re-time one subtitle by running the alass-pp.sh hook on it, exactly as Bazarr does after a download.
    Returns (status, message)."""
    tools, sub = INSTANCES[inst]["tools"], to_host(inst, sub_path)
    video = find_video(inst, sub_path)
    if not video or not os.path.exists(sub):
        return "FAIL", "video or subtitle file not found"
    try:
        p = subprocess.run(["/bin/sh", f"{tools}/alass-pp.sh", video, sub], capture_output=True, text=True,
                           timeout=3600, env={**os.environ, "ALASS_LOG_SUB": sub_path})
        out = (p.stdout + p.stderr).strip().splitlines()
    except subprocess.TimeoutExpired:
        return "FAIL", "timed out after 60 min"
    last = out[-1].removeprefix("alass: ") if out else "no output"
    if last.startswith(("synced", "already in sync")):
        return "OK", last
    return ("REJECT" if "rejected" in last else "FAIL"), last


# ---------- jobs ----------

JOBS, JOBS_LOCK, JOB_IDS = [], threading.Lock(), itertools.count(1)
QUEUES = {"download": queue.Queue(), "resync": queue.Queue()}


def lang_code(name):
    return split_sub(name)[1].split(".")[0]


def job_view(j):
    done = sum(1 for t in j["tasks"] if t["status"] not in ("queued", "running"))
    return {**{k: j[k] for k in ("id", "action", "inst", "kind", "item_id", "title", "scope", "langs",
                                 "status", "created", "finished")},
            "done": done, "total": len(j["tasks"]), "tasks": j["tasks"]}


def jobs_for(inst, kind, item_id):
    with JOBS_LOCK:
        return [j for j in JOBS if j["inst"] == inst and j["kind"] == kind and j["item_id"] == item_id
                and j["status"] in ("queued", "running")]


def create_job(body):
    action, inst, kind = body.get("action"), body.get("inst"), body.get("kind")
    if action not in QUEUES or inst not in INSTANCES or kind not in ("series", "movies"):
        raise ValueError("bad action, library or kind")
    item_id = int(body.get("id", 0))
    it = next((x for x in arr_items(inst, kind)["items"] if x["id"] == item_id), None)
    if not it:
        raise ValueError("show or movie not found")
    targets = item_targets(inst, kind, it)
    if body.get("season") is not None:
        targets = [t for t in targets if t["season"] == int(body["season"])]
    if body.get("episodes"):
        wanted = {int(e) for e in body["episodes"]}
        targets = [t for t in targets if t["episodeId"] in wanted]
    profile = item_profile(inst, kind, item_id)
    langs = body.get("langs") or ["*"]
    codes = [p["code"] for p in profile] if "*" in langs else langs
    subs = scan_item(inst, it["path"])
    only = body.get("path")
    tasks = []
    for t in targets:
        mine = [s for s in subs if split_sub(os.path.basename(s))[0] == t["base"]]
        label = f"S{t['season']:02d}E{t['number']:02d} {t['title']}" if t["season"] is not None else t["title"]
        if only:
            mine = [s for s in mine if s == only]
            if not mine:
                continue
        for code in ([lang_code(os.path.basename(only))] if only else codes):
            existing = [s for s in mine if lang_code(os.path.basename(s)) == code]
            prof = next((p for p in profile if p["code"] == code), {"hi": False, "forced": False})
            if action == "resync":
                tasks += [{"op": "resync", "label": label, "lang": split_sub(os.path.basename(s))[1], "path": s,
                           "status": "queued", "msg": ""} for s in existing]
            elif existing:
                tasks += [{"op": "replace", "label": label, "lang": split_sub(os.path.basename(s))[1], "path": s,
                           "episodeId": t["episodeId"], "hi": prof["hi"], "forced": prof["forced"],
                           "status": "queued", "msg": ""} for s in existing]
            else:
                tasks.append({"op": "search", "label": label, "lang": code, "path": None, "base": t["base"],
                              "dir": os.path.dirname(t["path"]), "episodeId": t["episodeId"],
                              "hi": prof["hi"], "forced": prof["forced"], "status": "queued", "msg": ""})
    if not tasks:
        raise ValueError("nothing to do: no matching subtitle files" if action == "resync" else "nothing to do")
    job = {"id": next(JOB_IDS), "action": action, "inst": inst, "kind": kind, "item_id": item_id, "title": it["title"],
           "scope": body.get("scopeLabel") or "", "langs": codes, "status": "queued",
           "created": datetime.now().strftime(TS_FMT), "finished": None, "tasks": tasks}
    with JOBS_LOCK:
        JOBS.append(job)
        del JOBS[:-60]
    QUEUES[action].put(job)
    return job


def ids(job, t):
    if job["kind"] == "series":
        return {"seriesid": job["item_id"], "episodeid": t["episodeId"]}
    return {"radarrid": job["item_id"]}


def new_subs(inst, folder, base, code, since):
    """Subtitle files of one language for one video written since a time (container paths)."""
    host = to_host(inst, folder)
    out = []
    for f in os.listdir(host) if os.path.isdir(host) else []:
        if f.lower().endswith(SUB_EXTS) and split_sub(f)[0] == base and lang_code(f) == code \
                and os.path.getmtime(os.path.join(host, f)) >= since - 2:
            out.append(f"{folder}/{f}")
    return out


def run_download(job, t):
    inst, kind = job["inst"], job["kind"]
    what = "episodes" if kind == "series" else "movies"
    bool_s = lambda b: "True" if b else "False"
    start = time.time()
    if t["op"] == "replace":
        path = t["path"]
        folder, base, code = os.path.dirname(path), split_sub(os.path.basename(path))[0], lang_code(os.path.basename(path))
        # keep a copy of the file being replaced
        tools = INSTANCES[inst]["tools"]
        os.makedirs(f"{tools}/backups", exist_ok=True)
        shutil.copy2(to_host(inst, path), f"{tools}/backups/{datetime.now().strftime('%Y%m%d-%H%M%S')}.replaced.{os.path.basename(path)}")
        hist_params = {"episodeid": t["episodeId"]} if kind == "series" else {"radarrid": job["item_id"]}
        hist = bazarr(inst, "GET", f"/api/{what}/history", hist_params).get("data", [])
        entry = next((h for h in hist if h.get("subtitles_path") == path and h.get("provider") and h.get("subs_id")), None)
        if entry:
            bazarr(inst, "POST", f"/api/{what}/blacklist", {**ids(job, t), "provider": entry["provider"],
                   "subs_id": entry["subs_id"], "language": code, "subtitles_path": path})
            how = f"blacklisted the {entry['provider']} subtitle"
        else:
            bazarr(inst, "DELETE", f"/api/{what}/subtitles", {**ids(job, t), "language": code, "forced": bool_s(t["forced"]),
                   "hi": bool_s(".hi" in t["lang"]), "path": path})
            bazarr(inst, "PATCH", f"/api/{what}/subtitles", {**ids(job, t), "language": code,
                   "forced": bool_s(t["forced"]), "hi": bool_s(t["hi"])})
            how = "deleted the old file (no download history)"
    else:
        folder, base, code = t["dir"], t["base"], t["lang"]
        bazarr(inst, "PATCH", f"/api/{what}/subtitles", {**ids(job, t), "language": code,
               "forced": bool_s(t["forced"]), "hi": bool_s(t["hi"])})
        how = "searched"
    if not bazarr_wait(inst, start):
        return "running", f"{how}; Bazarr is still busy, check back later"
    got = new_subs(inst, folder, base, code, start)
    if not got:
        return ("missing" if t["op"] == "replace" else "none"), \
            f"{how}, but no {'other ' if t['op'] == 'replace' else ''}subtitle was found" + \
            ("; the old file is in tools/backups" if t["op"] == "replace" else "")
    synced = ""
    for line in reversed(read(f"{INSTANCES[inst]['tools']}/alass-pp.log").splitlines()[-200:]):
        m = LINE.match(line)
        if m and got[0] in line and epoch(m[1]) >= start - 2:
            synced = {"OK": "alass synced it", "REJECT": "alass rejected its result (left as downloaded)",
                      "FAIL": "alass failed on it (left as downloaded)"}.get(m[2], "")
            break
    t["path"] = got[0]
    return "OK", f"{how}, downloaded a new {split_sub(os.path.basename(got[0]))[1]} subtitle" + (f"; {synced}" if synced else "")


def worker(kind):
    while True:
        job = QUEUES[kind].get()
        job["status"] = "running"
        for t in job["tasks"]:
            t["status"] = "running"
            try:
                if kind == "resync":
                    t["status"], t["msg"] = resync(job["inst"], t["path"])
                else:
                    t["status"], t["msg"] = run_download(job, t)
            except Exception as e:  # noqa: BLE001 - reported on the task
                t["status"], t["msg"] = "FAIL", f"error: {e}"
        job["status"] = "done"
        job["finished"] = datetime.now().strftime(TS_FMT)


def api_overview():
    now = time.time()
    results, runs, last = [], [], None
    index = {}
    for inst in INSTANCES:
        for kind in ("series", "movies"):
            for it in arr_items(inst, kind)["items"]:
                index[(inst, it["path"])] = (kind, it["id"], it["title"])
        hist = parse_log(inst)
        for p, h in hist.items():
            e = h[-1]
            link = index.get((inst, item_root(p)))
            base, lang = split_sub(os.path.basename(p))
            ep = re.search(r"S\d\dE\d\d", base)
            results.append({**{k: e[k] for k in ("ts", "status", "reason", "took", "shift")}, "blocks": len(e["shifts"]),
                            "instance": inst, "path": p, "lang": lang, "ep": ep[0] if ep else "",
                            "kind": "TV" if p.startswith("/tv/") else "Movie",
                            "title": link[2] if link else re.sub(r"\s*\{[^}]*\}", "", p.split("/")[2]),
                            "link": f"{link[0]}/{inst}/{link[1]}" if link else None})
            last = max(last or "", e["ts"])
        start, names = run_info(inst)
        if names:
            finished = [hist[n][-1] for n in names if n in hist and start and epoch(hist[n][-1]["ts"]) >= start]
            window = min(1800.0, now - start) if start else 0
            recent = sum(1 for e in finished if now - epoch(e["ts"]) <= window)
            rate = recent / (window / 60) if window >= 60 else 0
            left = len(names) - len(finished)
            runs.append({"instance": inst, "total": len(names), "done": len(finished), "left": left,
                         "started": start is not None, "rate": round(rate, 2),
                         "eta_min": round(left / rate) if rate and left and len(finished) >= 3 else None})
    runlog = read(f"{INSTANCES['1080p']['tools']}/run-library.log").strip().splitlines()[-8:]
    return {"generated": datetime.fromtimestamp(now).strftime(TS_FMT), "last_activity": last,
            "results": sorted(results, key=lambda e: e["ts"]), "runs": runs, "runlog": runlog}


class Handler(BaseHTTPRequestHandler):
    def send(self, body, ctype, cache="no-store"):
        self.send_response(200)
        self.send_header("Content-Type", ctype)
        self.send_header("Cache-Control", cache)
        if len(body) > 4096 and ctype.startswith(("application/json", "text/")) and "gzip" in self.headers.get("Accept-Encoding", ""):
            body = gzip.compress(body, 3)
            self.send_header("Content-Encoding", "gzip")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_POST(self):
        if self.path != "/api/jobs":
            self.send_error(404)
            return
        try:
            body = json.loads(self.rfile.read(int(self.headers.get("Content-Length", 0)) or 0) or b"{}")
            job = create_job(body)
            return self.send(json.dumps(job_view(job)).encode(), "application/json")
        except ValueError as e:
            data, code = json.dumps({"error": str(e)}).encode(), 400
        except Exception as e:  # noqa: BLE001
            data, code = json.dumps({"error": f"couldn't start: {e}"}).encode(), 502
        self.send_response(code)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def do_GET(self):
        global LAST_HIT
        LAST_HIT = time.time()
        url = urllib.parse.urlparse(self.path)
        q = {k: v[0] for k, v in urllib.parse.parse_qs(url.query).items()}
        if url.path == "/api/jobs":
            with JOBS_LOCK:
                return self.send(json.dumps([job_view(j) for j in reversed(JOBS)]).encode(), "application/json")
        inst, kind = q.get("inst", "1080p"), q.get("kind", "series")
        if inst not in INSTANCES or kind not in ("series", "movies"):
            self.send_error(400)
            return
        try:
            if url.path == "/api/data":
                return self.send(json.dumps(api_overview()).encode(), "application/json")
            if url.path == "/api/library":
                return self.send(json.dumps(api_library(inst, kind)).encode(), "application/json")
            if url.path == "/api/item":
                return self.send(json.dumps(api_item(inst, kind, int(q.get("id", 0)))).encode(), "application/json")
            if url.path in ("/poster", "/fanart"):
                img = poster(inst, kind, int(q.get("id", 0)), url.path[1:])
                if not img:
                    self.send_error(404)
                    return
                return self.send(img[0], img[1], "max-age=86400")
            if url.path in ("/", "/index.html"):
                return self.send(read(f"{APP}/index.html").encode(), "text/html; charset=utf-8")
        except (BrokenPipeError, ConnectionResetError):
            return
        self.send_error(404)

    def log_message(self, *args):
        pass


LAST_HIT = 0.0
IDLE_AFTER = 600  # stop refreshing the media scan and arr lists when nobody has used the dashboard for 10 minutes


def warm():
    # keep the media scan and arr lists fresh so pages open quickly
    while True:
        if time.time() - LAST_HIT > IDLE_AFTER:
            time.sleep(150)
            continue
        for inst in INSTANCES:
            try:
                scan(inst)
                arr_items(inst, "series")
                arr_items(inst, "movies")
            except Exception:  # noqa: BLE001
                pass
        time.sleep(150)


if __name__ == "__main__":
    import signal
    signal.signal(signal.SIGTERM, lambda *a: os._exit(0))  # exit at once on docker stop
    threading.Thread(target=warm, daemon=True).start()
    for k in QUEUES:
        threading.Thread(target=worker, args=(k,), daemon=True).start()
    ThreadingHTTPServer(("0.0.0.0", PORT), Handler).serve_forever()
