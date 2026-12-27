//! Reading SubRip files and changing their times.
//!
//! Only times are ever changed, every other byte of a file stays as it is. Blank lines inside a cue, which many tools
//! treat as the end of it, belong to its text.

use encoding_rs::{Encoding, UTF_16BE, UTF_16LE};
use regex::bytes::{Captures, Regex};
use std::sync::LazyLock;

#[derive(Clone, Debug, PartialEq)]
pub struct Cue {
    /// Milliseconds.
    pub start: i64,
    pub end: i64,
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

/// Works on text in any encoding. Bytes that aren't ASCII can only be some kind of space next to the arrow.
static TIMING: LazyLock<Regex> = LazyLock::new(|| {
    let spaces = r"[\s\x80-\xff]*";
    Regex::new(&format!(r"(?-u)-?(\d+):(\d+):(\d+)[,.](\d+){spaces}-->{spaces}(\d+):(\d+):(\d+)[,.](\d+)")).unwrap()
});

/// Subtitle bytes as text. Files that aren't Unicode are decoded with the encoding their contents suggest.
pub fn decode(bytes: &[u8]) -> String {
    if let Some((encoding, bom)) = Encoding::for_bom(bytes) {
        return encoding.decode_without_bom_handling(&bytes[bom..]).0.into_owned();
    }
    // a few damaged characters don't make it another encoding
    let (mut good, mut bad) = (0, 0);
    for chunk in bytes.utf8_chunks() {
        good += chunk.valid().chars().filter(|c| !c.is_ascii()).count();
        bad += !chunk.invalid().is_empty() as usize;
    }
    if good >= bad {
        return String::from_utf8_lossy(bytes).into_owned();
    }
    let mut detector = chardetng::EncodingDetector::new();
    detector.feed(bytes, true);
    detector.guess(None, false).decode_without_bom_handling(bytes).0.into_owned()
}

pub fn parse(text: &str) -> Vec<Cue> {
    let lines: Vec<&str> = text.lines().collect();
    let timings: Vec<(usize, Captures)> =
        lines.iter().enumerate().filter_map(|(i, l)| Some((i, TIMING.captures(l.as_bytes())?))).collect();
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
        let field = |i: usize| str::from_utf8(&c[i]).ok().and_then(|n| n.parse::<i64>().ok()).unwrap_or(0);
        let ms = |i: usize| ((field(i) * 60 + field(i + 1)) * 60 + field(i + 2)) * 1000 + field(i + 3);
        let body = &lines[at + 1..to];
        let last = body.iter().rposition(|l| !l.trim().is_empty()).map_or(0, |i| i + 1);
        cues.push(Cue { start: ms(1), end: ms(5), text: body[..last].join("\n") });
    }
    cues
}

fn is_number(line: &str) -> bool {
    let t = line.trim();
    !t.is_empty() && t.bytes().all(|b| b.is_ascii_digit())
}

/// The file with the times of these cues, which are its own ones in the same order. All else is copied, even if it is
/// damaged or in an encoding that nobody knows. None if there are more or fewer cues than timing lines.
pub fn retime(file: &[u8], cues: &[Cue]) -> Option<Vec<u8>> {
    // bytes per character, and which of them holds its ASCII code
    let (size, at) = match Encoding::for_bom(file) {
        Some((e, _)) if e == UTF_16LE => (2, 0),
        Some((e, _)) if e == UTF_16BE => (2, 1),
        _ => (1, 0),
    };
    // that code, or 0xff for a character without one
    let code = |c: &[u8]| if size == 1 || (c.len() == 2 && c[1 - at] == 0) { c[at] } else { 0xff };
    let text: Vec<u8> = file.chunks(size).map(code).collect();
    let mut out = Vec::with_capacity(file.len() + 64);
    let (mut line_at, mut copied) = (0, 0);
    let mut cues = cues.iter();
    for line in text.split_inclusive(|b| *b == b'\n') {
        if let Some(c) = TIMING.captures(line) {
            let cue = cues.next()?;
            for (first, last, ms) in [(0, 4, cue.start), (5, 8, cue.end)] {
                out.extend_from_slice(&file[copied * size..(line_at + c.get(first)?.start()) * size]);
                for digit in stamp(ms).bytes() {
                    let mut character = [0; 2];
                    character[at] = digit;
                    out.extend_from_slice(&character[..size]);
                }
                copied = line_at + c.get(last)?.end();
            }
        }
        line_at += line.len();
    }
    out.extend_from_slice(&file[copied * size..]);
    cues.next().is_none().then_some(out)
}

/// A file with these times and stand-in text, for tools that only need to see when lines are shown.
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
        assert_eq!(retime(src.as_bytes(), &cues).unwrap(), src.as_bytes());
    }

    #[test]
    fn handles_coordinates_and_missing_numbers() {
        let cues = parse(
            "\u{feff}00:00:01.000 --> 00:00:02.500 X1:10 Y1:20\r\nHi\r\n\r\n00:00:03,000 --> 00:00:04,000\r\n42\r\n",
        );
        assert_eq!((cues[0].start, cues[0].end, cues[0].text.as_str()), (1000, 2500, "Hi"));
        assert_eq!((cues[1].start, cues[1].end, cues[1].text.as_str()), (3000, 4000, "42"));
    }

    /// Anything but tidy: odd numbers, spaces and line ends, blank lines, coordinates and an arrow in the text.
    fn untidy(text: &str, [a, b, c, d]: [&str; 4]) -> String {
        format!("7\r\n {a} --> {b}  X1:10 \r\n{text}\r\n\r\n42 \r\n\r\n\r\n7\r\n{c}-->{d}\n1 --> 2\n\n\n\n{text}")
    }

    /// Moves the lines of a file by 1.5 s.
    fn check(name: &str, text: &str, encode: impl Fn(&str) -> Vec<u8>) {
        let old = encode(&untidy(text, ["00:00:01,000", "0:00:02.500", "00:59:59,000", "01:00:00,000"]));
        let new = encode(&untidy(text, ["00:00:02,500", "00:00:04,000", "01:00:00,500", "01:00:01,500"]));
        let cues = parse(&decode(&old));
        assert_eq!(cues[0].text, format!("{}\n\n42 ", text.replace('#', "\u{fffd}")), "{name}");
        assert!(retime(&old, &shifted(&cues, |_| 1.5)) == Some(new), "{name}: more than the times has changed");
        for other in [&cues[..1], &[&cues[..], &cues[..]].concat()] {
            assert_eq!(retime(&old, other), None, "{name}: these are the cues of another file");
        }
    }

    #[test]
    fn nothing_but_the_times_changes() {
        let french = "Où est le café, señor ? Déjà vu à la fenêtre.";
        let ukrainian = "Привіт, як справи? Де ти був учора ввечері?";
        let utf16 = |t: &str, to: fn(u16) -> [u8; 2]| -> Vec<u8> {
            format!("\u{feff}{t}").encode_utf16().flat_map(to).collect()
        };
        check("UTF-8", ukrainian, |t| t.into());
        check("UTF-8 with a mark", ukrainian, |t| format!("\u{feff}{t}").into());
        check("Windows-1252", french, |t| encoding_rs::WINDOWS_1252.encode(t).0.into());
        check("Windows-1251", ukrainian, |t| encoding_rs::WINDOWS_1251.encode(t).0.into());
        check("UTF-16, little endian", ukrainian, |t| utf16(t, u16::to_le_bytes));
        check("UTF-16, big endian", ukrainian, |t| utf16(t, u16::to_be_bytes));
        check("UTF-16, cut off", ukrainian, |t| utf16(t, u16::to_le_bytes).split_last().unwrap().1.into());
        // half a character, in the middle and at the end
        check("damaged UTF-8", "Привіт, #як справи? Де ти був учора ввечері#", |t| {
            t.bytes().map(|b| if b == b'#' { 0xe9 } else { b }).collect()
        });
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
