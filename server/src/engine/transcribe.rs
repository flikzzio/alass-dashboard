//! Speech transcripts with word times, made once per video and cached.

use super::{
    media::{self, Media},
    models,
    run::{Ctx, Running},
    words::Word,
};
use crate::config::SpeechModel;
use anyhow::{Context, Result, bail};
use std::{
    fmt::Write as _,
    io::{BufRead, BufReader},
    path::Path,
    process::Command,
};

/// Less audio than this share of the video means the file is damaged or still being written.
const MIN_AUDIO: f64 = 0.9;

/// Logged when the transcription begins. The time left is told from it.
pub const STARTED: &str = "Transcribing the speech";

#[derive(Debug, PartialEq)]
pub struct Head {
    pub language: String,
}

/// Runs the transcriber on a video and returns the cache file's contents. The English subtitle track can be saved at the
/// same time.
pub fn transcribe(
    ctx: &Ctx,
    video: &Path,
    media: &Media,
    speech: &SpeechModel,
    english: Option<&Path>,
) -> Result<String> {
    let model = models::ensure(ctx, speech)?;
    ctx.note(STARTED);
    let decode = media::decode_audio(ctx, video, media, 16_000, None, english)?;
    let mut decoder = Running::start(ctx, decode, media::DECODE_LIMIT)?;
    let mut cmd = Command::new(&ctx.tools.transcriber);
    cmd.arg("--model").arg(&model).arg("--vad").arg(&ctx.tools.vad_model);
    cmd.args(["--threads", &speech.threads.to_string(), "--beam", &speech.beam.to_string()]);
    if let Some(l) = &media.language {
        cmd.args(["--language", l]);
    }
    cmd.stdin(decoder.stdout.take().context("ffmpeg has no output")?);
    let mut run = Running::start(ctx, cmd, media::DECODE_LIMIT)?;
    // our copy of the pipe has to go, or the transcriber would never see the end of the audio
    let lines = BufReader::new(run.stdout.take().context("the transcriber has no output")?);

    let (mut words, mut language, mut seconds) = (String::new(), None, None);
    for line in lines.split(b'\n') {
        let line = line?;
        let line = String::from_utf8_lossy(&line);
        let mut f = line.split('\t');
        match (f.next(), f.next(), f.next(), f.next()) {
            (Some("lang"), Some(code), Some(p), _) => language = Some((code.to_owned(), p.to_owned())),
            (Some("word"), Some(a), Some(b), Some(w)) => {
                let (a, b): (f64, f64) = (a.parse()?, b.parse()?);
                writeln!(words, "{:.2}\t{:.2}\t{w}", a + media.delay, b + media.delay)?;
            }
            (Some("progress"), Some(s), ..) => {
                if let (Ok(s), Some(d)) = (s.parse::<f64>(), media.duration) {
                    (ctx.progress)((s / d).clamp(0.0, 1.0));
                }
            }
            (Some("end"), Some(s), ..) => seconds = s.parse::<f64>().ok(),
            _ => {}
        }
    }
    // the transcriber first: when it dies, ffmpeg only fails because nobody reads its output any more
    run.finish()?;
    decoder.finish().context(media::Unreadable)?;
    let seconds = seconds.context("the transcriber stopped early")?;
    if let Some(d) = media.duration.filter(|d| seconds + media.delay.max(0.0) < MIN_AUDIO * d) {
        bail!("only {seconds:.0} s of audio in a {d:.0} s video, the file is incomplete or damaged");
    }
    let (language, p) = language.context("no speech was found")?;
    Ok(format!("#lang={language} prob={p} delay={:.3} model={}\n{words}", media.delay, speech.name))
}

pub fn read(text: &str) -> Option<(Head, Vec<Word>)> {
    let mut lines = text.lines();
    let language = lines.next()?.strip_prefix("#lang=")?.split(' ').next()?.to_owned();
    let words = lines
        .filter_map(|l| {
            let mut f = l.splitn(3, '\t');
            Some(Word { start: f.next()?.parse().ok()?, end: f.next()?.parse().ok()?, text: f.next()?.to_owned() })
        })
        .collect();
    Some((Head { language }, words))
}
