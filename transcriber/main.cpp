// transcriber: word times for a stream of speech.
//
//   ffmpeg ... -f s16le -ac 1 -ar 16000 - | transcriber --model ggml-base.bin --vad ggml-silero.bin
//
// Reads 16 kHz mono s16le samples on stdin and writes tab-separated lines on stdout:
//   lang <code> <probability>
//   word <start s> <end s> <text>
//   progress <seconds of audio read so far that are done>
//   end <seconds of audio>
//
// Speech is cut out of the stream with a voice detector and decoded in 30 s windows. Only the audio still needed is
// kept in memory, so a three hour film needs no more than a short clip. Window stepping, the split into words and the
// clean-up of implausibly long words follow faster-whisper 1.2, which the matching thresholds were tuned on.
#include "whisper.h"
#include "ggml-backend.h"

#include <algorithm>
#include <cmath>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <deque>
#include <string>
#include <vector>

#ifdef _WIN32
#include <fcntl.h>
#include <io.h>
#endif

namespace {

constexpr int RATE = 16000;
constexpr int VAD_WINDOW = 512;
constexpr float VAD_ON = 0.5f;
constexpr float VAD_OFF = 0.35f;
constexpr int64_t MIN_SILENCE = 2 * RATE;
constexpr int64_t PAD = RATE * 2 / 5;
constexpr size_t CHUNK = 30 * RATE;

struct Word {
    std::string text;
    int tokens;
    double start, end;
};

// Collects speech from the stream. `audio` holds speech only, back to back; `spans` maps it to the original times.
class SpeechBuffer {
public:
    explicit SpeechBuffer(whisper_vad_context * vad) : vad(vad) { whisper_vad_reset_state(vad); }

    void feed(const float * samples, size_t n) {
        raw.insert(raw.end(), samples, samples + n);
        const size_t windows = (raw_start + (int64_t) raw.size() - scanned) / VAD_WINDOW;
        if (windows > 0) scan(windows * VAD_WINDOW);
        forget();
    }

    void finish() {
        const int64_t total = raw_start + (int64_t) raw.size();
        if (total > scanned) scan((size_t) (total - scanned));
        if (speaking) take(silence_from ? std::min(total, silence_from + PAD) : total);
        speaking = false;
    }

    void consume(size_t n) {
        audio.erase(audio.begin(), audio.begin() + n);
        offset += (int64_t) n;
        while (spans.size() > 1 && spans[1].at <= offset) spans.pop_front();
    }

    // original time of a moment in the joined speech; `near` picks the span so both ends of a word use the same one
    double original(double t, double near) const {
        const int64_t s = (int64_t) (near * RATE);
        size_t i = 0;
        while (i + 1 < spans.size() && spans[i + 1].at <= s) ++i;
        return t + (double) (spans[i].from - spans[i].at) / RATE;
    }

    double now() const { return (double) offset / RATE; }

    std::vector<float> audio;

private:
    struct Span { int64_t at, from; };

    void scan(size_t n) {
        const float * p = raw.data() + (scanned - raw_start);
        if (!whisper_vad_detect_speech_no_reset(vad, p, (int) n)) {
            std::fprintf(stderr, "voice detection failed\n");
            std::exit(1);
        }
        const float * probs = whisper_vad_probs(vad);
        for (int i = 0, m = whisper_vad_n_probs(vad); i < m; ++i) step(probs[i], scanned + (int64_t) i * VAD_WINDOW);
        scanned += (int64_t) n;
        if (speaking) take(silence_from ? silence_from : scanned);
    }

    void step(float p, int64_t at) {
        if (p >= VAD_ON) {
            silence_from = 0;
            if (!speaking) {
                speaking = true;
                taken = std::max<int64_t>(std::max<int64_t>(0, at - PAD), taken);
                spans.push_back({ offset + (int64_t) audio.size(), taken });
            }
        } else if (p < VAD_OFF && speaking) {
            if (!silence_from) silence_from = at;
            if (at - silence_from >= MIN_SILENCE) {
                take(silence_from + PAD);
                speaking = false;
                silence_from = 0;
            }
        }
    }

    void take(int64_t to) {
        if (to <= taken) return;
        audio.insert(audio.end(), raw.begin() + (taken - raw_start), raw.begin() + (to - raw_start));
        taken = to;
    }

    void forget() {
        const int64_t keep = std::max<int64_t>(raw_start, speaking ? taken : scanned - PAD - VAD_WINDOW);
        raw.erase(raw.begin(), raw.begin() + (keep - raw_start));
        raw_start = keep;
    }

    whisper_vad_context * vad;
    std::vector<float> raw;
    std::deque<Span> spans;
    int64_t raw_start = 0, scanned = 0, taken = 0, silence_from = 0, offset = 0;
    bool speaking = false;
};

bool ends_utf8(const std::string & s) {
    size_t i = 0;
    while (i < s.size()) {
        const unsigned char c = (unsigned char) s[i];
        const size_t n = c < 0x80 ? 1 : c >> 5 == 6 ? 2 : c >> 4 == 14 ? 3 : c >> 3 == 30 ? 4 : 1;
        if (i + n > s.size()) return false;
        i += n;
    }
    return true;
}

std::string strip(const std::string & s) {
    const auto a = s.find_first_not_of(" \t\r\n");
    return a == std::string::npos ? "" : s.substr(a, s.find_last_not_of(" \t\r\n") - a + 1);
}

bool within(const std::string & s, const char * set) { return std::strstr(set, s.c_str()) != nullptr; }

bool spaceless(const std::string & lang) {
    for (const char * l : { "zh", "ja", "th", "lo", "my", "yue" }) if (lang == l) return true;
    return false;
}

struct Token { std::string text; double end; };

std::vector<Word> split_words(const std::vector<Token> & tokens, const std::string & lang) {
    std::vector<Word> pieces;
    std::string text;
    int count = 0;
    double from = 0;
    for (const auto & t : tokens) {
        text += t.text;
        ++count;
        if (!ends_utf8(text)) continue;
        pieces.push_back({ text, count, from, t.end });
        from = t.end;
        text.clear();
        count = 0;
    }
    if (spaceless(lang)) return pieces;
    std::vector<Word> words;
    for (auto & p : pieces) {
        const bool punctuation = within(strip(p.text), "!\"#$%&'()*+,-./:;<=>?@[\\]^_`{|}~");
        if (words.empty() || p.text[0] == ' ' || punctuation) {
            words.push_back(p);
        } else {
            words.back().text += p.text;
            words.back().tokens += p.tokens;
            words.back().end = p.end;
        }
    }
    return words;
}

void merge_punctuation(std::vector<Word> & w) {
    const char * before = "\"'\u201c\u00bf([{-";
    const char * after = "\"'.\u3002,\uff0c!\uff01?\uff1f:\uff1a\u201d)]}\u3001";
    for (int i = (int) w.size() - 2, j = (int) w.size() - 1; i >= 0; --i) {
        if (!w[i].text.empty() && w[i].text[0] == ' ' && within(strip(w[i].text), before)) {
            w[j].text = w[i].text + w[j].text;
            w[j].tokens += w[i].tokens;
            w[i].text.clear();
            w[i].tokens = 0;
        } else {
            j = i;
        }
    }
    for (size_t i = 0, j = 1; j < w.size(); ++j) {
        if (!(w[i].text.size() && w[i].text.back() == ' ') && within(w[j].text, after)) {
            w[i].text += w[j].text;
            w[i].tokens += w[j].tokens;
            w[j].text.clear();
            w[j].tokens = 0;
        } else {
            i = j;
        }
    }
}

double median(std::vector<double> v) {
    if (v.empty()) return 0;
    std::sort(v.begin(), v.end());
    const size_t m = v.size() / 2;
    return v.size() % 2 ? v[m] : (v[m - 1] + v[m]) / 2;
}

whisper_alignment_heads_preset heads_for(whisper_context * ctx, const std::string & model) {
    const bool en = !whisper_is_multilingual(ctx);
    switch (whisper_model_n_text_layer(ctx)) {
        case 4:
            // large-v3-turbo also has 4 text layers, but 32 audio layers
            if (whisper_model_n_audio_layer(ctx) > 4) return WHISPER_AHEADS_LARGE_V3_TURBO;
            return en ? WHISPER_AHEADS_TINY_EN : WHISPER_AHEADS_TINY;
        case 6: return en ? WHISPER_AHEADS_BASE_EN : WHISPER_AHEADS_BASE;
        case 12: return en ? WHISPER_AHEADS_SMALL_EN : WHISPER_AHEADS_SMALL;
        case 24: return en ? WHISPER_AHEADS_MEDIUM_EN : WHISPER_AHEADS_MEDIUM;
        default:
            if (model.find("v1") != std::string::npos) return WHISPER_AHEADS_LARGE_V1;
            if (model.find("v2") != std::string::npos) return WHISPER_AHEADS_LARGE_V2;
            return WHISPER_AHEADS_LARGE_V3;
    }
}

whisper_context * load(const std::string & path, whisper_alignment_heads_preset heads) {
    whisper_context_params cp = whisper_context_default_params();
    cp.use_gpu = false;
    cp.flash_attn = false; // word alignment needs the decoder's plain attention weights, see encoder.patch for the rest
    cp.dtw_token_timestamps = heads != WHISPER_AHEADS_NONE;
    cp.dtw_aheads_preset = heads;
    return whisper_init_from_file_with_params(path.c_str(), cp);
}

class Decoder {
public:
    Decoder(whisper_context * ctx, std::string lang, int threads, int beam) : ctx(ctx), lang(std::move(lang)) {
        wp = whisper_full_default_params(beam > 1 ? WHISPER_SAMPLING_BEAM_SEARCH : WHISPER_SAMPLING_GREEDY);
        wp.beam_search.beam_size = beam;
        wp.greedy.best_of = 5;
        wp.n_threads = threads;
        wp.no_context = true;
        wp.suppress_nst = true;
        wp.print_progress = wp.print_realtime = wp.print_timestamps = false;
        wp.encoder_begin_callback = [](whisper_context *, whisper_state *, void * d) { return ((Decoder *) d)->encodes++ == 0; };
        wp.encoder_begin_callback_user_data = this;
    }

    // Decodes one window from the front of the buffer and drops what it covered.
    void window(SpeechBuffer & speech) {
        const size_t n = std::min(speech.audio.size(), CHUNK);
        const double base = speech.now();
        if (n < RATE / 10) return speech.consume(n);
        if (lang.empty()) detect(speech.audio.data(), (int) n);

        encodes = 0;
        wp.language = lang.c_str();
        const int rc = whisper_full(ctx, wp, speech.audio.data(), (int) n);
        if (rc != 0) {
            std::fprintf(stderr, "decoding failed (%d)\n", rc);
            std::exit(1);
        }
        const double last = emit(speech, base);
        // A second pass over the same window means more speech follows the last word: go on from there.
        // Otherwise the window is done, unless the last words are cut off by its end.
        const bool more = encodes > 1 || (n == CHUNK && last > base + 29);
        size_t step = more && last > base ? (size_t) ((last - base) * RATE) : n;
        speech.consume(std::min(n, std::max<size_t>(step, RATE / 2)));
    }

private:
    void detect(const float * pcm, int n) {
        std::vector<float> probs(whisper_lang_max_id() + 1);
        if (whisper_pcm_to_mel(ctx, pcm, n, wp.n_threads) != 0) std::exit(1);
        const int id = whisper_lang_auto_detect(ctx, 0, wp.n_threads, probs.data());
        if (id < 0) std::exit(1);
        lang = whisper_lang_str(id);
        std::printf("lang\t%s\t%.2f\n", lang.c_str(), probs[id]);
    }

    double emit(SpeechBuffer & speech, double base) {
        const int segments = whisper_full_n_segments(ctx);
        std::vector<Token> tokens;
        std::vector<int> per_segment;
        for (int s = 0; s < segments; ++s) {
            int count = 0;
            for (int t = 0, m = whisper_full_n_tokens(ctx, s); t < m; ++t) {
                const auto d = whisper_full_get_token_data(ctx, s, t);
                if (d.id >= whisper_token_eot(ctx)) continue;
                // t_dtw is where the token ends, which is where the next one starts
                tokens.push_back({ whisper_token_to_str(ctx, d.id), d.t_dtw / 100.0 });
                ++count;
            }
            per_segment.push_back(count);
        }
        for (size_t i = 1; i < tokens.size(); ++i) tokens[i].end = std::max(tokens[i].end, tokens[i - 1].end);
        auto words = split_words(tokens, lang);

        std::vector<double> lengths;
        for (const auto & w : words) if (w.end != w.start) lengths.push_back(w.end - w.start);
        const double typical = std::min(0.7, median(lengths)), longest = typical * 2;
        const char * stops = ".\u3002!\uff01?\uff1f";
        for (size_t i = 1; i < words.size() && !lengths.empty(); ++i) {
            if (words[i].end - words[i].start <= longest) continue;
            if (within(words[i].text, stops)) words[i].end = words[i].start + longest;
            else if (within(words[i - 1].text, stops)) words[i].start = words[i].end - longest;
        }
        merge_punctuation(words);

        double last = base;
        size_t k = 0;
        for (int s = 0; s < segments; ++s) {
            std::vector<Word> seg;
            for (int saved = 0; k < words.size() && saved < per_segment[s]; ++k) {
                saved += words[k].tokens;
                if (!words[k].text.empty()) seg.push_back({ words[k].text, 0, base + words[k].start, base + words[k].end });
            }
            if (seg.empty()) continue;
            const double from = base + whisper_full_get_segment_t0(ctx, s) / 100.0;
            const double to = base + whisper_full_get_segment_t1(ctx, s) / 100.0;
            tidy(seg, from, to, typical, longest);
            last = last_speech = seg.back().end;
            for (const auto & w : seg) {
                const std::string text = strip(w.text);
                const double mid = (w.start + w.end) / 2;
                if (w.end - w.start < 0.005 || text.empty()) continue;
                std::printf("word\t%.2f\t%.2f\t%s\n", speech.original(w.start, mid), speech.original(w.end, mid), text.c_str());
            }
        }
        return last;
    }

    // After a pause the first words tend to swallow the silence before them: shorten them.
    void tidy(std::vector<Word> & w, double from, double to, double typical, double longest) const {
        if (w[0].end - last_speech > typical * 4 &&
            (w[0].end - w[0].start > longest || (w.size() > 1 && w[1].end - w[0].start > longest * 2))) {
            if (w.size() > 1 && w[1].end - w[1].start > longest) {
                w[0].end = w[1].start = std::max(w[1].end / 2, w[1].end - longest);
            }
            w[0].start = std::max(0.0, w[0].end - longest);
        }
        if (from < w[0].end && from - 0.5 > w[0].start) {
            w[0].start = std::max(0.0, std::min(w[0].end - typical, from));
        }
        if (to > w.back().start && to + 0.5 < w.back().end) {
            w.back().end = std::max(w.back().start + typical, to);
        }
    }

    whisper_context * ctx;
    whisper_full_params wp;
    std::string lang;
    double last_speech = 0;
    int encodes = 0;
};

[[noreturn]] void usage() {
    std::fprintf(stderr, "usage: transcriber --model FILE --vad FILE [--language CODE] [--threads N] [--beam N]\n");
    std::exit(2);
}

} // namespace

int main(int argc, char ** argv) {
    std::string model, vad_model, lang;
    int threads = 2, beam = 5;
    for (int i = 1; i < argc; ++i) {
        const std::string a = argv[i];
        if (i + 1 >= argc) usage();
        const char * v = argv[++i];
        if (a == "--model") model = v;
        else if (a == "--vad") vad_model = v;
        else if (a == "--language") lang = std::strcmp(v, "auto") ? v : "";
        else if (a == "--threads") threads = std::max(1, std::atoi(v));
        else if (a == "--beam") beam = std::max(1, std::atoi(v));
        else usage();
    }
    if (model.empty() || vad_model.empty()) usage();
#ifdef _WIN32
    _setmode(_fileno(stdin), _O_BINARY);
    _setmode(_fileno(stdout), _O_BINARY);
#endif
    whisper_log_set([](ggml_log_level level, const char * text, void *) {
        if (level == GGML_LOG_LEVEL_ERROR && !std::strstr(text, "encoder_begin_callback")) std::fputs(text, stderr);
    }, nullptr);
    ggml_backend_load_all();

    // The word alignment preset depends on the model's size, which is only known once it is loaded.
    whisper_context * ctx = load(model, WHISPER_AHEADS_NONE);
    if (!ctx) { std::fprintf(stderr, "could not load the model %s\n", model.c_str()); return 1; }
    const auto heads = heads_for(ctx, model);
    whisper_free(ctx);
    ctx = load(model, heads);

    whisper_vad_context_params vp = whisper_vad_default_context_params();
    vp.n_threads = 1;
    vp.use_gpu = false;
    whisper_vad_context * vad = whisper_vad_init_from_file_with_params(vad_model.c_str(), vp);
    if (!ctx || !vad) { std::fprintf(stderr, "could not load the models\n"); return 1; }

    if (!whisper_is_multilingual(ctx)) lang = "en";
    if (!lang.empty() && whisper_lang_id(lang.c_str()) < 0) lang.clear();
    if (!lang.empty()) std::printf("lang\t%s\t1.00\n", lang.c_str());

    SpeechBuffer speech(vad);
    Decoder decoder(ctx, lang, threads, beam);
    std::vector<int16_t> in(RATE * 4);
    std::vector<float> pcm(in.size());
    int64_t total = 0;
    for (;;) {
        const size_t n = std::fread(in.data(), sizeof(int16_t), in.size(), stdin);
        if (n == 0) break;
        for (size_t i = 0; i < n; ++i) pcm[i] = in[i] / 32768.0f;
        speech.feed(pcm.data(), n);
        total += (int64_t) n;
        while (speech.audio.size() >= CHUNK) decoder.window(speech);
        std::printf("progress\t%.0f\n", (double) total / RATE);
        std::fflush(stdout);
    }
    speech.finish();
    while (!speech.audio.empty()) decoder.window(speech);
    std::printf("end\t%.2f\n", (double) total / RATE);
    std::fflush(stdout);
    whisper_vad_free(vad);
    whisper_free(ctx);
    return 0;
}
