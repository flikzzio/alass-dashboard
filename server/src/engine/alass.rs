//! Runs alass, which moves blocks of a subtitle to line up with a reference, given as subtitle
//! lines or as the spans where speech is heard.

use super::run::{Cancelled, Ctx, output};
use crate::srt::{self, Cue};
use anyhow::Result;
use regex::Regex;
use std::{fs, process::Command, sync::LazyLock, time::Duration};

const LIMIT: Duration = Duration::from_secs(1800);
/// A block moved this far has usually been matched to the wrong scene (seconds).
const FAR: f64 = 60.0;

pub struct Aligned {
    pub cues: Vec<Cue>,
    pub shifts: Vec<f64>,
    /// Frame-rate correction, such as "25/23.976".
    pub ratio: Option<String>,
}

impl Aligned {
    pub fn moved_far(&self) -> bool {
        self.shifts.iter().any(|s| s.abs() >= FAR)
    }
}

static SHIFT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"shifted block .* by (-?)(\d+):(\d+):(\d+(?:\.\d+)?)").unwrap());
static RATIO: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"ratio is ([0-9./]+)").unwrap());

/// None when alass fails or returns something that doesn't fit the subtitle.
pub fn align(ctx: &Ctx, reference: &[Cue], cues: &[Cue], guess_speed: bool) -> Result<Option<Aligned>> {
    let [reference_file, input, out] = ["alass-ref.srt", "alass-in.srt", "alass-out.srt"].map(|f| ctx.tmp.join(f));
    let _ = fs::remove_file(&out);
    // only the times matter here, so the text and its encoding stay out of it
    fs::write(&input, srt::render_times(cues))?;
    fs::write(&reference_file, srt::render_times(reference))?;
    let mut cmd = Command::new(&ctx.tools.alass);
    if !guess_speed {
        cmd.arg("--disable-fps-guessing");
    }
    cmd.arg(&reference_file).arg(&input).arg(&out);
    let said = match output(ctx, cmd, LIMIT) {
        Ok(said) => said,
        Err(e) if e.is::<Cancelled>() => return Err(e),
        Err(e) => {
            ctx.note(format!("alass could not align it: {e}"));
            return Ok(None);
        }
    };
    let timed = srt::parse(&fs::read_to_string(&out).unwrap_or_default());
    if timed.len() != cues.len() || timed.is_empty() {
        ctx.note(format!("alass returned {} of {} lines, ignoring it", timed.len(), cues.len()));
        return Ok(None);
    }
    let cues = cues.iter().zip(&timed).map(|(c, t)| Cue { start: t.start, end: t.end, ..c.clone() }).collect();
    let (shifts, ratio) = read_output(&said);
    Ok(Some(Aligned { cues, shifts, ratio }))
}

fn read_output(said: &str) -> (Vec<f64>, Option<String>) {
    let shifts = SHIFT
        .captures_iter(said)
        .map(|c| {
            let n = |i: usize| c[i].parse::<f64>().unwrap_or(0.0);
            let s = n(2) * 3600.0 + n(3) * 60.0 + n(4);
            if &c[1] == "-" { -s } else { s }
        })
        .collect();
    let ratio = RATIO.captures(said).map(|c| c[1].to_owned()).filter(|r| r != "1");
    (shifts, ratio)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_shifts_and_frame_rate() {
        let (shifts, ratio) = read_output(
            "info: 'reference file FPS/input file FPS' ratio is 25/23.976\n\n\
             shifted block of 12 subtitles with length 0:01:02.500 by -0:00:03.250\n\
             shifted block of 400 subtitles with length 0:40:00.000 by 0:01:05.000\n",
        );
        assert_eq!(shifts, [-3.25, 65.0]);
        assert_eq!(ratio.as_deref(), Some("25/23.976"));
        assert_eq!(read_output("ratio is 1\n").1, None);
    }
}
