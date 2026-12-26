# Speech transcripts for subtitle timing. GET /words?path=<video under /media> returns the video's transcript as
# word times ("#lang=<code> prob=<p> delay=<s> model=<m>" header, then "start<TAB>end<TAB>word" per line, seconds on
# the video's own timeline: the audio track's start delay is added). One video is transcribed at a time; results
# are cached in /work/cache by the same key alass-pp.sh uses (md5 of "<file name> <size>"), so other requests wait.
# The next video is decoded while the current one is transcribed (at most one decoded video waits), and memory is
# handed back to the system after every job. A file whose audio decodes to under 90% of its duration is still
# being written or damaged: it gets an error and no cache file. LAN-only, no login.
import ctypes, gc, hashlib, os, threading, time, urllib.parse
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import av
import numpy as np
from faster_whisper import WhisperModel

MODEL = os.environ.get("ASR_MODEL", "base")
THREADS = int(os.environ.get("ASR_THREADS", "3"))
CACHE = "/work/cache"
MIN_AUDIO = 0.9          # decoded audio / container duration below this: the file is incomplete
os.makedirs(CACHE, exist_ok=True)
model_lock = threading.Lock()        # one transcription at a time
decode_slot = threading.Semaphore(1)  # one decode at a time, and at most one decoded video waiting for the model
dst_locks, dst_guard = {}, threading.Lock()
model = WhisperModel(MODEL, device="cpu", compute_type="int8", cpu_threads=THREADS)
try:
    libc = ctypes.CDLL("libc.so.6")
except OSError:
    libc = None

def log(msg):
    print(time.strftime("%Y-%m-%d %H:%M:%S"), msg, flush=True)

def key(path):
    return hashlib.md5(("%s %d\n" % (os.path.basename(path), os.path.getsize(path))).encode()).hexdigest()

def release_memory():
    gc.collect()
    if libc:
        libc.malloc_trim(0)

# the audio track's language tag (ISO 639-2) as a whisper language code; untagged tracks are detected from the
# speech, which can go wrong when a film opens with music (The Incredible Hulk came out as Portuguese)
LANGS = {"eng": "en", "rus": "ru", "ukr": "uk", "swe": "sv", "fra": "fr", "fre": "fr", "ger": "de", "deu": "de",
         "spa": "es", "ita": "it", "por": "pt", "jpn": "ja", "kor": "ko", "chi": "zh", "zho": "zh", "dan": "da",
         "nor": "no", "nob": "no", "fin": "fi", "pol": "pl", "dut": "nl", "nld": "nl", "cze": "cs", "ces": "cs",
         "hun": "hu", "tur": "tr", "gre": "el", "ell": "el", "heb": "he", "ara": "ar", "hin": "hi", "tha": "th",
         "ice": "is", "isl": "is", "rum": "ro", "ron": "ro", "bul": "bg", "srp": "sr", "hrv": "hr"}

def decode(path):
    """Decode the video's default audio track to 16 kHz mono float32. Returns (audio, delay, lang).
    PyAV (the ffmpeg libraries that come with faster-whisper) probes and decodes; the result is bit-for-bit what
    `ffmpeg -ac 1 -ar 16000 -f s16le` gives. The samples go straight into one float32 array."""
    c = av.open(path)
    try:
        video = next((s for s in c.streams if s.type == "video"), None)
        audio = [s for s in c.streams if s.type == "audio"]
        if not audio:
            raise RuntimeError("no audio")
        # the stream ffmpeg (and so alass-pp.sh's delay check) picks by default: most channels, first on a tie
        a = max(audio, key=lambda s: (s.channels or 0, -s.index))
        def start(s):
            return float(s.start_time * s.time_base) if s is not None and s.start_time is not None else 0.0
        delay = start(a) - start(video)
        if abs(delay) < 0.005:
            delay = 0.0
        duration = c.duration / 1e6 if c.duration else None
        lang = LANGS.get((a.metadata or {}).get("language", "").lower())
        rs = av.AudioResampler(format="s16", layout="mono", rate=16000)
        out = np.empty(int((duration or 3600) * 16000 * 1.02) + 16000 * 30, np.float32)
        pos = 0
        def put(frames):
            nonlocal out, pos
            for fr in frames:
                x = fr.to_ndarray().reshape(-1)
                if pos + len(x) > len(out):
                    out = np.concatenate([out, np.empty(len(out), np.float32)])
                out[pos:pos + len(x)] = x
                out[pos:pos + len(x)] /= 32768
                pos += len(x)
        for pkt in c.demux(a):
            for fr in pkt.decode():
                put(rs.resample(fr))
        put(rs.resample(None))
    finally:
        c.close()
    audio16 = out[:pos].copy()
    del out
    seconds = len(audio16) / 16000
    if duration and seconds + max(delay, 0) < MIN_AUDIO * duration:
        raise RuntimeError("incomplete file: %.0f s of audio in a %.0f s video (still being written or damaged)" % (seconds, duration))
    return audio16, delay, lang

def transcribe(name, audio16, delay, lang, dst):
    t0 = time.time()
    segs, info = model.transcribe(audio16, language=lang, word_timestamps=True, vad_filter=True,
                                  condition_on_previous_text=False, beam_size=5)
    tmp = dst + ".tmp"
    n = 0
    with open(tmp, "w", encoding="utf-8") as f:
        f.write("#lang=%s prob=%.2f delay=%.3f model=%s beam=5 batch=0\n" % (info.language, info.language_probability, delay, MODEL))
        for s in segs:
            for w in s.words or []:
                if w.end > w.start and w.word.strip():
                    f.write("%.2f\t%.2f\t%s\n" % (w.start + delay, w.end + delay, w.word.strip()))
                    n += 1
    os.replace(tmp, dst)
    log("transcribed %s: lang=%s words=%d audio=%.0fs in %.0fs" % (name, info.language, n, len(audio16) / 16000,
                                                                    time.time() - t0))

def process(path, dst):
    with dst_guard:
        one = dst_locks.setdefault(dst, threading.Lock())
    with one:                                # two requests for the same video: the second finds the result
        if os.path.exists(dst):
            return
        locked = False
        audio16 = None
        try:
            with decode_slot:                # decode now, while another video may still be transcribing
                audio16, delay, lang = decode(path)
                model_lock.acquire()
                locked = True
            transcribe(os.path.basename(path), audio16, delay, lang, dst)
        finally:
            if locked:
                model_lock.release()
            audio16 = None
            release_memory()
            with dst_guard:
                dst_locks.pop(dst, None)

class Handler(BaseHTTPRequestHandler):
    def do_GET(self):
        u = urllib.parse.urlparse(self.path)
        q = urllib.parse.parse_qs(u.query)
        if u.path != "/words" or "path" not in q:
            return self.reply(404, "use /words?path=/media/...\n")
        path = os.path.realpath(q["path"][0])
        if not path.startswith("/media/") or not os.path.isfile(path):
            return self.reply(404, "no such video: %s\n" % path)
        dst = os.path.join(CACHE, key(path) + ".words")
        try:
            if not os.path.exists(dst):
                process(path, dst)
            with open(dst, encoding="utf-8") as f:
                self.reply(200, f.read())
        except Exception as e:
            log("failed %s: %s" % (path, e))
            self.reply(500, "failed: %s\n" % e)

    def reply(self, code, body):
        b = body.encode()
        self.send_response(code)
        self.send_header("Content-Type", "text/plain; charset=utf-8")
        self.send_header("Content-Length", str(len(b)))
        self.end_headers()
        self.wfile.write(b)

    def log_message(self, *a):
        pass

log("ready, model=%s threads=%d" % (MODEL, THREADS))
import signal
signal.signal(signal.SIGTERM, lambda *a: os._exit(0))  # exit at once on docker stop
ThreadingHTTPServer(("0.0.0.0", 8900), Handler).serve_forever()
