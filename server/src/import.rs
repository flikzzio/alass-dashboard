//! Reads the log of the old post-processing script, so that its history isn't lost.

use crate::{app::App, catalog, engine::sync::distance, library::Library};
use anyhow::Result;
use regex::Regex;
use rusqlite::params;
use serde_json::{Value, json};
use std::sync::LazyLock;

static LINE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(\d{4})-(\d\d)-(\d\d) (\d\d):(\d\d):(\d\d) (OK|REJECT|FAIL) (.*)$").unwrap());
static PATH: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?:^|\s)(/.+?\.(?:srt|ass|ssa|vtt))(?:\s::|\s*$)").unwrap());
static CLOCK: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(-?)(\d+):(\d\d):(\d\d(?:\.\d+)?)$").unwrap());

struct Old {
    /// Seconds since 1970, if the log's clock were UTC.
    at: i64,
    path: String,
    status: &'static str,
    seconds: Option<i64>,
    message: String,
    report: Value,
}

fn read_line(line: &str) -> Option<Old> {
    let c = LINE.captures(line.trim_end())?;
    let n = |i: usize| c[i].parse::<i64>().unwrap_or(0);
    let rest = &c[8];
    let path = PATH.captures(rest)?[1].to_owned();
    let facts = rest.split(&path).next().unwrap_or("");
    let field = |name: &str| {
        let at = facts.find(&format!("{name}="))? + name.len() + 1;
        let v = &facts[at..];
        Some(match v.strip_prefix('[') {
            Some(list) => list.split(']').next().unwrap_or(""),
            None => v.split([' ', ')']).next().unwrap_or(""),
        })
    };
    let number = |s: &str| s.trim_end_matches('s').parse::<f64>().ok();
    let pair = |s: &str| s.split_once('/').and_then(|(a, b)| Some((a.parse::<i64>().ok()?, b.parse::<i64>().ok()?)));

    let method = match field("kept") {
        Some("asr") => Some("transcript"),
        Some("ref") => Some("reference"),
        Some("ffsync") => Some("offset"),
        Some("audio") => Some("audio"),
        _ => None,
    };
    let error = field("err").and_then(number);
    let status = match &c[7] {
        "OK" if field("kept") == Some("orig") => "in_sync",
        "OK" => "synced",
        "REJECT" => "still_off",
        _ => "failed",
    };
    let was = facts.split("(was ").nth(1).and_then(|s| number(s.split([' ', ')']).next()?));
    let moves: Vec<Value> = match (field("segments"), field("shifts")) {
        (Some(s), _) if !s.is_empty() => s
            .split([',', ' '])
            .filter_map(|p| p.split_once(':'))
            .filter_map(|(a, b)| Some(json!([number(a)?, number(b)?])))
            .collect(),
        (_, Some(s)) => s.split_whitespace().filter_map(clock).map(|by| json!([null, by])).collect(),
        _ => Vec::new(),
    };
    // ref=embedded(0.16s): aligned with a subtitle that is itself that far from the speech. Only the transcript method
    // measures the error against that subtitle.
    let (reference, reference_error) = match field("ref").and_then(|r| r.split_once('(')) {
        Some((kind, e)) => (Some(kind), number(e).filter(|_| method == Some("transcript"))),
        None => (field("ref"), None),
    };
    let from = |e: f64| distance(e, reference_error);
    let message = match (status, error) {
        ("synced", Some(e)) => format!("Synced, {}", from(e)),
        ("synced", None) => "Synced".into(),
        ("in_sync", Some(e)) => format!("Already in sync, {}", from(e)),
        ("in_sync", None) => "Already in sync".into(),
        ("still_off", _) if rest.starts_with("big shift") => {
            "A block would have moved by a minute or more, left as it was".into()
        }
        ("still_off", _) => "Still off and nothing better was found, left as it was".into(),
        _ => rest.split(" :: ").nth(1).map_or_else(|| "The sync failed".into(), str::to_owned),
    };
    let seconds = facts.split_whitespace().find_map(|w| w.strip_suffix('s')?.parse().ok());
    Some(Old {
        at: days(n(1), n(2), n(3)) * 86400 + n(4) * 3600 + n(5) * 60 + n(6),
        path,
        status,
        seconds,
        message,
        report: json!({
            "status": status, "method": method, "error": error, "was": was, "matched": field("matched").and_then(pair),
            "sections": field("bad").and_then(pair), "reference": reference, "reference_error": reference_error,
            "speed": field("fps").filter(|f| *f != "1"), "moves": moves,
        }),
    })
}

fn clock(s: &str) -> Option<f64> {
    let c = CLOCK.captures(s)?;
    let n = |i: usize| c[i].parse::<f64>().unwrap_or(0.0);
    let v = n(2) * 3600.0 + n(3) * 60.0 + n(4);
    Some(if &c[1] == "-" { -v } else { v })
}

/// Days from 1970-01-01 to a date.
fn days(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468
}

/// Adds the log's results to the history and returns how many were new. `offset` is what to add to its local times to
/// get UTC, in minutes.
pub fn import(app: &App, l: &Library, log: &str, offset: i64) -> Result<(usize, usize)> {
    let (mut added, mut skipped) = (0, 0);
    let mut c = app.db.get();
    let tx = c.transaction()?;
    for old in log.lines().filter_map(read_line) {
        let Some(path) = l.to_local(&old.path) else {
            skipped += 1;
            continue;
        };
        let at = old.at + offset * 60;
        // the log doesn't name the video; the subtitle's name without its language is close enough until Bazarr's
        // list fills it in
        let base = path.rsplit_once('/').map_or("", |(_, f)| f);
        let video = path[..path.len() - base.len()].to_owned() + &strip_language(base);
        let known: Option<i64> = tx
            .prepare_cached("SELECT id FROM subtitles WHERE library_id = ? AND path = ?")?
            .query_row(params![l.id, path], |r| r.get(0))
            .ok();
        let id = match known {
            Some(id) => id,
            None => {
                let id = catalog::subtitle_id(&tx, l, &video, &path)?;
                // it may be gone by now; Bazarr's list decides
                tx.execute("UPDATE subtitles SET listed = 0 WHERE id = ?", [id])?;
                id
            }
        };
        let new = tx.execute(
            "INSERT INTO results (subtitle_id, at, status, seconds, message, report)
             SELECT ?1, ?2, ?3, ?4, ?5, ?6 WHERE NOT EXISTS (SELECT 1 FROM results WHERE subtitle_id = ?1 AND at = ?2)",
            params![id, at, old.status, old.seconds, old.message, old.report.to_string()],
        )?;
        added += new;
        if new > 0 {
            tx.execute(
                "UPDATE subtitles SET status = ?2, method = ?3, error = ?4, was = ?5, synced = ?6 WHERE id = ?1 AND coalesce(synced, 0) < ?6",
                params![
                    id,
                    old.status,
                    old.report["method"].as_str(),
                    old.report["error"].as_f64().filter(|_| old.report["reference_error"].is_null()),
                    old.report["was"].as_f64(),
                    at
                ],
            )?;
        }
    }
    tx.commit()?;
    Ok((added, skipped))
}

fn strip_language(file: &str) -> String {
    let mut parts: Vec<&str> = file.split('.').collect();
    parts.pop();
    if parts.len() > 1 && matches!(parts.last(), Some(&("hi" | "forced" | "sdh" | "cc"))) {
        parts.pop();
    }
    if parts.len() > 1 {
        parts.pop();
    }
    parts.join(".")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_results_of_the_old_script() {
        let o = read_line(
            "2026-11-03 04:05:06 OK 84s kept=asr err=0.16s (was 3.70s) matched=310/402 ref=words fps=25/23.976 \
             segments=[12:-3.85,640:+1.20] /tv/A Show (2001)/Season 01/A Show - S01E02 - Name.srt.en.srt",
        )
        .unwrap();
        assert_eq!((o.at, o.status, o.seconds), (1_793_678_706, "synced", Some(84)));
        assert_eq!(o.path, "/tv/A Show (2001)/Season 01/A Show - S01E02 - Name.srt.en.srt");
        assert_eq!(o.report["matched"], json!([310, 402]));
        assert_eq!(o.report["moves"], json!([[12.0, -3.85], [640.0, 1.2]]));
        assert_eq!((&o.report["was"], &o.report["speed"]), (&json!(3.7), &json!("25/23.976")));
    }

    #[test]
    fn tells_a_reference_from_the_speech() {
        let o = read_line(
            "2026-11-03 04:05:06 OK 30s kept=asr err=0.02s (was 1.00s) matched=90/100 ref=embedded(0.16s) fps=1 \
             segments=[1:+1.00] /movies/Film/Film.de.srt",
        )
        .unwrap();
        assert_eq!(o.message, "Synced, 0.02 s from a subtitle that is 0.16 s from the speech");
        assert_eq!(o.report["reference"], json!("embedded"));
    }

    #[test]
    fn reads_rejections_failures_and_plain_shifts() {
        let o = read_line(
            "2026-11-03 04:05:06 REJECT still off err=2.10s bad=4/5, best correction (audio err=1.40s bad=3/5) not good \
             enough (tried: orig=2.10/4) 210s shifts=[ ] /movies/Film/Film.uk.srt",
        )
        .unwrap();
        assert_eq!((o.status, o.report["error"].as_f64()), ("still_off", Some(2.1)));
        let o = read_line("2026-11-03 04:05:06 FAIL rc=1 12s /tv/a.en.srt :: could not extract speech from the video")
            .unwrap();
        assert_eq!((o.status, o.message.as_str()), ("failed", "could not extract speech from the video"));
        let o = read_line("2026-10-03 04:05:06 OK 30s shifts=[0:00:01.500 -0:01:02.250 ] /tv/a.en.srt").unwrap();
        assert_eq!(o.report["moves"], json!([[null, 1.5], [null, -62.25]]));
        assert!(read_line("2026-10-03 04:05:06 SKIP missing file: video='/tv/a.mkv'").is_none());
    }

    #[test]
    fn names_without_language() {
        assert_eq!(strip_language("Film (2020).en.hi.srt"), "Film (2020)");
        assert_eq!(strip_language("Film.srt"), "Film");
    }
}
