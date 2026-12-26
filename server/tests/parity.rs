//! The reference answers in tests/golden come from the Python tools this engine replaces: the original transcript
//! matcher and ffsubsync 0.5.1. See tests/golden/README.md.

use alass_dashboard::{
    engine::{speech::Speech, words},
    srt,
};
use serde_json::Value;
use std::{fs, path::PathBuf};

fn golden(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/golden").join(name)
}

fn cases() -> Vec<(String, Vec<srt::Cue>, Value)> {
    let cases: Vec<Value> = serde_json::from_slice(&fs::read(golden("cases.json")).unwrap()).unwrap();
    cases
        .into_iter()
        .map(|c| {
            let name = c["file"].as_str().unwrap().to_owned();
            (name.clone(), srt::parse(&srt::decode(&fs::read(golden(&name)).unwrap())), c)
        })
        .collect()
}

fn transcript() -> Vec<words::Word> {
    let text = fs::read_to_string(golden("film.words")).unwrap();
    text.lines()
        .filter(|l| !l.starts_with('#'))
        .map(|l| {
            let f: Vec<&str> = l.splitn(3, '\t').collect();
            words::Word { start: f[0].parse().unwrap(), end: f[1].parse().unwrap(), text: f[2].into() }
        })
        .collect()
}

fn check(name: &str, cues: &[srt::Cue], got: Option<words::Fix>, want: &Value) {
    if want.is_null() {
        assert!(got.is_none(), "{name}: matched, but the original did not");
        return;
    }
    let got = got.unwrap_or_else(|| panic!("{name}: no match"));
    let segments: Vec<String> = got.segments.iter().map(|(at, by)| format!("{at}:{by:+.2}")).collect();
    assert_eq!(got.matched, want["matched"], "{name}: matched lines");
    assert_eq!(segments.join(","), want["segments"].as_str().unwrap(), "{name}: segments");
    assert_eq!((got.was, got.err), (want["was"].as_f64().unwrap(), want["err"].as_f64().unwrap()), "{name}: error");
    for (i, (cue, start)) in
        srt::shifted(cues, |i| got.shifts[i]).iter().zip(want["starts"].as_array().unwrap()).enumerate()
    {
        assert!((cue.start - start.as_i64().unwrap()).abs() <= 1, "{name}: line {} starts at {}", i + 1, cue.start);
    }
}

#[test]
fn transcript_matching_is_the_same() {
    let words = transcript();
    for (name, cues, want) in cases() {
        check(&name, &cues, words::from_transcript(&words, &cues), &want["words"]);
    }
}

#[test]
fn reference_matching_is_the_same() {
    let reference = srt::parse(&fs::read_to_string(golden("en.plain.srt")).unwrap());
    for (name, cues, want) in cases() {
        check(&name, &cues, words::from_reference(&reference, &cues), &want["reference"]);
    }
}

#[test]
fn speech_alignment_is_the_same() {
    let speech = Speech::from_bytes(&fs::read(golden("film.speech")).unwrap()).unwrap();
    for (name, cues, want) in cases() {
        let num = |mode: &str, key: &str| want[mode][key].as_f64().unwrap();
        // several neighbouring offsets can score exactly the same, so allow one or two 10 ms steps
        let offset = speech.offset(&cues, 20.0);
        assert!((offset - num("section", "offset")).abs() < 0.025, "{name}: {offset} for {}", want["section"]);
        let fit = speech.fit(&cues, 60.0);
        assert!((fit.scale - num("global", "scale")).abs() < 1e-3, "{name}: {fit:?} for {}", want["global"]);
        assert!((fit.offset - num("global", "offset")).abs() < 0.025, "{name}: {fit:?} for {}", want["global"]);
    }
}
