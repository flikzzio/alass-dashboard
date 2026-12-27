//! Re-times a subtitle from the moments its words are spoken.
//!
//! Each line whose words match the transcript gives a measured offset. The subtitle is cut into blocks at pauses and
//! gets an offset that is constant over long stretches: it only changes where the speech shows a real jump, such as a
//! recap or an advert break of another length. Lines that match nothing move with their block.
//!
//! The constants were tuned on real files. Change them only together with the reference cases in tests/golden.

use crate::srt::Cue;
use regex::Regex;
use std::collections::HashMap;
use std::sync::LazyLock;

/// A pause this long separates two blocks (seconds).
const GAP: f64 = 1.5;
/// What a change of offset costs, in seconds of error.
const PENALTY: f64 = 3.0;
const STEP: f64 = 0.02;
/// Matched lines a stretch needs to keep an offset of its own.
const MIN_SUPPORT: usize = 4;
/// Cuts smaller than this are ignored (seconds): speech is timed loosely enough to look like one for minutes.
const MIN_CUT: f64 = 0.4;
/// Matched lines needed to say anything at all.
const MIN_MATCHED: usize = 20;

#[derive(Clone, Debug)]
pub struct Word {
    pub start: f64,
    pub end: f64,
    pub text: String,
}

#[derive(Clone, Debug)]
pub struct Fix {
    pub matched: usize,
    pub total: usize,
    /// Median distance from the speech before and after, in seconds rounded to 0.01.
    pub was: f64,
    pub err: f64,
    /// Where each offset starts (seconds) and the offset itself.
    pub segments: Vec<(i64, f64)>,
    pub shifts: Vec<f64>,
}

static NOISE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"<[^>]+>|\{[^}]+\}|\[[^\]]+\]|\([^)]+\)|[^\w\s']").unwrap());

fn plain_words(text: &str) -> Vec<String> {
    NOISE.replace_all(&text.to_lowercase(), " ").split_whitespace().map(str::to_owned).collect()
}

/// Offsets from the words themselves, for a subtitle in the language that is spoken.
pub fn from_transcript(transcript: &[Word], cues: &[Cue]) -> Option<Fix> {
    let spoken: Vec<(f64, String)> =
        transcript.iter().flat_map(|w| plain_words(&w.text).into_iter().map(|t| (w.start, t))).collect();
    let mut places: HashMap<&str, Vec<usize>> = HashMap::new();
    for (i, (_, w)) in spoken.iter().enumerate() {
        places.entry(w).or_default().push(i);
    }
    let measured: Vec<Option<f64>> = cues
        .iter()
        .map(|c| {
            let line = plain_words(&c.text);
            if line.len() < 3 {
                return None;
            }
            match_line(&line, c.start_secs(), c.end_secs(), &spoken, places.get(line[0].as_str())?)
        })
        .collect();
    fix(cues, &measured)
}

fn match_line(line: &[String], from: f64, to: f64, spoken: &[(f64, String)], places: &[usize]) -> Option<f64> {
    struct Hit {
        share: f64,
        at: usize,
        blocks: Vec<(usize, usize, usize)>,
    }
    let n = line.len();
    let mut hits: Vec<Hit> = Vec::new();
    for &at in places.iter().filter(|&&i| (spoken[i].0 - from).abs() < 30.0) {
        let heard: Vec<&str> = spoken[at..spoken.len().min(at + n + 2)].iter().map(|(_, w)| w.as_str()).collect();
        let blocks = common_blocks(line, &heard);
        let share = blocks.iter().map(|b| b.2).sum::<usize>() as f64 / n as f64;
        if share >= 0.75 {
            hits.push(Hit { share, at, blocks });
        }
    }
    let mut best = hits.first()?;
    for h in &hits {
        if h.share > best.share {
            best = h;
        }
    }
    // the same words said again elsewhere: no telling which is meant
    if hits.iter().any(|h| h.share >= best.share - 0.1 && (spoken[h.at].0 - spoken[best.at].0).abs() > 1.5) {
        return None;
    }
    // each word's spoken start against its place in the line, as if the words were spread evenly
    let mut offsets: Vec<f64> = best
        .blocks
        .iter()
        .flat_map(|&(a, b, size)| (0..size).map(move |k| (a + k, b + k)))
        .map(|(a, b)| spoken[best.at + b].0 - (from + (to - from) * a as f64 / n as f64))
        .collect();
    offsets.sort_by(f64::total_cmp);
    (offsets[offsets.len() - 1] - offsets[0] < 3.0).then(|| offsets[offsets.len() / 2])
}

/// Runs of words the two sequences share, longest first, then the same on either side (as Python's difflib does).
fn common_blocks(a: &[String], b: &[&str]) -> Vec<(usize, usize, usize)> {
    let mut found = Vec::new();
    let mut todo = vec![(0, a.len(), 0, b.len())];
    while let Some((a0, a1, b0, b1)) = todo.pop() {
        let (mut i0, mut j0, mut size) = (a0, b0, 0);
        let mut runs = vec![0usize; b1 + 1];
        for (i, word) in a.iter().enumerate().take(a1).skip(a0) {
            let mut next = vec![0usize; b1 + 1];
            for j in b0..b1 {
                if word == b[j] {
                    let k = if j > b0 { runs[j - 1] } else { 0 } + 1;
                    next[j] = k;
                    if k > size {
                        (i0, j0, size) = (i + 1 - k, j + 1 - k, k);
                    }
                }
            }
            runs = next;
        }
        if size > 0 {
            found.push((i0, j0, size));
            todo.push((a0, i0, b0, j0));
            todo.push((i0 + size, a1, j0 + size, b1));
        }
    }
    found.sort_unstable();
    found
}

/// Offsets from a correctly timed subtitle in another language: a line counts when exactly one of the reference's
/// line starts is within 1.5 s. The subtitle must already be roughly in place.
pub fn from_reference(reference: &[Cue], cues: &[Cue]) -> Option<Fix> {
    let mut starts: Vec<f64> = reference.iter().map(Cue::start_secs).collect();
    starts.sort_by(f64::total_cmp);
    let measured: Vec<Option<f64>> = cues
        .iter()
        .map(|c| {
            if plain_words(&c.text).is_empty() {
                return None;
            }
            let from = c.start_secs();
            let i = starts.partition_point(|&s| s <= from);
            let mut near: Vec<f64> =
                (i.saturating_sub(2)..(i + 2).min(starts.len())).map(|j| starts[j] - from).collect();
            near.sort_by(|a, b| a.abs().total_cmp(&b.abs()));
            let first = *near.first()?;
            let clear = near.get(1).is_none_or(|second| second.abs() - first.abs() > 0.8);
            (first.abs() <= 1.5 && clear).then_some(first)
        })
        .collect();
    fix(cues, &measured)
}

fn fix(cues: &[Cue], measured: &[Option<f64>]) -> Option<Fix> {
    let known: Vec<f64> = measured.iter().flatten().copied().collect();
    if known.len() < MIN_MATCHED {
        return None;
    }
    let (shifts, segments) = fit(cues, measured, &known);
    let left = measured.iter().zip(&shifts).filter_map(|(m, s)| m.map(|m| (m - s).abs())).collect();
    Some(Fix {
        matched: known.len(),
        total: cues.len(),
        was: round2(median(known.iter().map(|x| x.abs()).collect())),
        err: round2(median(left)),
        segments,
        shifts,
    })
}

/// Fits the offsets by dynamic programming over blocks and a grid of offsets: least absolute error over the matched
/// lines, a fixed cost per change, and no block may move past its neighbour.
fn fit(cues: &[Cue], measured: &[Option<f64>], known: &[f64]) -> (Vec<f64>, Vec<(i64, f64)>) {
    let mut order: Vec<usize> = (0..cues.len()).collect();
    order.sort_by_key(|&n| cues[n].start);
    let mut blocks: Vec<Vec<usize>> = Vec::new();
    let mut end = f64::NEG_INFINITY;
    for n in order {
        if blocks.is_empty() || cues[n].start_secs() - end >= GAP {
            blocks.push(Vec::new());
        }
        blocks.last_mut().unwrap().push(n);
        end = end.max(cues[n].end_secs());
    }
    let first = |k: usize| blocks[k].iter().map(|&n| cues[n].start_secs()).fold(f64::INFINITY, f64::min);
    let last = |k: usize| blocks[k].iter().map(|&n| cues[n].end_secs()).fold(f64::NEG_INFINITY, f64::max);
    let gap = |k: usize| first(k) - last(k - 1);

    let lo = known.iter().copied().fold(f64::INFINITY, f64::min) - 1.0;
    let hi = known.iter().copied().fold(f64::NEG_INFINITY, f64::max) + 1.0;
    let step = (lo + STEP) - lo;
    let grid: Vec<f64> = (0..((hi + STEP - lo) / STEP).ceil() as usize).map(|i| lo + i as f64 * step).collect();
    let cost = |k: usize, q: usize| -> f64 {
        blocks[k].iter().filter_map(|&n| measured[n]).map(|m| (m - grid[q]).abs()).sum()
    };

    let mut best: Vec<f64> = (0..grid.len()).map(|q| cost(0, q)).collect();
    let mut back: Vec<Vec<u32>> = vec![Vec::new()];
    for k in 1..blocks.len() {
        let gap = gap(k);
        // cheapest offset at or below each grid point
        let mut below = Vec::with_capacity(grid.len());
        let mut m = 0;
        for p in 0..grid.len() {
            if best[p] < best[m] {
                m = p;
            }
            below.push(m);
        }
        let mut next = Vec::with_capacity(grid.len());
        let mut from = Vec::with_capacity(grid.len());
        for q in 0..grid.len() {
            // moving from offset p to q keeps the order as long as q - p >= -gap
            let reach = grid.partition_point(|&o| o <= grid[q] + gap);
            let change = if reach > 0 { best[below[reach - 1]] + PENALTY } else { f64::INFINITY };
            let (value, p) = if best[q] <= change { (best[q], q) } else { (change, below[reach - 1]) };
            next.push(value + cost(k, q));
            from.push(p as u32);
        }
        best = next;
        back.push(from);
    }
    let mut q = (0..best.len()).fold(0, |m, i| if best[i] < best[m] { i } else { m });
    let mut path = vec![q; blocks.len()];
    for k in (1..blocks.len()).rev() {
        q = back[k][q] as usize;
        path[k - 1] = q;
    }

    // a stretch without enough matched lines behind it follows the one before (or after, at the start)
    let mut runs: Vec<Vec<usize>> = Vec::new();
    for k in 0..blocks.len() {
        match runs.last_mut() {
            Some(r) if path[r[0]] == path[k] => r.push(k),
            _ => runs.push(vec![k]),
        }
    }
    if runs.len() > 1 {
        for j in 0..runs.len() {
            let support = runs[j].iter().flat_map(|&k| &blocks[k]).filter(|&&n| measured[n].is_some()).count();
            if support < MIN_SUPPORT {
                let offset = path[runs[if j > 0 { j - 1 } else { 1 }][0]];
                runs[j].iter().for_each(|&k| path[k] = offset);
            }
        }
    }
    // that can push a block into the previous one, which then keeps its offset
    let keep_order = |path: &mut [usize]| {
        for k in 1..blocks.len() {
            if grid[path[k]] - grid[path[k - 1]] < -gap(k) {
                path[k] = path[k - 1];
            }
        }
    };
    keep_order(&mut path);

    // stretches that differ too little become one, the most alike first, with the offset that suits all their lines
    let mut parts: Vec<(std::ops::Range<usize>, usize)> = Vec::new();
    for (k, &q) in path.iter().enumerate() {
        match parts.last_mut() {
            Some((r, p)) if *p == q => r.end = k + 1,
            _ => parts.push((k..k + 1, q)),
        }
    }
    while let Some((j, steps)) = (1..parts.len()).map(|j| (j, parts[j].1.abs_diff(parts[j - 1].1))).min_by_key(|x| x.1)
        && (steps as f64 + 0.5) * STEP < MIN_CUT
    {
        let range = parts[j - 1].0.start..parts[j].0.end;
        let total = |q: usize| -> f64 { range.clone().map(|k| cost(k, q)).sum() };
        let (from, to) = (parts[j - 1].1.min(parts[j].1), parts[j - 1].1.max(parts[j].1));
        let q = (from..=to).min_by(|&a, &b| total(a).total_cmp(&total(b))).unwrap();
        parts[j - 1] = (range, q);
        parts.remove(j);
    }
    for (range, q) in parts {
        path[range].fill(q);
    }
    keep_order(&mut path);

    let mut shifts = vec![0.0; cues.len()];
    let mut segments = Vec::new();
    for (k, block) in blocks.iter().enumerate() {
        for &n in block {
            shifts[n] = grid[path[k]];
        }
        if k == 0 || path[k] != path[k - 1] {
            segments.push((cues[block[0]].start / 1000, grid[path[k]]));
        }
    }
    (shifts, segments)
}

pub fn median(mut v: Vec<f64>) -> f64 {
    if v.is_empty() {
        return 0.0;
    }
    v.sort_by(f64::total_cmp);
    let m = v.len() / 2;
    if v.len() % 2 == 1 { v[m] } else { (v[m - 1] + v[m]) / 2.0 }
}

/// Results are compared and shown with two decimals.
pub fn round2(x: f64) -> f64 {
    format!("{x:.2}").parse().unwrap_or(x)
}

/// The transcript as subtitle lines: a new one after a pause of 0.6 s, or once a line would run past 7 s.
pub fn as_cues(words: &[Word]) -> Vec<Cue> {
    let mut lines: Vec<Vec<&Word>> = Vec::new();
    for w in words {
        match lines.last_mut() {
            Some(l) if w.start - l[l.len() - 1].end < 0.6 && w.end - l[0].start <= 7.0 => l.push(w),
            _ => lines.push(vec![w]),
        }
    }
    let ms = |s: f64| (s * 1000.0).round() as i64;
    lines
        .iter()
        .map(|l| Cue {
            start: ms(l[0].start),
            end: ms(l[l.len() - 1].end),
            extra: String::new(),
            text: l.iter().map(|w| w.text.as_str()).collect::<Vec<_>>().join(" "),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A line every five seconds, each measured at `offset` give or take 0.15 s.
    fn fitted(lines: usize, offset: impl Fn(usize) -> f64) -> Fix {
        let cues: Vec<Cue> = (0..lines as i64)
            .map(|i| Cue {
                start: 20_000 + i * 5000,
                end: 22_000 + i * 5000,
                extra: String::new(),
                text: String::new(),
            })
            .collect();
        let measured: Vec<_> = (0..lines).map(|i| Some(offset(i) + [0.0, 0.15, -0.1, 0.05, -0.15][i % 5])).collect();
        fix(&cues, &measured).unwrap()
    }

    fn expect(f: Fix, offsets: &[f64]) {
        assert_eq!(f.segments.len(), offsets.len(), "{:?}", f.segments);
        assert!(f.segments.iter().zip(offsets).all(|(s, o)| (s.1 - o).abs() < 0.11), "{:?}", f.segments);
    }

    #[test]
    fn small_cuts_are_ignored() {
        expect(fitted(300, |i| if i < 250 { 0.0 } else { -0.3 }), &[0.0]);
        expect(fitted(300, |i| [2.0, 2.3, 1.9][i / 100]), &[2.0]);
        // next to a real one as well
        expect(fitted(300, |i| [0.0, 5.0, 5.3][(i / 50).min(2)]), &[0.0, 5.3]);
    }

    #[test]
    fn real_cuts_are_kept() {
        expect(fitted(300, |i| if i < 250 { 0.0 } else { -0.5 }), &[0.0, -0.5]);
        expect(fitted(300, |i| [1.0, -1.0, 8.0][i / 100]), &[1.0, -1.0, 8.0]);
    }

    #[test]
    fn drift_is_followed_in_steps() {
        let f = fitted(600, |i| i as f64 / 200.0);
        assert!(f.err <= 0.2, "{} s off, {:?}", f.err, f.segments);
        assert!((0..600).all(|i| (f.shifts[i] - i as f64 / 200.0).abs() < 0.5), "{:?}", f.segments);
    }
}
