//! What is inside a video: its audio track, how late that track starts, and an English subtitle track if there is one.

use super::run::{Ctx, Running, output};
use anyhow::{Context, Result, anyhow};
use serde::Deserialize;
use std::{fmt, io::Read, path::Path, process::Command, process::Stdio, time::Duration};

const PROBE_LIMIT: Duration = Duration::from_secs(300);
pub const DECODE_LIMIT: Duration = Duration::from_secs(4 * 3600);

#[derive(Debug, Default)]
pub struct Media {
    pub audio: Option<u32>,
    /// That track is marked as the default, although another one has more channels.
    pub by_mark: bool,
    /// ISO 639-1 code from the audio track's tag.
    pub language: Option<String>,
    /// Seconds the audio starts after the picture. Players honour this delay, decoded audio loses it.
    pub delay: f64,
    pub duration: Option<f64>,
    pub english_track: Option<u32>,
}

#[derive(Deserialize)]
struct Probe {
    #[serde(default)]
    streams: Vec<Stream>,
    format: Option<Format>,
}

#[derive(Deserialize)]
struct Format {
    duration: Option<String>,
}

#[derive(Deserialize)]
struct Stream {
    index: u32,
    codec_type: Option<String>,
    codec_name: Option<String>,
    channels: Option<u32>,
    start_time: Option<String>,
    #[serde(default)]
    disposition: Disposition,
    #[serde(default)]
    tags: Tags,
}

#[derive(Deserialize, Default)]
struct Disposition {
    #[serde(default)]
    default: u8,
    #[serde(default)]
    forced: u8,
}

#[derive(Deserialize, Default)]
struct Tags {
    language: Option<String>,
    title: Option<String>,
}

pub fn probe(ctx: &Ctx, video: &Path) -> Result<Media> {
    let mut cmd = Command::new(&ctx.tools.ffprobe);
    cmd.args(["-v", "error", "-of", "json", "-show_entries"])
        .arg("stream=index,codec_type,codec_name,channels,start_time:stream_disposition=default,forced:stream_tags=language,title:format=duration")
        .arg(video);
    let out = output(ctx, cmd, PROBE_LIMIT)?;
    Ok(read_probe(serde_json::from_str(&out).context("ffprobe gave an unexpected answer")?))
}

fn read_probe(p: Probe) -> Media {
    let is = |s: &Stream, kind: &str| s.codec_type.as_deref() == Some(kind);
    let start = |s: Option<&Stream>| s.and_then(|s| s.start_time.as_ref()?.parse::<f64>().ok()).unwrap_or(0.0);
    let video = p.streams.iter().find(|s| is(s, "video"));
    // the track ffmpeg and players pick: one that is marked as the default, then the one with the most channels, and
    // the first one on a tie. From the back, as max_by_key returns the last.
    let tracks = || p.streams.iter().rev().filter(|s| is(s, "audio"));
    let audio = tracks().max_by_key(|s| (s.disposition.default, s.channels));
    let widest = tracks().max_by_key(|s| s.channels);
    let delay = start(audio) - start(video);
    let text = ["subrip", "ass", "ssa", "mov_text", "webvtt", "text"];
    let english = p.streams.iter().find(|s| {
        is(s, "subtitle")
            && s.codec_name.as_deref().is_some_and(|c| text.contains(&c))
            && matches!(s.tags.language.as_deref(), Some("eng" | "en"))
            && s.disposition.forced == 0
            && !s.tags.title.as_deref().is_some_and(|t| t.to_lowercase().contains("forced"))
    });
    Media {
        audio: audio.map(|a| a.index),
        by_mark: audio.map(|a| a.index) != widest.map(|w| w.index),
        language: audio.and_then(|a| short_code(a.tags.language.as_deref()?)).map(str::to_owned),
        delay: if audio.is_none() || delay.abs() < 0.005 { 0.0 } else { (delay * 1000.0).round() / 1000.0 },
        duration: p.format.and_then(|f| f.duration?.parse().ok()),
        english_track: english.map(|s| s.index),
    }
}

/// ffmpeg could not get through the audio.
#[derive(Debug)]
pub struct Unreadable;

impl fmt::Display for Unreadable {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("could not read the audio")
    }
}

/// Decodes the chosen audio track to mono 16-bit samples on the tool's output. The English subtitle track can be saved
/// at the same time.
pub fn decode_audio(
    ctx: &Ctx,
    video: &Path,
    media: &Media,
    rate: u32,
    filter: Option<&str>,
    english: Option<&Path>,
) -> Result<Command> {
    let track = media.audio.ok_or_else(|| anyhow!("the video has no audio"))?;
    let mut cmd = Command::new(&ctx.tools.ffmpeg);
    cmd.args(["-nostdin", "-v", "error", "-y", "-i"]).arg(video);
    cmd.args(["-map", &format!("0:{track}"), "-vn", "-sn", "-dn", "-ac", "1", "-ar", &rate.to_string()]);
    if let Some(f) = filter {
        cmd.args(["-af", f]);
    }
    cmd.args(["-f", "s16le", "-"]);
    if let (Some(track), Some(to)) = (media.english_track, english) {
        save_track(&mut cmd, track, to);
    }
    cmd.stdin(Stdio::null());
    Ok(cmd)
}

/// Feeds the decoded samples to `each`, a buffer at a time, and returns how many seconds there were.
pub fn samples(ctx: &Ctx, cmd: Command, rate: u32, mut each: impl FnMut(&[i16], f64)) -> Result<f64> {
    let mut run = Running::start(ctx, cmd, DECODE_LIMIT)?;
    let mut out = run.stdout.take().context("ffmpeg has no output")?;
    let mut buf = vec![0u8; 1 << 17];
    let (mut held, mut total) = (0, 0usize);
    loop {
        let n = out.read(&mut buf[held..])?;
        if n == 0 {
            break;
        }
        let have = held + n;
        let whole = have & !1;
        let pcm: Vec<i16> = buf[..whole].as_chunks::<2>().0.iter().map(|b| i16::from_le_bytes(*b)).collect();
        total += pcm.len();
        each(&pcm, total as f64 / rate as f64);
        buf.copy_within(whole..have, 0);
        held = have - whole;
    }
    run.finish()?;
    Ok(total as f64 / rate as f64)
}

/// Saves a subtitle track of the video as SubRip.
pub fn extract_track(ctx: &Ctx, video: &Path, track: u32, to: &Path) -> Result<()> {
    let mut cmd = Command::new(&ctx.tools.ffmpeg);
    cmd.args(["-nostdin", "-v", "error", "-y", "-i"]).arg(video);
    save_track(&mut cmd, track, to);
    output(ctx, cmd, DECODE_LIMIT).map(drop)
}

fn save_track(cmd: &mut Command, track: u32, to: &Path) {
    cmd.args(["-map", &format!("0:{track}"), "-c:s", "srt"]).arg(to);
}

/// ISO 639-2 language tags, as found in video files, to the two-letter codes used in subtitle names.
pub fn short_code(tag: &str) -> Option<&'static str> {
    const CODES: &[(&str, &str)] = &[
        ("ara", "ar"),
        ("bul", "bg"),
        ("cat", "ca"),
        ("ces", "cs"),
        ("chi", "zh"),
        ("cze", "cs"),
        ("dan", "da"),
        ("deu", "de"),
        ("dut", "nl"),
        ("ell", "el"),
        ("eng", "en"),
        ("est", "et"),
        ("fas", "fa"),
        ("fin", "fi"),
        ("fra", "fr"),
        ("fre", "fr"),
        ("ger", "de"),
        ("gre", "el"),
        ("heb", "he"),
        ("hin", "hi"),
        ("hrv", "hr"),
        ("hun", "hu"),
        ("ice", "is"),
        ("ind", "id"),
        ("isl", "is"),
        ("ita", "it"),
        ("jpn", "ja"),
        ("kor", "ko"),
        ("lav", "lv"),
        ("lit", "lt"),
        ("may", "ms"),
        ("msa", "ms"),
        ("nld", "nl"),
        ("nob", "no"),
        ("nor", "no"),
        ("per", "fa"),
        ("pol", "pl"),
        ("por", "pt"),
        ("ron", "ro"),
        ("rum", "ro"),
        ("rus", "ru"),
        ("slk", "sk"),
        ("slo", "sk"),
        ("slv", "sl"),
        ("spa", "es"),
        ("srp", "sr"),
        ("swe", "sv"),
        ("tam", "ta"),
        ("tel", "te"),
        ("tha", "th"),
        ("tur", "tr"),
        ("ukr", "uk"),
        ("urd", "ur"),
        ("vie", "vi"),
        ("zho", "zh"),
    ];
    let tag = tag.to_lowercase();
    let tag = tag.split(['-', '_']).next().unwrap_or("");
    CODES.iter().find(|(long, short)| *long == tag || *short == tag).map(|(_, short)| *short)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(json: &str) -> Media {
        read_probe(serde_json::from_str(json).unwrap())
    }

    #[test]
    fn picks_the_main_audio_track_and_its_delay() {
        let m = read(
            r#"{"streams":[{"index":0,"codec_type":"video","start_time":"0.000000"},
            {"index":1,"codec_type":"audio","channels":2,"start_time":"0.000","tags":{"language":"jpn"}},
            {"index":2,"codec_type":"audio","channels":6,"start_time":"0.834000","tags":{"language":"eng"}},
            {"index":3,"codec_type":"audio","channels":6,"tags":{"language":"fre"}}],"format":{"duration":"5400.5"}}"#,
        );
        assert_eq!((m.audio, m.delay, m.duration), (Some(2), 0.834, Some(5400.5)));
        assert_eq!(m.language.as_deref(), Some("en"));
    }

    #[test]
    fn prefers_the_default_audio_track() {
        let choice = |tracks: &[(u32, u8)]| {
            let track = |(i, (channels, default)): (usize, &(u32, u8))| {
                let disposition = format!(r#"{{"default":{default},"forced":0}}"#);
                format!(r#"{{"index":{i},"codec_type":"audio","channels":{channels},"disposition":{disposition}}}"#)
            };
            let tracks: Vec<String> = tracks.iter().enumerate().map(track).collect();
            let m = read(&format!(r#"{{"streams":[{}]}}"#, tracks.join(",")));
            (m.audio.unwrap(), m.by_mark)
        };
        assert_eq!(choice(&[(2, 1), (6, 0)]), (0, true), "the original next to a dub in surround sound");
        assert_eq!(choice(&[(6, 0), (2, 1), (2, 1)]), (1, true));
        assert_eq!(choice(&[(2, 0), (6, 1)]), (1, false));
        // some programs mark every track, others none
        assert_eq!(choice(&[(2, 1), (6, 1), (6, 1)]), (1, false));
        assert_eq!(choice(&[(2, 0), (6, 0), (6, 0)]), (1, false));
    }

    #[test]
    fn skips_forced_and_picture_subtitles() {
        let m = read(
            r#"{"streams":[{"index":2,"codec_type":"subtitle","codec_name":"subrip","disposition":{"forced":1},"tags":{"language":"eng"}},
            {"index":3,"codec_type":"subtitle","codec_name":"hdmv_pgs_subtitle","tags":{"language":"eng"}},
            {"index":4,"codec_type":"subtitle","codec_name":"ass","tags":{"language":"eng","title":"Forced signs"}},
            {"index":5,"codec_type":"subtitle","codec_name":"ass","tags":{"language":"eng","title":"Full"}}]}"#,
        );
        assert_eq!((m.english_track, m.audio, m.delay), (Some(5), None, 0.0));
    }

    #[test]
    fn language_codes() {
        assert_eq!(short_code("pt-BR"), Some("pt"));
        assert_eq!(short_code("NOB"), Some("no"));
        assert_eq!(short_code("und"), None);
    }
}
