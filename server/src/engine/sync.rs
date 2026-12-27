//! Decides how a subtitle is re-timed, and whether the result is good enough to keep.
//!
//! Nothing is trusted blindly: not the subtitle, not the track inside the video, not the subtitle next to it.
//!
//! 1. A transcript of the speech tells when each line is really spoken. A subtitle in the spoken language is matched
//!    word by word. Any other language is aligned with a subtitle in the spoken language that was itself re-timed
//!    from the transcript, or with the transcript, and then matched line start by line start.
//! 2. If too few lines match, the subtitle is measured against where speech is heard, in sections of eight minutes.
//!    A section is bad when it is more than a second off. Some can't be measured in any version (music, action,
//!    credits), so candidates are compared with each other instead of being held to zero.
//!
//! A result that is itself still off is thrown away: a subtitle that is wrong in a new way helps nobody.

use super::{
    alass, media,
    media::Media,
    models::NoModel,
    run::{Cancelled, Ctx},
    speech::{Detector, Speech},
    transcribe,
    words::{self, Fix, Word, median, round2},
};
use crate::{
    config::SpeechModel,
    db::now,
    files,
    srt::{self, Cue},
};
use anyhow::{Context, Result, bail};
use md5::{Digest, Md5};
use serde::Serialize;
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    sync::Mutex,
};

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    /// The subtitle was re-timed.
    Synced,
    /// It was fine already.
    InSync,
    /// It is off, but nothing better was found.
    StillOff,
}

/// How the speech-activity method sees a subtitle.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Measure {
    pub bad: usize,
    pub sections: usize,
    /// Typical distance from the speech, in seconds.
    pub median: f64,
}

#[derive(Clone, Debug, Serialize)]
pub struct Tried {
    pub method: &'static str,
    #[serde(flatten)]
    pub measure: Measure,
}

#[derive(Debug, Serialize)]
pub struct Report {
    pub status: Status,
    /// transcript, reference, offset or audio; absent when the subtitle was kept.
    pub method: Option<&'static str>,
    /// Typical distance after the sync in seconds, from the speech or, with `reference_error`, from another subtitle.
    pub error: f64,
    /// How far that other subtitle is from the speech.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reference_error: Option<f64>,
    /// The same before it. With a transcript this is how far the lines moved.
    pub was: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub matched: Option<(usize, usize)>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sections: Option<(usize, usize)>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reference: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub speed: Option<String>,
    #[serde(skip_serializing_if = "is_zero")]
    pub audio_delay: f64,
    /// Where the last line ends, in seconds.
    pub length: f64,
    /// Seconds into the video and how far the lines from there on moved.
    pub moves: Vec<(f64, f64)>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tried: Vec<Tried>,
    /// The new times, unless the subtitle was kept.
    #[serde(skip)]
    pub cues: Option<Vec<Cue>>,
}

impl Report {
    /// The distance in words, and what it was measured against.
    pub fn distance(&self) -> String {
        distance(self.error, self.reference_error)
    }
}

pub fn distance(error: f64, reference_error: Option<f64>) -> String {
    match reference_error {
        Some(e) => format!("{error:.2} s from a subtitle that is {e:.2} s from the speech"),
        None => format!("{error:.2} s from the speech"),
    }
}

fn is_zero(x: &f64) -> bool {
    *x == 0.0
}

/// Nothing went wrong, but this subtitle or video can't be compared.
#[derive(Debug)]
pub struct Skip(pub &'static str);

impl std::fmt::Display for Skip {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for Skip {}

const MIN_LINES: usize = 20;

/// The cache file of the English subtitle track.
const TRACK: &str = "track.srt";

/// Cache files that could not be made, with the time and the reason. Not kept for longer than the program runs, as the
/// next try may work.
static FAILED: Mutex<BTreeMap<PathBuf, (i64, String)>> = Mutex::new(BTreeMap::new());

/// Works out the best times for a subtitle. Writes only to the cache and the temporary folder.
pub fn sync(ctx: &Ctx, video: &Path, subtitle: &Path, cues: &[Cue]) -> Result<Report> {
    let name = Name::of(subtitle, video);
    let media = media::probe(ctx, video).context("could not read the video")?;
    if media.audio.is_none() {
        return Err(Skip("the video has no audio").into());
    }
    if media.delay != 0.0 {
        ctx.note(format!("The audio starts {:+.3} s after the picture", media.delay));
    }
    let job = Job { ctx, video, subtitle, cues, name, media, cache: Cache::of(ctx, video)? };
    if let Some(report) = job.by_transcript()? {
        return Ok(report);
    }
    job.by_speech()
}

/// What a subtitle's file name says about it.
struct Name {
    /// Empty if the name doesn't tell.
    language: String,
    forced: bool,
}

impl Name {
    fn of(subtitle: &Path, video: &Path) -> Self {
        let (language, flag) = files::language_of(&subtitle.to_string_lossy(), &video.to_string_lossy());
        Name { language: language.unwrap_or_default().to_lowercase(), forced: flag == "forced" }
    }
}

/// The language without its region, since pt-BR and pt are spelled alike.
fn base_language(code: &str) -> &str {
    match code.split(['-', '_']).next().unwrap_or(code) {
        "nb" | "nn" => "no",
        "pb" => "pt",
        other => other,
    }
}

/// Files kept per video: `<key>.words`, `<key>.speech` and `<key>.track.srt`. The first two are about the audio track
/// with the most channels. They are called `<key>.default.words` and `<key>.default.speech` when another one is used.
struct Cache {
    folder: PathBuf,
    key: String,
    video_changed: i64,
}

impl Cache {
    fn of(ctx: &Ctx, video: &Path) -> Result<Self> {
        let stamp = files::stamp(video)?;
        let key = video_key(video, stamp.size);
        Ok(Cache { folder: ctx.cache.to_owned(), key, video_changed: stamp.modified })
    }

    fn path(&self, kind: &str) -> PathBuf {
        self.folder.join(format!("{}.{kind}", self.key))
    }

    fn read(&self, kind: &str) -> Option<Vec<u8>> {
        let path = self.path(kind);
        (files::stamp(&path).ok()?.modified > self.video_changed).then(|| fs::read(path).ok())?
    }

    /// The cache only saves time, so a full disk must not fail the sync.
    fn write(&self, kind: &str, data: &[u8]) {
        let _ = fs::create_dir_all(&self.folder).and_then(|_| files::replace(&self.path(kind), data));
    }
}

/// Identifies a video by its name and size, so that moving it keeps its cache.
pub fn video_key(video: &Path, size: u64) -> String {
    let name = video.file_name().unwrap_or_default().to_string_lossy();
    Md5::digest(format!("{name} {size}\n")).iter().map(|b| format!("{b:02x}")).collect()
}

struct Job<'a> {
    ctx: &'a Ctx<'a>,
    video: &'a Path,
    subtitle: &'a Path,
    cues: &'a [Cue],
    name: Name,
    media: Media,
    cache: Cache,
}

/// A subtitle re-timed from the transcript.
struct Matched {
    fix: Fix,
    cues: Vec<Cue>,
    speed: Option<String>,
}

impl Job<'_> {
    // ---- 1. transcript ----

    fn by_transcript(&self) -> Result<Option<Report>> {
        // forced subtitles only cover the few lines in a foreign language
        if self.name.forced {
            self.ctx.note("Forced subtitle: comparing it with speech activity only");
            return Ok(None);
        }
        let Some((spoken, transcript)) = self.transcript()? else { return Ok(None) };
        let as_cues = words::as_cues(&transcript);
        if as_cues.is_empty() {
            self.ctx.note("The transcript is empty");
            return Ok(None);
        }
        self.ctx.note(format!("Transcript: {} words, spoken language {spoken}", transcript.len()));

        if self.name.language.is_empty() || base_language(&self.name.language) == base_language(&spoken) {
            if let Some(m) = self.match_words(&transcript, &as_cues, self.cues)? {
                return Ok(Some(self.transcript_report(m, "words".into(), None)));
            }
            self.ctx.note("Too few lines match the spoken words");
            if self.name.language == spoken {
                return Ok(None);
            }
        }
        let (reference, label, off) = self.spoken_reference(&spoken, &transcript, &as_cues)?;
        let found = self.match_reference(&reference)?;
        if found.is_none() {
            self.ctx.note(format!("Too few lines match the reference ({label})"));
        }
        Ok(found.map(|m| self.transcript_report(m, label, off)))
    }

    /// The cache file for something made from the audio.
    fn of_audio(&self, kind: &str) -> String {
        if self.media.by_mark { format!("default.{kind}") } else { kind.to_owned() }
    }

    fn transcript(&self) -> Result<Option<(String, Vec<Word>)>> {
        let file = self.of_audio("words");
        let cached = self.cache.read(&file).and_then(|b| String::from_utf8(b).ok()).filter(|t| t.starts_with("#lang="));
        let text = match (cached, self.ctx.speech) {
            (Some(text), _) => text,
            (None, None) => return Ok(None),
            (None, Some(model)) => match self.transcribe(&file, model) {
                Ok(text) => text,
                // the weaker method isn't the answer to a model that may be there in an hour
                Err(e) if e.is::<Cancelled>() || e.is::<NoModel>() => return Err(e),
                Err(e) => {
                    self.ctx.note(format!("No transcript: {e:#}"));
                    return Ok(None);
                }
            },
        };
        Ok(transcribe::read(&text).map(|(head, words)| (head.language, words)))
    }

    /// Why a cache file could not be made, if that was tried since this sync was asked for: a try takes minutes.
    fn failed(&self, file: &str) -> Option<String> {
        let failed = FAILED.lock().unwrap().get(&self.cache.path(file)).cloned();
        failed.filter(|(at, _)| *at >= self.ctx.asked.max(self.cache.video_changed / 1000)).map(|(_, why)| why)
    }

    fn remember_failure(&self, file: &str, why: &anyhow::Error) {
        FAILED.lock().unwrap().insert(self.cache.path(file), (now(), format!("{why:#}")));
    }

    /// Makes the transcript, unless that has just failed for another subtitle.
    fn transcribe(&self, file: &str, model: &SpeechModel) -> Result<String> {
        if let Some(why) = self.failed(file) {
            bail!("it has just failed for another subtitle ({why})");
        }
        let text = self.read_audio(|track| transcribe::transcribe(self.ctx, self.video, &self.media, model, track));
        match &text {
            Ok(text) => self.cache.write(file, text.as_bytes()),
            Err(e) if e.is::<Cancelled>() || e.is::<NoModel>() => {}
            Err(e) => self.remember_failure(file, e),
        }
        text
    }

    /// Reads the audio, and saves the English track on the way if that hasn't been done yet, as going through a large
    /// video twice takes minutes. `read` gets the file for the track.
    fn read_audio<T>(&self, read: impl Fn(Option<&Path>) -> Result<T>) -> Result<T> {
        if self.media.english_track.is_none() || self.saved_track().is_some() || self.failed(TRACK).is_some() {
            return read(None);
        }
        let track = self.ctx.tmp.join(TRACK);
        match read(Some(&track)) {
            Ok(done) => {
                self.save_track(&fs::read(&track)?);
                Ok(done)
            }
            Err(e) if e.is::<media::Unreadable>() && !e.is::<Cancelled>() => {
                let done = read(None)?;
                // so it was the track that ffmpeg could not read
                self.remember_failure(TRACK, &e);
                Ok(done)
            }
            Err(e) => Err(e),
        }
    }

    /// Matches a subtitle in the spoken language, as it is and after alass has guessed the frame rate. Accepted when
    /// at least 20 lines and a quarter of them all match.
    fn match_words(&self, transcript: &[Word], as_cues: &[Cue], cues: &[Cue]) -> Result<Option<Matched>> {
        let mut best = words::from_transcript(transcript, cues).map(|fix| Matched {
            cues: srt::shifted(cues, |i| fix.shifts[i]),
            fix,
            speed: None,
        });
        if let Some(a) = alass::align(self.ctx, as_cues, cues, true)?
            && a.ratio.is_some()
            && !a.moved_far()
            && let Some(fix) = words::from_transcript(transcript, &a.cues)
            && best.as_ref().is_none_or(|b| fix.err < b.fix.err - 0.05)
        {
            best = Some(Matched { cues: srt::shifted(&a.cues, |i| fix.shifts[i]), fix, speed: a.ratio });
        }
        Ok(best.filter(|m| m.fix.matched >= MIN_LINES && m.fix.matched * 4 >= m.fix.total))
    }

    /// The best subtitle in the spoken language once re-timed, or else the transcript itself.
    fn spoken_reference(
        &self,
        spoken: &str,
        transcript: &[Word],
        as_cues: &[Cue],
    ) -> Result<(Vec<Cue>, String, Option<f64>)> {
        let mut found: Vec<(String, Vec<Cue>)> = self
            .beside_video(spoken)
            .into_iter()
            .filter_map(|p| Some((p.file_name()?.to_string_lossy().into_owned(), read_cues(&p)?)))
            .collect();
        if spoken == "en"
            && let Some(cues) = self.english_track()?
        {
            found.push(("track in the video".into(), cues));
        }
        let mut best: Option<(f64, Vec<Cue>, String)> = None;
        for (label, cues) in found {
            if let Some(m) = self.match_words(transcript, as_cues, &cues)?
                && best.as_ref().is_none_or(|b| m.fix.err < b.0)
            {
                best = Some((m.fix.err, m.cues, label));
            }
        }
        Ok(match best {
            Some((err, cues, label)) => {
                self.ctx.note(format!("Reference: {label}, {err:.2} s from the speech"));
                (cues, label, Some(err))
            }
            None => (as_cues.to_vec(), "transcript".into(), None),
        })
    }

    /// Aligns with the reference and then matches line starts.
    ///
    /// The starts of a well-aligned subtitle sit within a few tenths of a second of the reference's. A wrong
    /// alignment gives 0.5 s or more, whatever share of lines seems to match, so the error counts too. With many cuts
    /// alass snaps each piece onto the reference and a match proves nothing, so the looser rules need two shifts at
    /// most. A block moved by a minute or more is usually the wrong scene and needs the strongest evidence.
    fn match_reference(&self, reference: &[Cue]) -> Result<Option<Matched>> {
        let Some(a) = alass::align(self.ctx, reference, self.cues, true)? else { return Ok(None) };
        let Some(fix) = words::from_reference(reference, &a.cues) else { return Ok(None) };
        let (n, total) = (fix.matched, fix.total);
        let few_cuts = a.shifts.len() <= 2;
        let good = n >= MIN_LINES
            && if a.moved_far() {
                few_cuts && n >= 100 && n * 2 >= total && fix.err <= 0.35
            } else {
                n * 10 >= total * 4 || (few_cuts && n * 4 >= total && fix.err <= 0.30)
            };
        Ok(good.then(|| Matched { cues: srt::shifted(&a.cues, |i| fix.shifts[i]), fix, speed: a.ratio }))
    }

    fn transcript_report(&self, m: Matched, reference: String, reference_error: Option<f64>) -> Report {
        let moved: Vec<f64> =
            self.cues.iter().zip(&m.cues).map(|(a, b)| (b.start - a.start).abs() as f64 / 1000.0).collect();
        let still = moved.iter().all(|d| *d < 0.1);
        Report {
            status: if still { Status::InSync } else { Status::Synced },
            method: (!still).then_some("transcript"),
            error: m.fix.err,
            reference_error,
            was: round2(median(moved)),
            matched: Some((m.fix.matched, m.fix.total)),
            sections: None,
            reference: Some(reference),
            speed: m.speed,
            audio_delay: self.media.delay,
            length: self.cues.iter().map(Cue::end_secs).fold(0.0, f64::max),
            moves: if still { Vec::new() } else { moves(self.cues, &m.cues) },
            tried: Vec::new(),
            cues: (!still).then_some(m.cues),
        }
    }

    // ---- 2. speech activity ----

    fn by_speech(&self) -> Result<Report> {
        let speech = self.speech()?;
        let mut tried: Vec<Candidate> = Vec::new();
        // true when a candidate is so good that the slower ones need no trying
        let mut add = |c: Candidate| {
            self.ctx.note(format!(
                "{}: {:.2} s from the speech, {} of {} sections off",
                c.title(),
                c.measure.median,
                c.measure.bad,
                c.measure.sections
            ));
            let enough = c.measure.bad == 0 && c.measure.median <= 0.3;
            tried.push(c);
            enough
        };
        'search: {
            let Some(measure) = self.measure(&speech, self.cues) else {
                return Err(Skip("too few lines to compare with the speech").into());
            };
            if add(Candidate { method: "original", cues: Vec::new(), measure, reference: None, speed: None }) {
                break 'search;
            }
            if !self.name.forced
                && let Some((reference, label)) = self.english_reference(&speech)?
                && let Some(a) = alass::align(self.ctx, &reference, self.cues, true)?
                && !a.moved_far()
                && let Some(measure) = self.measure(&speech, &a.cues)
                && add(Candidate { method: "reference", cues: a.cues, measure, reference: Some(label), speed: a.ratio })
            {
                break 'search;
            }
            if let Some((cues, scale)) = self.fit_whole(&speech, self.cues)
                && let Some(measure) = self.measure(&speech, &cues)
                && add(Candidate { method: "offset", cues, measure, reference: None, speed: speed_name(scale) })
            {
                break 'search;
            }
            if let Some(a) = alass::align(self.ctx, &self.speech_spans()?, self.cues, false)?
                && !a.moved_far()
            {
                let cues = srt::shifted(&a.cues, |_| self.media.delay);
                if let Some(measure) = self.measure(&speech, &cues) {
                    add(Candidate { method: "audio", cues, measure, reference: None, speed: None });
                }
            }
        }

        let best = (1..tried.len()).fold(0, |b, i| if tried[i].measure.better_than(&tried[b].measure) { i } else { b });
        let summary = tried.iter().map(|c| Tried { method: c.method, measure: c.measure.clone() }).collect();
        let before = tried[0].measure.clone();
        let best = tried.swap_remove(best);
        let status = match (best.measure.still_off(), best.method) {
            (true, _) => Status::StillOff,
            (false, "original") => Status::InSync,
            _ => Status::Synced,
        };
        let synced = status == Status::Synced;
        // a rejected correction changes nothing, so report the subtitle as it is
        let after = if synced { best.measure } else { before.clone() };
        Ok(Report {
            status,
            method: synced.then_some(best.method),
            error: after.median,
            reference_error: None,
            was: before.median,
            matched: None,
            sections: Some((after.bad, after.sections)),
            reference: best.reference.filter(|_| synced),
            speed: best.speed.filter(|_| synced),
            audio_delay: self.media.delay,
            length: self.cues.iter().map(Cue::end_secs).fold(0.0, f64::max),
            moves: if synced { moves(self.cues, &best.cues) } else { Vec::new() },
            tried: summary,
            cues: synced.then_some(best.cues),
        })
    }

    fn speech(&self) -> Result<Speech> {
        let file = self.of_audio("speech");
        let speech = match self.cache.read(&file).and_then(|b| Speech::from_bytes(&b)) {
            Some(known) => known,
            None => {
                self.ctx.note("Finding where speech is heard");
                let heard = self.read_audio(|track| {
                    let mut detector = Detector::strict();
                    self.listen(&mut detector, Some("aresample=async=1"), track)?;
                    Ok(Speech::new(detector.steps.into_iter()))
                })?;
                self.cache.write(&file, &heard.to_bytes());
                heard
            }
        };
        if !speech.has_speech() {
            return Err(Skip("no speech was found in the audio").into());
        }
        Ok(speech)
    }

    /// The spans alass would find in the audio. It would pick the track with the fewest channels, which can be a
    /// commentary, so it gets the spans of the right track instead.
    fn speech_spans(&self) -> Result<Vec<Cue>> {
        self.ctx.note("Aligning section by section with the audio");
        let mut detector = Detector::lenient();
        self.listen(&mut detector, None, None)?;
        Ok(detector.spans())
    }

    fn listen(&self, detector: &mut Detector, filter: Option<&str>, english: Option<&Path>) -> Result<()> {
        let rate = detector.sample_rate();
        let cmd = media::decode_audio(self.ctx, self.video, &self.media, rate, filter, english)?;
        let mut told = 0.0;
        media::samples(self.ctx, cmd, rate, |pcm, at| {
            detector.feed(pcm);
            if let Some(d) = self.media.duration
                && at - told > 60.0
            {
                told = at;
                (self.ctx.progress)((at / d).clamp(0.0, 1.0));
            }
        })
        .context(media::Unreadable)?;
        Ok(())
    }

    /// Distance from the speech in sections of eight minutes with at least 8 lines. None with fewer than two.
    fn measure(&self, speech: &Speech, cues: &[Cue]) -> Option<Measure> {
        const SECTION: i64 = 480_000;
        const SECTIONS: usize = 41;
        let mut sections: Vec<Vec<Cue>> = vec![Vec::new(); SECTIONS];
        for c in cues {
            if let Some(s) = sections.get_mut((c.start / SECTION) as usize) {
                s.push(c.clone());
            }
        }
        let off: Vec<f64> = sections
            .iter()
            .filter(|s| s.len() >= 8)
            .map(|s| (speech.offset(s, 20.0) + self.media.delay).abs())
            .collect();
        (off.len() >= 2).then(|| Measure {
            bad: off.iter().filter(|o| **o > 1.0).count(),
            sections: off.len(),
            median: round2(median(off)),
        })
    }

    /// One offset and speed for the whole subtitle. An offset of a minute or more is a wrong match.
    fn fit_whole(&self, speech: &Speech, cues: &[Cue]) -> Option<(Vec<Cue>, f64)> {
        let fit = speech.fit(cues, 60.0);
        let offset = fit.offset + self.media.delay;
        let moved = |ms: i64| ((ms as f64 * fit.scale + offset * 1000.0).round() as i64).max(0);
        let cues = cues.iter().map(|c| Cue { start: moved(c.start), end: moved(c.end), ..c.clone() }).collect();
        (offset.abs() < 60.0).then_some((cues, fit.scale))
    }

    /// The best English subtitle, as it is or corrected as a whole, if it lines up with the speech itself.
    fn english_reference(&self, speech: &Speech) -> Result<Option<(Vec<Cue>, String)>> {
        let mut found = Vec::new();
        if let Some(cues) = self.english_track()? {
            found.push(("track in the video".to_owned(), cues));
        }
        if self.name.language != "en"
            && let Some(p) = self.beside_video("en").into_iter().next()
            && let Some(cues) = read_cues(&p)
        {
            found.push((p.file_name().unwrap_or_default().to_string_lossy().into_owned(), cues));
        }
        let mut best: Option<(f64, Vec<Cue>, String)> = None;
        for (label, cues) in found {
            let as_is = self.measure(speech, &cues);
            let fixed = self.fit_whole(speech, &cues).and_then(|(c, _)| Some((self.measure(speech, &c)?, c)));
            let (measure, cues) = match (as_is, fixed) {
                (Some(a), Some((f, c))) if f.better_than(&a) => (f, c),
                (None, Some((f, c))) => (f, c),
                (Some(a), _) => (a, cues),
                (None, None) => continue,
            };
            let usable = measure.bad <= (measure.sections / 3).max(1) && measure.median <= 0.3;
            if usable && best.as_ref().is_none_or(|b| measure.median < b.0) {
                best = Some((measure.median, cues, label));
            }
        }
        Ok(best.map(|(_, cues, label)| (cues, label)))
    }

    // ---- references ----

    /// Other subtitles of this video in a language.
    fn beside_video(&self, language: &str) -> Vec<PathBuf> {
        let base = self.video.with_extension("");
        let base = base.as_os_str().to_string_lossy();
        ["", ".hi", ".sdh", ".cc"]
            .iter()
            .map(|kind| PathBuf::from(format!("{base}.{language}{kind}.srt")))
            .filter(|p| p != self.subtitle && fs::metadata(p).is_ok_and(|m| m.len() > 0))
            .collect()
    }

    /// The English text track inside the video, extracted once.
    fn english_track(&self) -> Result<Option<Vec<Cue>>> {
        let Some(track) = self.media.english_track else { return Ok(None) };
        let data = match self.saved_track() {
            Some(data) => data,
            None if self.failed(TRACK).is_some() => return Ok(None),
            None => {
                self.ctx.note("Reading the English track in the video");
                let out = self.ctx.tmp.join(TRACK);
                let read = media::extract_track(self.ctx, self.video, track, &out).and_then(|_| Ok(fs::read(&out)?));
                match read {
                    Ok(data) => {
                        self.save_track(&data);
                        data
                    }
                    Err(e) if e.is::<Cancelled>() => return Err(e),
                    Err(e) => {
                        self.ctx.note(format!("No English track: {e:#}"));
                        self.remember_failure(TRACK, &e);
                        return Ok(None);
                    }
                }
            }
        };
        let cues = srt::parse(&srt::decode(&data));
        Ok((cues.len() > 20).then_some(cues))
    }

    /// The track as it was extracted before. Version 2.0 left an empty file after an error, so that is no answer.
    fn saved_track(&self) -> Option<Vec<u8>> {
        self.cache.read(TRACK).filter(|data| !data.is_empty())
    }

    fn save_track(&self, data: &[u8]) {
        self.cache.write(TRACK, if data.is_empty() { b"\n" } else { data });
    }
}

struct Candidate {
    method: &'static str,
    cues: Vec<Cue>,
    measure: Measure,
    reference: Option<String>,
    speed: Option<String>,
}

impl Candidate {
    fn title(&self) -> &'static str {
        match self.method {
            "original" => "As it is",
            "reference" => "Aligned with the English subtitle",
            "offset" => "Moved as a whole",
            _ => "Aligned with the audio",
        }
    }
}

impl Measure {
    /// Fewer bad sections, then a median lower by more than 0.05 s.
    fn better_than(&self, other: &Measure) -> bool {
        self.bad < other.bad || (self.bad == other.bad && self.median < other.median - 0.05)
    }

    fn still_off(&self) -> bool {
        self.median > 1.0 || self.bad * 3 > self.sections
    }
}

fn read_cues(path: &Path) -> Option<Vec<Cue>> {
    Some(srt::parse(&srt::decode(&fs::read(path).ok()?))).filter(|c| !c.is_empty())
}

fn speed_name(scale: f64) -> Option<String> {
    let known = [(24.0 / 23.976, "24/23.976"), (25.0 / 23.976, "25/23.976"), (25.0 / 24.0, "25/24")];
    if (scale - 1.0).abs() < 0.0005 {
        return None;
    }
    let near = |a: f64| (scale - a).abs() < 0.0002;
    Some(match known.iter().find(|(r, _)| near(*r) || near(1.0 / r)) {
        Some((r, name)) if near(*r) => name.to_string(),
        Some((_, name)) => name.split('/').rev().collect::<Vec<_>>().join("/"),
        None => format!("×{scale:.4}"),
    })
}

/// How far lines moved over the length of the video: one entry each time the movement changes, thinned out when a
/// change of speed makes it change all the time.
fn moves(before: &[Cue], after: &[Cue]) -> Vec<(f64, f64)> {
    let mut all: Vec<(i64, i64)> = before.iter().zip(after).map(|(b, a)| (b.start, a.start - b.start)).collect();
    all.sort_unstable();
    for step in [40, 250, 1000, 5000] {
        let mut out: Vec<(f64, f64)> = Vec::new();
        for &(at, by) in &all {
            let by = by as f64 / 1000.0;
            if out.last().is_none_or(|l| (l.1 - by).abs() * 1000.0 > step as f64) {
                out.push((at as f64 / 1000.0, round2(by)));
            }
        }
        if out.len() <= 60 {
            return out;
        }
    }
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Tools;

    #[test]
    fn reads_language_and_flags_from_the_name() {
        let n = |s: &str| {
            let n = Name::of(Path::new(s), Path::new("/m/Film (2020).mkv"));
            (n.language, n.forced)
        };
        assert_eq!(n("/m/Film (2020).en.srt"), ("en".into(), false));
        assert_eq!(n("/m/Film (2020).pt-BR.hi.srt"), ("pt-br".into(), false));
        assert_eq!(n("/m/Film (2020).en.forced.srt"), ("en".into(), true));
        assert_eq!(n("/m/Film (2020).hi.srt"), ("".into(), false));
        assert_eq!((base_language("pt-br"), base_language("nb")), ("pt", "no"));
    }

    #[test]
    fn cache_key_matches_existing_caches() {
        // printf 'Film.mkv 123\n' | md5sum
        assert_eq!(video_key(Path::new("/movies/Film.mkv"), 123), "258d99d8f61c3f44ab75c3801fb0494b");
    }

    /// A transcript of one audio track, or its speech without the delay, must not be used for another one.
    #[test]
    fn audio_tracks_do_not_share_a_cache() {
        let dir = tempfile::tempdir().unwrap();
        let video = dir.path().join("Film.mkv");
        fs::write(&video, "a video").unwrap();
        fs::File::options().write(true).open(&video).unwrap().set_modified(std::time::UNIX_EPOCH).unwrap();
        let none = || PathBuf::from("no-such-tool");
        let tools = Tools { ffmpeg: none(), ffprobe: none(), alass: none(), transcriber: none(), vad_model: none() };
        let ctx = Ctx {
            tools: &tools,
            speech: None,
            models: dir.path(),
            cache: dir.path(),
            tmp: dir.path(),
            asked: 0,
            cancel: Default::default(),
            note: &|_| {},
            progress: &|_| {},
        };
        let job = |by_mark| Job {
            ctx: &ctx,
            video: &video,
            subtitle: &video,
            cues: &[],
            name: Name::of(&video, &video),
            media: Media { audio: Some(1), by_mark, ..Default::default() },
            cache: Cache::of(&ctx, &video).unwrap(),
        };
        for (used, other) in [(false, true), (true, false)] {
            let (used, other) = (job(used), job(other));
            used.cache.write(&used.of_audio("words"), b"#lang=en\n1.00\t1.50\tHello\n");
            used.cache.write(&used.of_audio("speech"), &Speech::new([true].into_iter()).to_bytes());
            assert!(used.transcript().unwrap().is_some() && used.speech().is_ok());
            assert!(other.transcript().unwrap().is_none() && other.speech().is_err());
            for kind in ["words", "speech"] {
                fs::remove_file(used.cache.path(&used.of_audio(kind))).unwrap();
            }
        }
    }

    #[test]
    fn compares_measurements() {
        let m = |bad, median| Measure { bad, sections: 6, median };
        assert!(m(0, 0.9).better_than(&m(1, 0.1)));
        assert!(!m(1, 0.26).better_than(&m(1, 0.3)));
        assert!(m(1, 0.2).better_than(&m(1, 0.3)));
        assert!(!m(2, 0.2).still_off());
        assert!(m(3, 0.2).still_off() && m(0, 1.2).still_off());
    }

    #[test]
    fn names_speeds() {
        assert_eq!(speed_name(25.0 / 23.976).as_deref(), Some("25/23.976"));
        assert_eq!(speed_name(24.0 / 25.0).as_deref(), Some("24/25"));
        assert_eq!(speed_name(1.0001), None);
        assert_eq!(speed_name(0.93).as_deref(), Some("×0.9300"));
    }

    #[test]
    fn sums_up_moves() {
        let cue = |start| Cue { start, end: start + 1000, text: "a".into() };
        let before: Vec<Cue> = (0..500).map(|i| cue(i * 5000)).collect();
        let cut = srt::shifted(&before, |i| if i < 100 { 1.0 } else { -2.5 });
        assert_eq!(moves(&before, &cut), [(0.0, 1.0), (500.0, -2.5)]);
        let faster: Vec<Cue> = before.iter().map(|c| cue(c.start * 24 / 25)).collect();
        assert!((10..=60).contains(&moves(&before, &faster).len()));
    }
}
