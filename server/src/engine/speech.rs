//! Lines a subtitle up with where speech is heard, without knowing what is said.
//!
//! This is the method of ffsubsync 0.5: the audio becomes a row of 10 ms steps marked speech or silence, the subtitle
//! becomes another, and the best offset is the one where they agree most. ffsubsync does this with Fourier transforms.
//! A subtitle is only a few hundred intervals, though, so running totals give the same score directly.

use crate::srt::Cue;
use regex::Regex;
use std::sync::LazyLock;

pub const RATE: f64 = 100.0;
const MAX_CUE: f64 = 10.0;

pub struct Speech {
    /// `totals[i]` is the sum of the first `i` steps, +1 for speech and -1 for silence.
    totals: Vec<i32>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Fit {
    pub score: f64,
    /// Seconds to add after scaling.
    pub offset: f64,
    pub scale: f64,
}

/// Steps where the subtitle shows dialogue, and how many steps it covers in all.
struct Shown {
    spans: Vec<(i64, i64)>,
    len: i64,
}

impl Speech {
    pub fn new(steps: impl Iterator<Item = bool>) -> Self {
        let mut totals = vec![0];
        let mut sum = 0;
        for s in steps {
            sum += if s { 1 } else { -1 };
            totals.push(sum);
        }
        Speech { totals }
    }

    fn steps(&self) -> usize {
        self.totals.len() - 1
    }

    pub fn has_speech(&self) -> bool {
        self.totals.windows(2).any(|w| w[1] > w[0])
    }

    /// Compact form for the cache: the number of steps, then one bit per step.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = (self.steps() as u32).to_le_bytes().to_vec();
        out.resize(4 + self.steps().div_ceil(8), 0);
        for (i, w) in self.totals.windows(2).enumerate() {
            if w[1] > w[0] {
                out[4 + i / 8] |= 1 << (i % 8);
            }
        }
        out
    }

    pub fn from_bytes(bytes: &[u8]) -> Option<Self> {
        let (head, bits) = bytes.split_first_chunk::<4>()?;
        let n = u32::from_le_bytes(*head) as usize;
        (bits.len() == n.div_ceil(8)).then(|| Speech::new((0..n).map(|i| bits[i / 8] >> (i % 8) & 1 == 1)))
    }

    fn total(&self, i: i64) -> i64 {
        self.totals[i.clamp(0, self.steps() as i64) as usize] as i64
    }

    /// Best offset for a subtitle stretched by `scale`, as (score, steps).
    fn best(&self, cues: &[Cue], scale: f64, max: i64) -> (f64, i64) {
        let shown = shown(cues, scale);
        let weight = 2.0 * (1.0 / scale).min(1.0);
        let mut best = (f64::NEG_INFINITY, 0);
        for off in (1 - max..=max).rev() {
            let all = self.total(shown.len + off) - self.total(off);
            let heard: i64 = shown.spans.iter().map(|&(a, b)| self.total(b + off) - self.total(a + off)).sum();
            let score = weight * heard as f64 - all as f64;
            if score > best.0 {
                best = (score, off);
            }
        }
        best
    }

    /// Best single offset within `max` seconds, keeping the speed.
    pub fn offset(&self, cues: &[Cue], max: f64) -> f64 {
        self.best(cues, 1.0, (max * RATE) as i64).1 as f64 / RATE
    }

    /// Best offset together with a change of speed: the usual frame-rate ratios, then a search between 0.9 and 1.1.
    pub fn fit(&self, cues: &[Cue], max: f64) -> Fit {
        let max = (max * RATE) as i64;
        let at = |scale: f64| {
            let (score, steps) = self.best(cues, scale, max);
            Fit { score, offset: steps as f64 / RATE, scale }
        };
        let ratios = [24.0 / 23.976, 25.0 / 23.976, 25.0 / 24.0];
        let mut best = at(1.0);
        let tried = ratios.iter().copied().chain(ratios.iter().map(|r| 1.0 / r)).map(&at);
        for f in tried.chain(golden_section(&at)) {
            if f.score > best.score {
                best = f;
            }
        }
        best
    }
}

/// Golden-section search for the best scale, to within 0.0001. Returns what its last steps found.
fn golden_section(at: &impl Fn(f64) -> Fit) -> Vec<Fit> {
    let phi = (5f64.sqrt() - 1.0) / 2.0;
    let phi2 = (3.0 - 5f64.sqrt()) / 2.0;
    let (mut a, mut h) = (0.9, 1.1 - 0.9);
    let steps = ((1e-4_f64 / h).ln() / phi.ln()).ceil() as usize;
    let mut c = a + phi2 * h;
    let mut d = a + phi * h;
    let mut fc = at(c);
    let mut fd = at(d);
    let mut last = Vec::new();
    for k in 0..steps - 1 {
        h *= phi;
        let found = if fc.score > fd.score {
            (d, fd) = (c, fc);
            c = a + phi2 * h;
            fc = at(c);
            fc
        } else {
            a = c;
            (c, fc) = (d, fd);
            d = a + phi * h;
            fd = at(d);
            fd
        };
        if k == steps - 2 {
            last.push(found);
        }
    }
    last
}

fn shown(cues: &[Cue], scale: f64) -> Shown {
    let micros = |s: f64| (s * 1e6).round_ties_even() / 1e6;
    let mut spans: Vec<(i64, i64)> = Vec::with_capacity(cues.len());
    let mut end = 0f64;
    for (i, c) in cues.iter().enumerate() {
        let from = micros(c.start_secs() * scale);
        let to = micros(c.end_secs().min(c.start_secs() + MAX_CUE) * scale);
        end = end.max(to);
        if is_dialogue(&c.text, i == 0 || i + 1 == cues.len()) {
            let a = (from * RATE).round_ties_even() as i64;
            spans.push((a, a + ((to - from) * RATE).round_ties_even() as i64));
        }
    }
    let len = (end * RATE) as i64 + 2;
    spans.sort_unstable();
    let mut merged: Vec<(i64, i64)> = Vec::with_capacity(spans.len());
    for (a, b) in spans {
        let b = b.min(len);
        if b <= a {
            continue;
        }
        match merged.last_mut() {
            Some(last) if a <= last.1 => last.1 = last.1.max(b),
            _ => merged.push((a, b)),
        }
    }
    Shown { spans: merged, len }
}

static TAG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"<[^>]+>").unwrap());

/// False for sound descriptions, music notes and the credits often put in the first or last line.
fn is_dialogue(text: &str, edge: bool) -> bool {
    let text = TAG.replace_all(text, "");
    let text = text.trim();
    let (Some(first), Some(last)) = (text.chars().next(), text.chars().next_back()) else { return false };
    let close = match first {
        '(' => ')',
        '{' => '}',
        '[' => ']',
        '（' => '）',
        '【' => '】',
        '「' => '」',
        _ => '\0',
    };
    if last == close || text.chars().all(|c| c.is_whitespace() || "♪♫♬♩🎵🎶".contains(c)) {
        return false;
    }
    !(edge && (text.to_lowercase().contains("english") || text.contains(" - ")))
}

/// Marks 10 ms steps of mono samples as speech or silence.
pub struct Detector {
    vad: webrtc_vad::Vad,
    frame: usize,
    rest: Vec<i16>,
    pub steps: Vec<bool>,
}

impl Detector {
    /// As ffsubsync does it: 48 kHz and the strictest setting.
    pub fn strict() -> Self {
        Self::with(webrtc_vad::SampleRate::Rate48kHz, webrtc_vad::VadMode::VeryAggressive, 480)
    }

    /// As alass does it: 8 kHz and the most lenient setting.
    pub fn lenient() -> Self {
        Self::with(webrtc_vad::SampleRate::Rate8kHz, webrtc_vad::VadMode::Quality, 80)
    }

    fn with(rate: webrtc_vad::SampleRate, mode: webrtc_vad::VadMode, frame: usize) -> Self {
        let vad = webrtc_vad::Vad::new_with_rate_and_mode(rate, mode);
        Detector { vad, frame, rest: Vec::new(), steps: Vec::new() }
    }

    pub fn sample_rate(&self) -> u32 {
        self.frame as u32 * 100
    }

    pub fn feed(&mut self, samples: &[i16]) {
        self.rest.extend_from_slice(samples);
        let whole = self.rest.len() / self.frame * self.frame;
        for frame in self.rest[..whole].chunks_exact(self.frame) {
            self.steps.push(self.vad.is_voice_segment(frame).unwrap_or(false));
        }
        self.rest.drain(..whole);
    }

    /// Stretches of speech of half a second or more, the way alass finds them in audio files.
    pub fn spans(&self) -> Vec<Cue> {
        let mut spans = Vec::new();
        let mut start = None;
        for (i, speech) in self.steps.iter().chain([&false]).enumerate() {
            match (speech, start) {
                (true, None) => start = Some(i),
                (false, Some(from)) => {
                    let last = i - 1;
                    if last - from >= 50 {
                        let ms = |step: usize| step as i64 * 10;
                        spans.push(Cue { start: ms(from), end: ms(last), extra: String::new(), text: String::new() });
                    }
                    start = None;
                }
                _ => {}
            }
        }
        spans
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_form_round_trips() {
        let s = Speech::new((0..1003).map(|i| i % 7 < 3));
        assert_eq!(Speech::from_bytes(&s.to_bytes()).unwrap().totals, s.totals);
        assert!(Speech::from_bytes(&[9, 0, 0, 0, 1]).is_none());
    }

    #[test]
    fn spans_leave_out_short_noises() {
        let mut d = Detector::lenient();
        d.steps =
            [vec![false; 10], vec![true; 50], vec![false; 5], vec![true; 51], vec![false; 3], vec![true; 80]].concat();
        let spans: Vec<(i64, i64)> = d.spans().iter().map(|c| (c.start, c.end)).collect();
        assert_eq!(spans, [(650, 1150), (1190, 1980)]);
    }

    #[test]
    fn tells_dialogue_from_descriptions() {
        assert!(is_dialogue("<i>Hello?</i>", false));
        assert!(!is_dialogue("<i>[music]</i>", false));
        assert!(!is_dialogue("♪ ♪", false));
        assert!(is_dialogue("Yes - no", false));
        assert!(!is_dialogue("Show - 1x01", true));
    }
}
