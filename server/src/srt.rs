//! Reading and writing SubRip files.
//!
//! Only times are ever changed. Text goes back out exactly as it came in, including blank lines inside a cue, which
//! many tools treat as the end of it.

use regex::Regex;
use std::sync::LazyLock;

#[derive(Clone, Debug, PartialEq)]
pub struct Cue {
    /// Milliseconds.
    pub start: i64,
    pub end: i64,
    /// Anything after the end time on the timing line, such as coordinates.
    pub extra: String,
    pub text: String,
}

impl Cue {
    pub fn start_secs(&self) -> f64 {
        self.start as f64 / 1000.0
    }

    pub fn end_secs(&self) -> f64 {
        self.end as f64 / 1000.0
    }
}

static TIMING: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(\d+):(\d+):(\d+)[,.](\d+)\s*-->\s*(\d+):(\d+):(\d+)[,.](\d+)(.*)$").unwrap());

/// Subtitle bytes as text. Files that aren't Unicode are decoded with the encoding their contents suggest.
pub fn decode(bytes: &[u8]) -> String {
    if let Some((encoding, bom)) = encoding_rs::Encoding::for_bom(bytes) {
        return encoding.decode_without_bom_handling(&bytes[bom..]).0.into_owned();
    }
    if let Ok(text) = std::str::from_utf8(bytes) {
        return text.to_owned();
    }
    let mut detector = chardetng::EncodingDetector::new();
    detector.feed(bytes, true);
    detector.guess(None, false).decode_without_bom_handling(bytes).0.into_owned()
}

pub fn parse(text: &str) -> Vec<Cue> {
    let lines: Vec<&str> = text.lines().collect();
    let timings: Vec<(usize, regex::Captures)> = lines
        .iter()
        .enumerate()
        .filter(|(_, l)| l.contains("-->"))
        .filter_map(|(i, l)| TIMING.captures(l).map(|c| (i, c)))
        .collect();
    let mut cues = Vec::with_capacity(timings.len());
    for (n, (at, c)) in timings.iter().enumerate() {
        let mut to = lines.len();
        if let Some((next, _)) = timings.get(n + 1) {
            to = *next;
            // the number above a timing line belongs to that cue
            if to > at + 1 && is_number(lines[to - 1]) {
                to -= 1;
            }
        }
        let field = |i: usize| c[i].parse::<i64>().unwrap_or(0);
        let ms = |i: usize| ((field(i) * 60 + field(i + 1)) * 60 + field(i + 2)) * 1000 + field(i + 3);
        let body = &lines[at + 1..to];
        let last = body.iter().rposition(|l| !l.trim().is_empty()).map_or(0, |i| i + 1);
        cues.push(Cue { start: ms(1), end: ms(5), extra: c[9].trim_end().to_owned(), text: body[..last].join("\n") });
    }
    cues
}

fn is_number(line: &str) -> bool {
    let t = line.trim();
    !t.is_empty() && t.bytes().all(|b| b.is_ascii_digit())
}

pub fn render(cues: &[Cue]) -> String {
    let mut out = String::with_capacity(cues.iter().map(|c| c.text.len() + 48).sum());
    for (i, c) in cues.iter().enumerate() {
        out.push_str(&format!("{}\n{} --> {}{}\n{}\n\n", i + 1, stamp(c.start), stamp(c.end), c.extra, c.text));
    }
    out
}

/// The same times with stand-in text, for tools that only need to see when lines are shown.
pub fn render_times(cues: &[Cue]) -> String {
    let mut out = String::with_capacity(cues.len() * 48);
    for (i, c) in cues.iter().enumerate() {
        out.push_str(&format!("{}\n{} --> {}\n-\n\n", i + 1, stamp(c.start), stamp(c.end)));
    }
    out
}

fn stamp(ms: i64) -> String {
    let ms = ms.max(0);
    format!("{:02}:{:02}:{:02},{:03}", ms / 3_600_000, ms / 60_000 % 60, ms / 1000 % 60, ms % 1000)
}

/// Moves every cue by its own number of seconds.
pub fn shifted(cues: &[Cue], by: impl Fn(usize) -> f64) -> Vec<Cue> {
    let moved = |ms: i64, d: f64| ((ms as f64 + d * 1000.0).round() as i64).max(0);
    cues.iter()
        .enumerate()
        .map(|(i, c)| {
            let d = by(i);
            Cue { start: moved(c.start, d), end: moved(c.end, d), ..c.clone() }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_text_after_a_blank_line_inside_a_cue() {
        let src = "1\n00:00:01,000 --> 00:00:02,000\nFirst\n\nSecond\n\n2\n00:00:03,000 --> 00:00:04,000\nThird\n";
        let cues = parse(src);
        assert_eq!(cues.len(), 2);
        assert_eq!(cues[0].text, "First\n\nSecond");
        assert_eq!(parse(&render(&cues)), cues);
    }

    #[test]
    fn keeps_coordinates_and_handles_missing_numbers() {
        let cues = parse(
            "\u{feff}00:00:01.000 --> 00:00:02.500 X1:10 Y1:20\r\nHi\r\n\r\n00:00:03,000 --> 00:00:04,000\r\n42\r\n",
        );
        assert_eq!(cues[0].extra, " X1:10 Y1:20");
        assert_eq!((cues[0].end, cues[1].text.as_str()), (2500, "42"));
        assert!(render(&cues).starts_with("1\n00:00:01,000 --> 00:00:02,500 X1:10 Y1:20\nHi\n\n2\n"));
    }

    #[test]
    fn decodes_legacy_encodings() {
        let french = "Où est le café, señor ? Déjà vu à la fenêtre, très bientôt.";
        assert_eq!(decode(&encoding_rs::WINDOWS_1252.encode(french).0), french);
        let ukrainian = "Привіт, як справи? Де ти був учора ввечері?";
        assert_eq!(decode(&encoding_rs::WINDOWS_1251.encode(ukrainian).0), ukrainian);
        assert_eq!(decode("\u{feff}Привіт".as_bytes()), "Привіт");
        assert_eq!(decode(&[0xff, 0xfe, b'H', 0, b'i', 0]), "Hi");
    }

    #[test]
    fn shifting_stops_at_zero() {
        let cues = parse("1\n00:00:01,000 --> 00:00:02,000\na\n");
        let moved = shifted(&cues, |_| -1.5);
        assert_eq!((moved[0].start, moved[0].end), (0, 500));
    }
}
