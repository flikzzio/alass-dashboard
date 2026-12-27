//! Jobs and their tasks. They live in the database, so a restart loses nothing; workers sleep until there is
//! something to do.

use crate::{app::App, db::now, eta, worker};
use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, Row, params, params_from_iter};
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, Ordering::Relaxed},
    },
    time::{Duration, Instant},
};

/// A task that was interrupted this often is probably what brings the service down.
const MAX_TRIES: i64 = 3;

pub struct Queue {
    state: Mutex<State>,
    wake: Condvar,
}

struct State {
    paused: bool,
    stopping: bool,
    running: HashMap<i64, Arc<Live>>,
}

/// How far the current pass over the audio is.
#[derive(Default)]
struct Progress {
    share: f64,
    /// When and at which share the pass was first heard of.
    from: Option<(Instant, f64)>,
    sent: Option<Instant>,
}

/// A task while it runs.
pub struct Live {
    pub cancel: Arc<AtomicBool>,
    log: Mutex<Vec<String>>,
    progress: Mutex<Progress>,
}

#[derive(Clone, Debug)]
pub struct Task {
    pub id: i64,
    pub job: i64,
    pub library: i64,
    pub subtitle: Option<i64>,
    pub action: String,
    pub video: String,
    pub label: String,
    pub language: String,
    pub data: Value,
    /// When it was asked for, or asked for again.
    pub created: i64,
    pub started: i64,
}

pub struct NewTask {
    pub subtitle: Option<i64>,
    pub action: &'static str,
    pub video: String,
    pub label: String,
    pub language: String,
    pub data: Value,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum End {
    Done,
    Failed,
    /// Nothing was changed, on purpose.
    Skipped,
    Cancelled,
}

impl End {
    fn name(self) -> &'static str {
        match self {
            End::Done => "done",
            End::Failed => "failed",
            End::Skipped => "skipped",
            End::Cancelled => "cancelled",
        }
    }
}

impl Queue {
    pub fn new(paused: bool) -> Self {
        Queue { state: Mutex::new(State { paused, stopping: false, running: HashMap::new() }), wake: Condvar::new() }
    }

    pub fn paused(&self) -> bool {
        self.state.lock().unwrap().paused
    }

    pub fn wake(&self) {
        // taking the lock makes sure that a worker about to sleep doesn't miss this
        drop(self.state.lock().unwrap());
        self.wake.notify_all();
    }

    pub fn stopping(&self) -> bool {
        self.state.lock().unwrap().stopping
    }

    /// Waits for some time, or less if something happens. False once the service is stopping.
    pub fn rest(&self, time: Duration) -> bool {
        let s = self.state.lock().unwrap();
        !s.stopping && !self.wake.wait_timeout(s, time).unwrap().0.stopping
    }

    pub fn live(&self, task: i64) -> Option<Arc<Live>> {
        self.state.lock().unwrap().running.get(&task).cloned()
    }

    /// Stops all work for a shutdown and waits for it. The tasks go back into the queue.
    pub fn stop(&self, limit: Duration) {
        let mut s = self.state.lock().unwrap();
        s.stopping = true;
        s.running.values().for_each(|l| l.cancel.store(true, Relaxed));
        self.wake.notify_all();
        let _ = self.wake.wait_timeout_while(s, limit, |s| !s.running.is_empty());
    }
}

impl Live {
    pub fn log(&self) -> Vec<String> {
        self.log.lock().unwrap().clone()
    }

    pub fn progress(&self) -> f64 {
        self.progress.lock().unwrap().share
    }

    /// The last line of the log.
    pub fn step(&self) -> Option<String> {
        self.log.lock().unwrap().last().cloned()
    }

    /// Seconds until the current pass ends at its speed so far, once that can be told.
    pub fn pass_left(&self) -> Option<f64> {
        let p = self.progress.lock().unwrap();
        let (start, share) = p.from?;
        let (seconds, done) = (start.elapsed().as_secs_f64(), p.share - share);
        (seconds >= 5.0 && done >= 0.02).then(|| (1.0 - p.share) * seconds / done)
    }
}

pub fn set_paused(app: &App, paused: bool) -> Result<()> {
    app.db.set("paused", if paused { "1" } else { "0" })?;
    app.queue.state.lock().unwrap().paused = paused;
    app.queue.wake.notify_all();
    app.emit("queue", json!({}));
    Ok(())
}

/// Puts tasks that were cut off by a crash or restart back into the queue.
pub fn recover(app: &App) -> Result<()> {
    let c = app.db.get();
    c.execute(
        "UPDATE tasks SET state = 'failed', finished = ?, message = 'Stopped after the service went down several times while working on it'
         WHERE state = 'running' AND tries >= ?",
        [now(), MAX_TRIES],
    )?;
    let n = c.execute("UPDATE tasks SET state = 'queued', started = NULL WHERE state = 'running'", [])?;
    if n > 0 {
        println!("continuing {n} interrupted task(s)");
    }
    c.execute(
        "UPDATE jobs SET finished = ? WHERE finished IS NULL
             AND NOT EXISTS (SELECT 1 FROM tasks WHERE job_id = jobs.id AND state IN ('queued', 'running'))",
        [now()],
    )?;
    Ok(())
}

pub struct NewJob<'a> {
    pub library: i64,
    pub action: &'a str,
    pub source: &'a str,
    pub label: &'a str,
    pub detail: &'a str,
}

pub struct Added {
    pub jobs: Vec<i64>,
    pub tasks: usize,
    /// Subtitles left out because something is waiting or running for them already.
    pub busy: usize,
}

/// Adds a job. A subtitle that already waits for the same thing isn't added twice; None if that leaves nothing.
pub fn add_job(app: &App, job: NewJob, tasks: Vec<NewTask>) -> Result<Option<i64>> {
    Ok(add_jobs(app, vec![(job, tasks)])?.jobs.first().copied())
}

/// Adds several jobs in one step. They form a batch, which can be cancelled as a whole.
pub fn add_jobs(app: &App, jobs: Vec<(NewJob, Vec<NewTask>)>) -> Result<Added> {
    let mut all = Added { jobs: Vec::new(), tasks: 0, busy: 0 };
    // a fresh download shouldn't wait behind a whole library
    let priority = (jobs.iter().map(|(_, tasks)| tasks.len()).sum::<usize>() <= 5) as i64;
    {
        let mut c = app.db.get();
        let tx = c.transaction()?;
        for (job, tasks) in jobs {
            tx.execute(
                "INSERT INTO jobs (library_id, action, source, label, detail, created) VALUES (?, ?, ?, ?, ?, ?)",
                params![job.library, job.action, job.source, job.label, job.detail, now()],
            )?;
            let id = tx.last_insert_rowid();
            let (count, mut added) = (tasks.len(), 0);
            for t in tasks {
                // a download from Bazarr is synced in any case, what a user asks for only makes sense once
                if job.source != "manual" || !in_the_way(&tx, &t)? {
                    added += add_task(&tx, id, priority, t)? as usize;
                }
            }
            if added > 0 {
                all.jobs.push(id);
            } else {
                tx.execute("DELETE FROM jobs WHERE id = ?", [id])?;
            }
            all.tasks += added;
            all.busy += count - added;
        }
        if let [first, _, ..] = all.jobs[..] {
            for id in &all.jobs {
                tx.execute("UPDATE jobs SET batch = ? WHERE id = ?", [first, *id])?;
            }
        }
        tx.commit()?;
    }
    if !all.jobs.is_empty() {
        app.queue.wake();
    }
    for id in &all.jobs {
        app.emit("job", json!({ "id": id }));
    }
    Ok(all)
}

/// Whether a subtitle has work that this task would get in the way of. The same task still waiting is left to
/// `add_task`, which moves it to the front.
fn in_the_way(c: &Connection, t: &NewTask) -> Result<bool> {
    Ok(c.prepare_cached(
        "SELECT EXISTS (SELECT 1 FROM tasks WHERE state IN ('queued', 'running') AND subtitle_id = ?1
             AND NOT (state = 'queued' AND action = ?2))",
    )?
    .query_row(params![t.subtitle, t.action], |r| r.get(0))?)
}

/// Returns false when the same is already waiting.
pub fn add_task(c: &Connection, job: i64, priority: i64, t: NewTask) -> Result<bool> {
    if let Some(s) = t.subtitle {
        let waiting: Option<i64> = c
            .prepare_cached("SELECT id FROM tasks WHERE state = 'queued' AND subtitle_id = ? AND action = ? LIMIT 1")?
            .query_row(params![s, t.action], |r| r.get(0))
            .optional()?;
        if let Some(waiting) = waiting {
            c.execute("UPDATE tasks SET priority = max(priority, ?) WHERE id = ?", [priority, waiting])?;
            return Ok(false);
        }
    }
    let lane = if t.action == "sync" { "sync" } else { "download" };
    c.prepare_cached(
        "INSERT INTO tasks (job_id, subtitle_id, action, lane, video, label, language, data, priority, created)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )?
    .execute(params![
        job,
        t.subtitle,
        t.action,
        lane,
        t.video,
        t.label,
        t.language,
        t.data.to_string(),
        priority,
        now()
    ])?;
    Ok(true)
}

/// Waits for the next task of a lane. None when the service is stopping.
pub fn next(app: &App, lane: &str) -> Option<(Task, Arc<Live>)> {
    next_by(app, lane, now)
}

/// The same by another clock.
pub fn next_by(app: &App, lane: &str, clock: impl Fn() -> i64) -> Option<(Task, Arc<Live>)> {
    let mut s = app.queue.state.lock().unwrap();
    loop {
        if s.stopping {
            return None;
        }
        let mut sleep = None;
        if !s.paused {
            // the same time for both: what becomes ready in between would be too early for one and too late for the other
            let now = clock();
            match claim(app, lane, now) {
                Ok(Some(task)) => {
                    let live = Arc::new(Live {
                        cancel: Default::default(),
                        log: Default::default(),
                        progress: Default::default(),
                    });
                    s.running.insert(task.id, live.clone());
                    drop(s);
                    app.emit("task", json!({ "id": task.id, "job": task.job, "state": "running" }));
                    return Some((task, live));
                }
                Ok(None) => sleep = next_ready(app, lane, now).unwrap_or(Some(60)),
                Err(e) => {
                    eprintln!("could not read the queue: {e:#}");
                    sleep = Some(60);
                }
            }
        }
        s = match sleep {
            Some(seconds) => app.queue.wake.wait_timeout(s, Duration::from_secs(seconds.max(1) as u64)).unwrap().0,
            None => app.queue.wake.wait(s).unwrap(),
        };
    }
}

fn claim(app: &App, lane: &str, now: i64) -> Result<Option<Task>> {
    let c = app.db.get();
    // two subtitles of one video share its transcript, so the second waits for the first
    let task = c
        .prepare_cached(
            "SELECT t.id, t.job_id, j.library_id, t.subtitle_id, t.action, t.video, t.label, t.language, t.data, t.created
             FROM tasks t JOIN jobs j ON j.id = t.job_id
             WHERE t.state = 'queued' AND t.lane = ?1 AND t.ready <= ?2
                 AND NOT EXISTS (SELECT 1 FROM tasks r WHERE r.state = 'running' AND r.lane = ?1 AND r.video = t.video)
             ORDER BY t.priority DESC, t.id LIMIT 1",
        )?
        .query_row(params![lane, now], |r| {
            Ok(Task {
                id: r.get(0)?,
                job: r.get(1)?,
                library: r.get(2)?,
                subtitle: r.get(3)?,
                action: r.get(4)?,
                video: r.get(5)?,
                label: r.get(6)?,
                language: r.get(7)?,
                data: serde_json::from_str(&r.get::<_, String>(8)?).unwrap_or_default(),
                created: r.get(9)?,
                started: now,
            })
        })
        .optional()?;
    if let Some(t) = &task {
        c.execute(
            "UPDATE tasks SET state = 'running', started = ?, tries = tries + 1, message = '' WHERE id = ?",
            [now, t.id],
        )?;
    }
    Ok(task)
}

/// Seconds until a task that was put off may start.
fn next_ready(app: &App, lane: &str, now: i64) -> Result<Option<i64>> {
    let c = app.db.get();
    let ready: Option<i64> = c.query_row(
        "SELECT min(ready) FROM tasks WHERE state = 'queued' AND lane = ?1 AND ready > ?2",
        params![lane, now],
        |r| r.get(0),
    )?;
    Ok(ready.map(|r| r - now))
}

/// Adds a line to a running task's log.
pub fn note(app: &App, task: &Task, live: &Live, line: String) {
    app.emit("log", json!({ "task": task.id, "line": line }));
    live.log.lock().unwrap().push(line);
}

pub fn progress(app: &App, task: &Task, live: &Live, share: f64) {
    let mut p = live.progress.lock().unwrap();
    if p.from.is_none() || share < p.share {
        p.from = Some((Instant::now(), share));
    }
    p.share = share;
    if p.sent.is_none_or(|t| t.elapsed() > Duration::from_secs(1)) {
        p.sent = Some(Instant::now());
        app.emit("progress", json!({ "task": task.id, "progress": share }));
    }
}

pub fn finish(app: &App, task: &Task, live: &Live, end: End, message: &str) -> Result<()> {
    let log = live.log().join("\n");
    let closed = {
        let mut c = app.db.get();
        let tx = c.transaction()?;
        tx.execute(
            "UPDATE tasks SET state = ?, finished = ?, message = ?, log = ? WHERE id = ?",
            params![end.name(), now(), message, log, task.id],
        )?;
        let closed = close_job(&tx, task.job)?;
        tx.commit()?;
        closed
    };
    release(app, task);
    if closed {
        app.emit("job", json!({ "id": task.job }));
    }
    app.emit("task", json!({ "id": task.id, "job": task.job, "state": end, "subtitle": task.subtitle }));
    Ok(())
}

/// Puts a task back to be started later, or right after a restart. It doesn't count as a try.
pub fn put_off(app: &App, task: &Task, until: i64, why: &str) -> Result<()> {
    app.db.get().execute(
        "UPDATE tasks SET state = 'queued', started = NULL, ready = ?, message = ?, tries = tries - 1 WHERE id = ?",
        params![until, why, task.id],
    )?;
    release(app, task);
    app.emit("task", json!({ "id": task.id, "job": task.job, "state": "queued" }));
    Ok(())
}

/// Lets go of a task that isn't worked on any more. One whose state wasn't saved starts again after a restart.
pub fn release(app: &App, task: &Task) {
    app.queue.state.lock().unwrap().running.remove(&task.id);
    app.queue.wake.notify_all();
}

/// Ends a job whose last task has ended.
fn close_job(c: &Connection, job: i64) -> Result<bool> {
    let done = c.execute(
        "UPDATE jobs SET finished = ?1 WHERE id = ?2 AND finished IS NULL
             AND NOT EXISTS (SELECT 1 FROM tasks WHERE job_id = ?2 AND state IN ('queued', 'running'))",
        [now(), job],
    )?;
    Ok(done > 0)
}

/// What to cancel.
#[derive(Clone, Copy)]
pub enum Scope {
    Task {
        job: i64,
        task: i64,
    },
    Job(i64),
    /// All jobs that were started together with this one.
    Batch(i64),
    /// Everything, because the library is about to go.
    Library(i64),
}

/// The sync of a subtitle that a replacement or search has already brought.
const FOLLOW_UP: &str = "(t.action = 'sync' AND j.action <> 'sync')";

/// Cancels tasks. A subtitle that has already been replaced is still synced, unless that task itself is cancelled.
pub fn cancel(app: &App, scope: Scope) -> Result<()> {
    let (which, ids) = match scope {
        Scope::Task { job, task } => ("j.id = ? AND t.id = ?".to_owned(), vec![job, task]),
        Scope::Job(job) => (format!("j.id = ? AND NOT {FOLLOW_UP}"), vec![job]),
        Scope::Batch(job) => {
            (format!("(j.id = ?1 OR j.batch = (SELECT batch FROM jobs WHERE id = ?1)) AND NOT {FOLLOW_UP}"), vec![job])
        }
        Scope::Library(library) => ("j.library_id = ?".to_owned(), vec![library]),
    };
    let tasks: Vec<(i64, i64)> = {
        let mut c = app.db.get();
        let tx = c.transaction()?;
        let tasks: Vec<(i64, i64)> = tx
            .prepare(&format!(
                "SELECT t.id, t.job_id FROM tasks t JOIN jobs j ON j.id = t.job_id
                 WHERE t.state IN ('queued', 'running') AND {which}"
            ))?
            .query_map(params_from_iter(&ids), |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<_, _>>()?;
        for (task, _) in &tasks {
            tx.prepare_cached(
                "UPDATE tasks SET state = 'cancelled', finished = ?, message = 'Cancelled' WHERE id = ? AND state = 'queued'",
            )?
            .execute([now(), *task])?;
        }
        tx.commit()?;
        tasks
    };
    for (task, _) in &tasks {
        if let Some(live) = app.queue.live(*task) {
            live.cancel.store(true, Relaxed);
        }
    }
    let mut jobs: Vec<i64> = tasks.into_iter().map(|(_, job)| job).collect();
    jobs.sort();
    jobs.dedup();
    for job in jobs {
        close_job(&app.db.get(), job)?;
        app.emit("job", json!({ "id": job }));
    }
    // a replacement that a crash had put back into the queue may have left its file missing
    worker::put_back_missing(app)
}

/// Starts the failed and cancelled tasks of a job again, except for subtitles that something else is being done to.
pub fn retry(app: &App, job: i64) -> Result<usize> {
    let n = {
        let c = app.db.get();
        let n = c.execute(
            "UPDATE tasks SET state = 'queued', tries = 0, ready = 0, created = ?, started = NULL, finished = NULL, message = '',
                 log = '', data = json_remove(data, '$.changing', '$.no_model')
             WHERE job_id = ? AND state IN ('failed', 'cancelled')
                 AND NOT EXISTS (SELECT 1 FROM tasks o WHERE o.subtitle_id = tasks.subtitle_id AND o.state IN ('queued', 'running'))",
            [now(), job],
        )?;
        if n > 0 {
            c.execute("UPDATE jobs SET finished = NULL WHERE id = ?", [job])?;
        }
        n
    };
    app.queue.wake();
    app.emit("job", json!({ "id": job }));
    Ok(n)
}

// ---- what the pages show ----

const JOB: &str = "SELECT j.*, l.name AS library, count(*) AS total,
        sum(t.state = 'queued') AS queued, sum(t.state = 'running') AS running, sum(t.state = 'done') AS done,
        sum(t.state = 'failed') AS failed, sum(t.state = 'skipped') AS skipped, sum(t.state = 'cancelled') AS cancelled,
        sum(t.state IN ('queued', 'running') AND NOT (t.action = 'sync' AND j.action <> 'sync')) AS open
    FROM jobs j JOIN libraries l ON l.id = j.library_id JOIN tasks t ON t.job_id = j.id";

fn job_row(r: &Row) -> rusqlite::Result<Value> {
    let n = |k: &str| r.get::<_, i64>(k);
    Ok(json!({
        "id": n("id")?, "library": r.get::<_, String>("library")?, "action": r.get::<_, String>("action")?,
        "source": r.get::<_, String>("source")?, "label": r.get::<_, String>("label")?,
        "detail": r.get::<_, String>("detail")?, "created": n("created")?,
        "finished": r.get::<_, Option<i64>>("finished")?, "total": n("total")?, "queued": n("queued")?,
        "running": n("running")?, "done": n("done")?, "failed": n("failed")?, "skipped": n("skipped")?,
        "cancelled": n("cancelled")?, "open": n("open")?, "batch": r.get::<_, Option<i64>>("batch")?,
    }))
}

/// Adds the seconds left, where they can be told.
fn with_eta(times: &HashMap<i64, i64>, mut v: Value) -> Value {
    v["eta"] = v["id"].as_i64().and_then(|id| times.get(&id)).copied().into();
    v
}

/// Unfinished jobs first, then the latest finished ones. `open` counts the waiting and running tasks of all jobs.
pub fn jobs(app: &App, limit: i64) -> Result<Value> {
    let eta = eta::of(app)?;
    let (jobs, running, open) = {
        let c = app.db.get();
        let mut q = c.prepare_cached(&format!(
            "{JOB} GROUP BY j.id ORDER BY j.finished IS NOT NULL, j.finished DESC, j.id LIMIT ?"
        ))?;
        let jobs: Vec<Value> = q.query_map([limit], job_row)?.collect::<Result<_, _>>()?;
        let mut q = c.prepare_cached(&format!("{TASK} WHERE t.state = 'running' ORDER BY t.started"))?;
        let open: i64 =
            c.query_row("SELECT count(*) FROM tasks WHERE state IN ('queued', 'running')", [], |r| r.get(0))?;
        (jobs, q.query_map([], task_row)?.collect::<Result<Vec<_>, _>>()?, open)
    };
    let jobs: Vec<Value> = jobs.into_iter().map(|j| with_eta(&eta.jobs, j)).collect();
    let running: Vec<Value> = running.into_iter().map(|t| with_eta(&eta.tasks, with_live(app, t))).collect();
    Ok(json!({ "jobs": jobs, "running": running, "open": open, "paused": app.queue.paused() }))
}

/// A job with its tasks, or only the first of them. While it isn't finished, what is going on comes first and then what
/// went wrong.
pub fn job(app: &App, id: i64, limit: Option<i64>) -> Result<Option<Value>> {
    const RANK: &str = "CASE t.state WHEN 'running' THEN 0 WHEN 'failed' THEN 1 WHEN 'queued' THEN 2
                            WHEN 'cancelled' THEN 4 ELSE 3 END, t.id";
    let eta = eta::of(app)?;
    let (job, tasks, together) = {
        let c = app.db.get();
        let job = c.query_row(&format!("{JOB} WHERE j.id = ? GROUP BY j.id"), [id], job_row).optional()?;
        let Some(job) = job else { return Ok(None) };
        let order = if job["finished"].is_null() { RANK } else { "t.id" };
        let mut q = c.prepare_cached(&format!("{TASK} WHERE t.job_id = ? ORDER BY {order} LIMIT ?"))?;
        let together: i64 = c.query_row(
            "SELECT count(*) FROM jobs WHERE batch = (SELECT batch FROM jobs WHERE id = ?) AND finished IS NULL",
            [id],
            |r| r.get(0),
        )?;
        // to SQLite, a negative limit is none
        let limit = limit.map_or(-1, |n| n.max(0));
        (job, q.query_map([id, limit], task_row)?.collect::<Result<Vec<_>, _>>()?, together)
    };
    let tasks: Vec<Value> = tasks.into_iter().map(|t| with_eta(&eta.tasks, with_live(app, t))).collect();
    Ok(Some(json!({
        "job": with_eta(&eta.jobs, job), "tasks": tasks, "together": together, "paused": app.queue.paused(),
    })))
}

const TASK: &str =
    "SELECT t.*, s.library_id, s.kind, s.title_id FROM tasks t LEFT JOIN subtitles s ON s.id = t.subtitle_id";

fn task_row(r: &Row) -> rusqlite::Result<Value> {
    let state: String = r.get("state")?;
    let ready: i64 = r.get("ready")?;
    Ok(json!({
        "id": r.get::<_, i64>("id")?, "job": r.get::<_, i64>("job_id")?, "subtitle": r.get::<_, Option<i64>>("subtitle_id")?,
        "action": r.get::<_, String>("action")?, "label": r.get::<_, String>("label")?,
        "language": r.get::<_, String>("language")?, "ready": (state == "queued" && ready > now()).then_some(ready),
        "state": state, "started": r.get::<_, Option<i64>>("started")?, "finished": r.get::<_, Option<i64>>("finished")?,
        "message": r.get::<_, String>("message")?,
    }))
}

fn with_live(app: &App, mut task: Value) -> Value {
    if let Some(live) = task["id"].as_i64().and_then(|id| app.queue.live(id)) {
        task["progress"] = live.progress().into();
        task["step"] = live.step().into();
    }
    task
}

pub fn log(app: &App, task: i64) -> Result<Vec<String>> {
    if let Some(live) = app.queue.live(task) {
        return Ok(live.log());
    }
    let log: Option<String> =
        app.db.get().query_row("SELECT log FROM tasks WHERE id = ?", [task], |r| r.get(0)).optional()?;
    Ok(log.unwrap_or_default().lines().map(str::to_owned).collect())
}
