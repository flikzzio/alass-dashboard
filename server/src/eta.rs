//! How long the queue will still take. Worked out from what similar tasks took lately, and only while somebody looks
//! at the queue.

use crate::{app::App, db::now, engine::sync, engine::transcribe};
use anyhow::Result;
use rusqlite::{Connection, params};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    fs,
    path::Path,
    sync::Mutex,
};

/// Recent tasks to learn from, per kind.
const SAMPLE: usize = 20;
/// With fewer than this, nothing is said.
const ENOUGH: usize = 3;
/// Videos looked up on disk per call, for those that were never synced here.
const LOOKUPS: usize = 100;

/// Seconds left, by id. What can't be told is missing.
#[derive(Debug, Default)]
pub struct Times {
    pub jobs: HashMap<i64, i64>,
    /// Only the running ones.
    pub tasks: HashMap<i64, i64>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Action {
    Sync,
    Replace,
    Search,
}

/// Seconds that recent tasks took.
#[derive(Debug, Default)]
struct Samples {
    /// Syncs that had to transcribe the video first, which takes minutes instead of seconds.
    transcribed: Vec<f64>,
    cached: Vec<f64>,
    replace: Vec<f64>,
    search: Vec<f64>,
    /// How many replacements and searches found something, and so were followed by a sync.
    found: [(usize, usize); 2],
}

#[derive(Clone, Debug)]
struct Open {
    id: i64,
    job: i64,
    action: Action,
    video: String,
    first: bool,
    /// Its sync needs a transcript of the speech.
    listens: bool,
    /// Seconds until it may start.
    ready: f64,
    running: Option<Running>,
}

#[derive(Clone, Copy, Debug, Default)]
struct Running {
    elapsed: f64,
    /// None before the transcription, true during and false after it.
    transcribing: Option<bool>,
    /// Seconds until the current pass over the audio ends.
    pass: Option<f64>,
}

/// What a task usually takes in total, or still takes after some time: the median of those that took longer.
fn typical(sample: &[f64], elapsed: f64) -> Option<f64> {
    if sample.len() < ENOUGH {
        return None;
    }
    let mut longer: Vec<f64> = sample.iter().copied().filter(|s| *s >= elapsed).collect();
    longer.sort_by(f64::total_cmp);
    let n = longer.len();
    (n > 0).then(|| (longer[(n - 1) / 2] + longer[n / 2]) / 2.0 - elapsed)
}

impl Samples {
    fn sync(&self, transcribes: bool) -> &[f64] {
        if transcribes { &self.transcribed } else { &self.cached }
    }

    fn of(&self, action: Action, transcribes: bool) -> &[f64] {
        match action {
            Action::Sync => self.sync(transcribes),
            Action::Replace => &self.replace,
            Action::Search => &self.search,
        }
    }

    /// The share of replacements or searches that a sync followed.
    fn success(&self, action: Action) -> f64 {
        let (found, all) = self.found[(action == Action::Search) as usize];
        if all == 0 { 1.0 } else { found as f64 / all as f64 }
    }

    fn left(&self, action: Action, transcribes: bool, r: Running) -> Option<f64> {
        let rest = typical(&self.cached, 0.0);
        match r {
            Running { transcribing: Some(true), pass: Some(pass), .. } => Some(pass + rest.unwrap_or(0.0)),
            Running { transcribing: Some(false), .. } if rest.is_some() => rest,
            Running { transcribing, elapsed, .. } => {
                typical(self.of(action, transcribes || transcribing.is_some()), elapsed)
            }
        }
    }
}

/// Runs the tasks of a lane in the order in which the queue will start them. `length` tells how long one takes and
/// `end` hears when it ends. After one of unknown length nothing can be told any more.
fn play(
    workers: usize,
    running: Vec<(Open, Option<f64>)>,
    mut waiting: VecDeque<Open>,
    mut length: impl FnMut(&Open) -> Option<f64>,
    mut end: impl FnMut(&Open, Option<f64>),
) {
    let mut busy: Vec<(f64, String)> = Vec::new();
    let mut known = true;
    for (task, left) in running {
        end(&task, left);
        known &= left.is_some();
        busy.extend(left.map(|l| (l, task.video)));
    }
    let mut at = 0.0;
    while known && !waiting.is_empty() {
        busy.retain(|(ends, _)| *ends > at);
        while busy.len() < workers {
            let free = |t: &Open| t.ready <= at && !busy.iter().any(|(_, video)| *video == t.video);
            let Some(task) = waiting.iter().position(free).and_then(|i| waiting.remove(i)) else { break };
            let ends = length(&task).map(|l| at + l);
            end(&task, ends);
            let Some(ends) = ends else {
                known = false;
                break;
            };
            busy.push((ends, task.video));
        }
        let starts = waiting.iter().map(|t| t.ready).filter(|r| *r > at);
        at = busy.iter().map(|(ends, _)| *ends).chain(starts).fold(f64::INFINITY, f64::min);
    }
    waiting.iter().for_each(|t| end(t, None));
}

/// `open` is in the order of the queue, `cached` are the videos that have a transcript already.
fn plan(open: &[Open], samples: &Samples, mut cached: HashSet<String>, workers: usize) -> Times {
    let mut jobs: HashMap<i64, Option<f64>> = HashMap::new();
    let mut tasks = HashMap::new();
    let mut later = |jobs: &mut HashMap<i64, Option<f64>>, t: &Open, ends: Option<f64>| {
        let job = jobs.entry(t.job).or_insert(Some(0.0));
        *job = job.zip(ends).map(|(a, b)| a.max(b));
        if let (Some(_), Some(ends)) = (t.running, ends) {
            tasks.insert(t.id, ends.ceil() as i64);
        }
    };
    let split = |sync: bool| {
        let (running, waiting): (Vec<Open>, Vec<Open>) =
            open.iter().filter(|t| (t.action == Action::Sync) == sync).cloned().partition(|t| t.running.is_some());
        (running, VecDeque::from(waiting))
    };
    let left = |t: &Open, cached: &HashSet<String>| {
        samples.left(t.action, t.listens && !cached.contains(&t.video), t.running.unwrap_or_default())
    };

    // downloads come first, because most of them add a sync
    let mut follow_ups: Vec<Open> = Vec::new();
    let (running, waiting) = split(false);
    let running = running.into_iter().map(|t| (t.clone(), left(&t, &cached))).collect();
    play(
        1,
        running,
        waiting,
        |t| typical(samples.of(t.action, false), 0.0),
        |t, ends| {
            later(&mut jobs, t, ends);
            if let Some(ends) = ends.filter(|_| samples.success(t.action) > 0.0) {
                follow_ups.push(Open { ready: ends, running: None, ..t.clone() });
            }
        },
    );

    let (running, mut waiting) = split(true);
    let running: Vec<_> = running.into_iter().map(|t| (t.clone(), left(&t, &cached))).collect();
    cached.extend(running.iter().filter(|(t, _)| t.listens).map(|(t, _)| t.video.clone()));
    // a follow-up is queued ahead of a whole library, like any fresh download
    let place = waiting.iter().position(|t| !t.first).unwrap_or(waiting.len());
    let rest = waiting.split_off(place);
    waiting.extend(follow_ups);
    waiting.extend(rest);
    play(
        workers,
        running,
        waiting,
        |t| {
            let transcribes = t.listens && cached.insert(t.video.clone());
            let share = if t.action == Action::Sync { 1.0 } else { samples.success(t.action) };
            typical(samples.sync(transcribes), 0.0).map(|l| l * share)
        },
        |t, ends| later(&mut jobs, t, ends),
    );
    Times { jobs: jobs.into_iter().filter_map(|(id, ends)| Some((id, ends?.ceil() as i64))).collect(), tasks }
}

/// The time left for everything in the queue. Does nothing much when that is empty.
pub fn of(app: &App) -> Result<Times> {
    /// Keys of videos in the queue that were never synced here, so that a disk isn't asked for them again and again.
    static LOOKED_UP: Mutex<Option<HashMap<String, String>>> = Mutex::new(None);

    let (rows, samples) = {
        let c = app.db.get();
        let rows = open(&c, app.config.speech.is_some())?;
        let samples = if rows.is_empty() { Samples::default() } else { samples(&c)? };
        (rows, samples)
    };
    // never held together with the database or the queue, as a worker holds the queue while it waits for the database
    let mut looked_up = LOOKED_UP.lock().unwrap();
    if rows.is_empty() {
        *looked_up = None;
        return Ok(Times::default());
    }
    let folder = app.folder("cache");
    let transcript = |key: &str| ["words", "default.words"].iter().any(|k| folder.join(format!("{key}.{k}")).exists());
    let known = looked_up.get_or_insert_default();
    let (mut cached, mut seen, mut lookups) = (HashSet::new(), HashSet::new(), 0);
    for (task, keys) in rows.iter().filter(|(t, _)| t.listens) {
        if !seen.insert(&task.video) {
            continue;
        }
        if keys.is_none() && !known.contains_key(&task.video) && lookups < LOOKUPS {
            lookups += 1;
            let video = Path::new(&task.video);
            let key = fs::metadata(video).map(|m| sync::video_key(video, m.len())).unwrap_or_default();
            known.insert(task.video.clone(), key);
        }
        let keys = keys.as_ref().or(known.get(&task.video));
        if keys.is_some_and(|keys| keys.split(',').any(transcript)) {
            cached.insert(task.video.clone());
        }
    }
    drop(looked_up);
    let open: Vec<Open> = rows
        .into_iter()
        .map(|(mut t, _)| {
            if let (Some(running), Some(live)) = (&mut t.running, app.queue.live(t.id)) {
                let log = live.log();
                let started = log.iter().rposition(|l| l == transcribe::STARTED);
                running.transcribing = started.map(|at| at + 1 == log.len());
                running.pass = live.pass_left();
            }
            t
        })
        .collect();
    Ok(plan(&open, &samples, cached, app.config.sync_workers))
}

/// The unfinished tasks in the order of the queue, each with the cache keys known for its video.
fn open(c: &Connection, transcribes: bool) -> Result<Vec<(Open, Option<String>)>> {
    let now = now();
    let mut q = c.prepare_cached(
        "SELECT t.id, t.job_id, t.action, t.video, t.priority, t.ready, t.started, t.state = 'running',
             coalesce(s.flag = 'forced', json_extract(t.data, '$.forced'), 0),
             (SELECT group_concat(key) FROM cached_videos WHERE path = t.video)
         FROM tasks t LEFT JOIN subtitles s ON s.id = t.subtitle_id
         WHERE t.state IN ('queued', 'running') ORDER BY t.priority DESC, t.id",
    )?;
    let rows = q.query_map([], |r| {
        let action = match r.get::<_, String>(2)?.as_str() {
            "sync" => Action::Sync,
            "replace" => Action::Replace,
            _ => Action::Search,
        };
        let elapsed = (now - r.get::<_, Option<i64>>(6)?.unwrap_or(now)).max(0) as f64;
        let task = Open {
            id: r.get(0)?,
            job: r.get(1)?,
            action,
            video: r.get(3)?,
            first: r.get::<_, i64>(4)? > 0,
            // forced subtitles are only compared with speech activity
            listens: transcribes && !r.get::<_, bool>(8)?,
            ready: (r.get::<_, i64>(5)? - now).max(0) as f64,
            running: r.get::<_, bool>(7)?.then(|| Running { elapsed, ..Default::default() }),
        };
        Ok((task, r.get(9)?))
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}

fn samples(c: &Connection) -> Result<Samples> {
    let mut all = Samples::default();
    // the second condition lets SQLite use its index
    let mut q = c.prepare_cached(
        "SELECT finished - started, state = 'done', instr(log, ?1) > 0 FROM tasks
         WHERE action = ?2 AND state IN ('done', 'skipped') AND started IS NOT NULL ORDER BY id DESC LIMIT ?3",
    )?;
    let mut latest = |action: &str, limit: usize| -> Result<Vec<(f64, bool, bool)>> {
        let rows = q.query_map(params![transcribe::STARTED, action, limit as i64], |r| {
            Ok((r.get::<_, i64>(0)?.max(0) as f64, r.get(1)?, r.get(2)?))
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    };
    for (seconds, done, transcribed) in latest("sync", SAMPLE * 10)? {
        let group = if transcribed { &mut all.transcribed } else { &mut all.cached };
        // a skipped subtitle was hardly looked at
        if done && group.len() < SAMPLE {
            group.push(seconds);
        }
    }
    // a search that finds nothing takes its time as well
    for (i, action) in ["replace", "search"].into_iter().enumerate() {
        let rows = latest(action, SAMPLE)?;
        all.found[i] = (rows.iter().filter(|r| r.1).count(), rows.len());
        *if i == 0 { &mut all.replace } else { &mut all.search } = rows.into_iter().map(|r| r.0).collect();
    }
    Ok(all)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn samples() -> Samples {
        Samples {
            transcribed: vec![280.0, 300.0, 5000.0],
            cached: vec![9.0, 10.0, 11.0],
            replace: vec![40.0, 40.0, 40.0, 40.0],
            search: Vec::new(),
            found: [(3, 4), (0, 0)],
        }
    }

    fn task(id: i64, job: i64, action: Action, video: &str) -> Open {
        Open { id, job, action, video: video.into(), first: false, listens: true, ready: 0.0, running: None }
    }

    fn sync(id: i64, job: i64, video: &str) -> Open {
        task(id, job, Action::Sync, video)
    }

    fn running(t: Open, elapsed: f64) -> Open {
        Open { running: Some(Running { elapsed, ..Default::default() }), ..t }
    }

    fn cached(videos: &[&str]) -> HashSet<String> {
        videos.iter().map(|v| v.to_string()).collect()
    }

    #[test]
    fn nothing_is_said_without_enough_data() {
        let few = Samples { cached: vec![10.0, 10.0], ..Default::default() };
        let t = plan(&[running(sync(1, 1, "a"), 2.0), sync(2, 2, "b")], &few, cached(&["a", "b"]), 1);
        assert!(t.jobs.is_empty() && t.tasks.is_empty(), "{t:?}");
    }

    #[test]
    fn the_unknown_spoils_only_what_comes_after_it() {
        let open = [running(sync(1, 1, "a"), 0.0), task(2, 2, Action::Search, "b"), sync(3, 3, "c")];
        let t = plan(&open, &samples(), cached(&["a", "c"]), 1);
        assert_eq!((t.jobs.get(&1), t.jobs.get(&2), t.jobs.get(&3)), (Some(&10), None, Some(&20)));
    }

    #[test]
    fn transcribing_counts_once_per_video() {
        let open = [sync(1, 1, "a"), sync(2, 1, "a"), sync(3, 2, "b")];
        assert_eq!(plan(&open, &samples(), cached(&["b"]), 1).jobs, HashMap::from([(1, 310), (2, 320)]));
        assert_eq!(plan(&open, &samples(), cached(&["a", "b"]), 1).jobs, HashMap::from([(1, 20), (2, 30)]));
    }

    #[test]
    fn forced_subtitles_need_no_transcript() {
        let forced = Open { listens: false, ..sync(1, 1, "a") };
        assert_eq!(
            plan(&[forced, sync(2, 2, "a")], &samples(), cached(&[]), 1).jobs,
            HashMap::from([(1, 10), (2, 310)])
        );
    }

    #[test]
    fn a_running_task_uses_what_is_known_about_it() {
        let s = samples();
        let left = |r: Running| s.left(Action::Sync, true, r);
        assert_eq!(left(Running { elapsed: 100.0, ..Default::default() }), Some(200.0));
        assert_eq!(left(Running { elapsed: 400.0, ..Default::default() }), Some(4600.0), "longer than most");
        assert_eq!(left(Running { elapsed: 6000.0, ..Default::default() }), None, "longer than any");
        let transcribing = Running { elapsed: 100.0, transcribing: Some(true), pass: Some(60.0) };
        assert_eq!(left(transcribing), Some(70.0), "the pass and the matching after it");
        assert_eq!(left(Running { pass: None, ..transcribing }), Some(200.0));
        assert_eq!(left(Running { transcribing: Some(false), ..transcribing }), Some(10.0));
    }

    #[test]
    fn workers_share_the_work_but_not_a_video() {
        let open = [sync(1, 1, "a"), sync(2, 1, "a"), sync(3, 1, "b"), sync(4, 1, "c")];
        let known = cached(&["a", "b", "c"]);
        assert_eq!(plan(&open, &samples(), known.clone(), 1).jobs[&1], 40);
        assert_eq!(plan(&open, &samples(), known.clone(), 2).jobs[&1], 20);
        assert_eq!(plan(&open, &samples(), known, 8).jobs[&1], 20, "two of them share a video");
    }

    #[test]
    fn a_replacement_brings_a_sync_with_it() {
        // three of four find something, so three quarters of a sync are expected
        let open = [running(task(1, 1, Action::Replace, "a"), 30.0), task(2, 1, Action::Replace, "b")];
        let t = plan(&open, &samples(), cached(&["a", "b"]), 1);
        assert_eq!((t.tasks[&1], t.jobs[&1]), (10, 58));
        let none = Samples { found: [(0, 4), (0, 0)], ..samples() };
        assert_eq!(plan(&open, &none, cached(&[]), 1).jobs[&1], 50);
        let unknown = Samples { cached: Vec::new(), ..samples() };
        assert!(plan(&open, &unknown, cached(&["a", "b"]), 1).jobs.is_empty(), "the sync can't be told");
    }

    #[test]
    fn a_follow_up_goes_ahead_of_a_library() {
        let mut open = vec![running(task(1, 1, Action::Replace, "x"), 35.0)];
        open.extend((2..12).map(|i| sync(i, 2, &format!("v{i}"))));
        let known: HashSet<String> = open.iter().map(|t| t.video.clone()).collect();
        let t = plan(&open, &samples(), known, 1);
        assert_eq!((t.jobs[&1], t.jobs[&2]), (18, 108));
    }

    #[test]
    fn a_task_that_was_put_off_is_waited_for() {
        let open = [Open { ready: 60.0, ..sync(1, 1, "a") }, sync(2, 2, "b")];
        assert_eq!(plan(&open, &samples(), cached(&["a", "b"]), 1).jobs, HashMap::from([(1, 70), (2, 10)]));
    }

    #[test]
    fn a_big_queue_is_no_trouble() {
        let open: Vec<Open> = (0..20_000).map(|i| sync(i, 1, &format!("/media/show/episode {}.mkv", i / 2))).collect();
        let start = std::time::Instant::now();
        assert!(plan(&open, &samples(), cached(&[]), 2).jobs[&1] > 0);
        assert!(start.elapsed().as_secs() < 5);
    }
}
