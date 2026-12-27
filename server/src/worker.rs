//! The threads that do the work: syncing subtitles and fetching other ones from Bazarr.

use crate::{
    app::App,
    bazarr::{Bazarr, Item, Language},
    catalog, db,
    engine::{
        models::NoModel,
        run::{Cancelled, Ctx},
        sync::{self, Skip, Status},
    },
    files::{self, Kept, Stamp},
    library::{self, Library},
    queue::{self, End, Live, NewTask, Task},
    srt,
};
use anyhow::{Context, Result, anyhow, bail};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::{
    cell::OnceCell,
    collections::HashSet,
    fs,
    io::ErrorKind,
    panic::{AssertUnwindSafe, catch_unwind},
    path::{Path, PathBuf},
    sync::{Arc, atomic::Ordering::Relaxed},
    thread,
    time::{Duration, Instant},
};

/// A video is left alone until it hasn't changed for this long (seconds).
const SETTLED: i64 = 60;
/// Copying a large file can take an hour. After this the subtitle is left as it is.
const PATIENCE: i64 = 90 * 60;
/// How long a sync waits for a speech model that can't be downloaded.
const MODEL_LIMIT: i64 = 86400;
/// How long Bazarr gets to come up with another subtitle.
const SEARCH_LIMIT: i64 = 20 * 60;
/// How long it may go without a proper answer meanwhile, such as during a restart.
const NO_ANSWER: Duration = Duration::from_secs(5 * 60);
/// Finished jobs are deleted after this time.
const MEMORY: i64 = 30 * 86400;

enum Outcome {
    End(End, String),
    /// Not now: try again at this time.
    Later(i64, String),
}

pub fn start(app: &Arc<App>) {
    let lanes = std::iter::repeat_n("sync", app.config.sync_workers).chain(["download"]);
    for lane in lanes {
        let app = app.clone();
        thread::spawn(move || {
            while let Some((task, live)) = queue::next(&app, lane) {
                run(&app, &task, &live);
            }
        });
    }
}

fn run(app: &App, task: &Task, live: &Live) {
    let work = || if task.action == "sync" { sync_subtitle(app, task, live) } else { fetch_subtitle(app, task, live) };
    let result =
        catch_unwind(AssertUnwindSafe(work)).unwrap_or_else(|_| Err(anyhow!("an unexpected error stopped it")));
    let outcome = match result {
        // a shutdown cancels everything, and the tasks continue after the restart
        Err(e) if e.is::<Cancelled>() && app.queue.stopping() => Outcome::Later(0, "Interrupted by a restart".into()),
        Err(e) if e.is::<Cancelled>() => Outcome::End(End::Cancelled, "Cancelled".into()),
        Err(e) => {
            let why = format!("{e:#}");
            eprintln!("{} [{}]: {why}", task.label, task.language);
            Outcome::End(End::Failed, why)
        }
        Ok(outcome) => {
            if let Outcome::End(_, message) = &outcome {
                println!("{} [{}]: {message}", task.label, task.language);
            }
            outcome
        }
    };
    let save = || match &outcome {
        Outcome::End(end, message) => queue::finish(app, task, live, *end, message),
        Outcome::Later(at, why) => queue::put_off(app, task, *at, why),
    };
    // a task that is never marked as ended would block its video, so wait until a full disk has room again
    while let Err(e) = save() {
        eprintln!("could not save the result of a task, trying again: {e:#}");
        if !app.queue.rest(Duration::from_secs(30)) {
            return queue::release(app, task);
        }
    }
}

struct Row {
    path: PathBuf,
    video: PathBuf,
}

fn row(app: &App, task: &Task) -> Result<Row> {
    let id = task.subtitle.context("the task has no subtitle")?;
    let found = app.db.get().query_row("SELECT path, video FROM subtitles WHERE id = ?", [id], |r| {
        Ok(Row { path: r.get::<_, String>(0)?.into(), video: r.get::<_, String>(1)?.into() })
    });
    found.optional()?.context("the subtitle is no longer in the library")
}

// ---- syncing ----

fn sync_subtitle(app: &App, task: &Task, live: &Live) -> Result<Outcome> {
    let Row { path, video } = row(app, task)?;
    for (what, p) in [("subtitle", &path), ("video", &video)] {
        if !p.is_file() {
            let why = if p.parent().is_some_and(|d| d.is_dir()) {
                format!("The {what} is gone: {}", p.display())
            } else {
                format!("Can't find {}. Check the library's folders", p.display())
            };
            return Ok(Outcome::End(End::Failed, why));
        }
    }
    let stamp = files::stamp(&path)?;
    if path.extension().is_none_or(|e| !e.eq_ignore_ascii_case("srt")) {
        return skip(app, task, stamp, "Only .srt subtitles can be synced");
    }
    // the time in the queue doesn't count, so the task remembers since when its video has been changing
    let known = task.data["changing"].as_i64();
    let changing = still_changing(&video)?.map(|at| (at, known.unwrap_or_else(db::now)));
    let since = changing.map(|(_, since)| since);
    if since != known {
        let c = app.db.get();
        c.execute("UPDATE tasks SET data = json_set(data, '$.changing', ?) WHERE id = ?", [since, Some(task.id)])?;
    }
    if let Some((at, since)) = changing {
        return Ok(if db::now() - since > PATIENCE {
            Outcome::End(End::Skipped, "The video was still being written after 90 minutes".into())
        } else {
            Outcome::Later(at, "Waiting: the video is still being written".into())
        });
    }

    let bytes = fs::read(&path)?;
    let cues = srt::parse(&srt::decode(&bytes));
    if cues.is_empty() {
        return skip(app, task, stamp, "There are no subtitle lines in the file");
    }
    remember_video(app, &video)?;
    let tmp = tempfile::Builder::new().prefix("sync-").tempdir()?;
    let ctx = Ctx {
        tools: &app.config.tools,
        speech: app.config.speech.as_ref(),
        models: &app.folder("models"),
        cache: &app.folder("cache"),
        tmp: tmp.path(),
        asked: task.created,
        cancel: live.cancel.clone(),
        note: &|line| queue::note(app, task, live, line),
        progress: &|share| queue::progress(app, task, live, share),
    };
    let report = match sync::sync(&ctx, &video, &path, &cues) {
        Ok(report) => report,
        Err(e) if e.is::<Cancelled>() => return Err(e),
        Err(e) if e.is::<Skip>() => {
            let why = e.to_string();
            return skip(app, task, stamp, &format!("{}{}", why[..1].to_uppercase(), &why[1..]));
        }
        Err(mut e) => {
            if e.is::<NoModel>() {
                if let Some(at) = wait_for_model(app, task)? {
                    return Ok(Outcome::Later(at, format!("Waiting: {e:#}")));
                }
                e = anyhow!("{e:#}. To sync without it, set SPEECH_MODEL to off");
            }
            save(
                app,
                task,
                Some(stamp),
                &Entry { status: "failed", message: &format!("{e:#}"), ..Default::default() },
            )?;
            return Err(e);
        }
    };

    let status = match report.status {
        Status::Synced => "synced",
        Status::InSync => "in_sync",
        Status::StillOff => "still_off",
    };
    let message = match report.status {
        Status::Synced => format!("Synced, now {}", report.distance()),
        Status::InSync => format!("Already in sync, {}", report.distance()),
        Status::StillOff => format!("Still off by {:.2} s and nothing better was found, left as it is", report.error),
    };
    let mut entry = Entry {
        status,
        message: &message,
        method: report.method,
        // only a distance from the speech can be compared between subtitles
        error: report.reference_error.is_none().then_some(report.error),
        was: Some(report.was),
        report: Some(serde_json::to_string(&report)?),
        backup: None,
    };
    if let Some(new) = &report.cues {
        if files::stamp(&path)? != stamp {
            return Ok(Outcome::Later(db::now() + 5, "The subtitle changed during the sync, starting again".into()));
        }
        let new = srt::retime(&bytes, new).context("the new times don't fit the file")?;
        entry.backup = Some(files::back_up(&path, &app.folder("backups")).context("could not back up the subtitle")?);
        overwrite(app, task, &path, &new, &entry)?;
    } else {
        save(app, task, Some(stamp), &entry)?;
    }
    Ok(Outcome::End(End::Done, message))
}

fn skip(app: &App, task: &Task, stamp: Stamp, why: &str) -> Result<Outcome> {
    save(app, task, Some(stamp), &Entry { status: "skipped", message: why, ..Default::default() })?;
    Ok(Outcome::End(End::Skipped, why.to_owned()))
}

/// When a video that is being written can be looked at again.
fn still_changing(video: &Path) -> Result<Option<i64>> {
    let changed = |m: &fs::Metadata| -> i64 {
        #[cfg(unix)]
        let inode = std::os::unix::fs::MetadataExt::ctime(m);
        #[cfg(not(unix))]
        let inode = 0;
        let data = m.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok());
        data.map_or(0, |d| d.as_secs() as i64).max(inode)
    };
    let before = fs::metadata(video)?;
    let age = db::now() - changed(&before);
    if (0..SETTLED).contains(&age) {
        return Ok(Some(db::now() + SETTLED - age));
    }
    if age < 3600 {
        // network shares can report old times for a file that still grows
        thread::sleep(Duration::from_secs(3));
        if fs::metadata(video)?.len() != before.len() {
            return Ok(Some(db::now() + SETTLED));
        }
    }
    Ok(None)
}

/// When a sync that has no speech model can look for it again. After a day it is given up.
fn wait_for_model(app: &App, task: &Task) -> Result<Option<i64>> {
    let now = db::now();
    let since = task.data["no_model"].as_i64().unwrap_or(now);
    if now - since > MODEL_LIMIT {
        return Ok(None);
    }
    let c = app.db.get();
    c.execute("UPDATE tasks SET data = json_set(data, '$.no_model', ?) WHERE id = ?", [since, task.id])?;
    Ok(Some(now + (now - since).clamp(5 * 60, 3 * 3600)))
}

fn remember_video(app: &App, video: &Path) -> Result<()> {
    let key = sync::video_key(video, fs::metadata(video)?.len());
    app.db
        .get()
        .execute("INSERT OR REPLACE INTO cached_videos VALUES (?, ?)", [key, video.to_string_lossy().into_owned()])?;
    Ok(())
}

#[derive(Default)]
struct Entry<'a> {
    status: &'a str,
    message: &'a str,
    method: Option<&'a str>,
    error: Option<f64>,
    was: Option<f64>,
    report: Option<String>,
    backup: Option<String>,
}

/// Adds a result to a subtitle's history and makes it the current one.
fn save(app: &App, task: &Task, stamp: Option<Stamp>, e: &Entry) -> Result<()> {
    let mut c = app.db.get();
    let tx = c.transaction()?;
    add_result(&tx, task, e)?;
    make_current(&tx, task, stamp, e)?;
    tx.commit()?;
    Ok(())
}

fn add_result(c: &Connection, task: &Task, e: &Entry) -> Result<i64> {
    let now = db::now();
    c.execute(
        "INSERT INTO results (subtitle_id, at, status, seconds, message, report, backup) VALUES (?, ?, ?, ?, ?, ?, ?)",
        params![task.subtitle, now, e.status, now - task.started, e.message, e.report, e.backup],
    )?;
    Ok(c.last_insert_rowid())
}

fn make_current(c: &Connection, task: &Task, stamp: Option<Stamp>, e: &Entry) -> Result<()> {
    let (size, modified) = (stamp.map(|s| s.size as i64), stamp.map(|s| s.modified));
    c.execute(
        "UPDATE subtitles SET status = ?, method = ?, error = ?, was = ?, synced = ?, size = ?, modified = ? WHERE id = ?",
        params![e.status, e.method, e.error, e.was, db::now(), size, modified, task.subtitle],
    )?;
    Ok(())
}

/// Writes a synced subtitle. The result comes first, as it knows the backup: whatever happens then, there is a way back.
fn overwrite(app: &App, task: &Task, path: &Path, new: &[u8], e: &Entry) -> Result<()> {
    let result = app.db.durably(|c| add_result(c, task, e))?;
    if let Err(e) = files::replace(path, new) {
        app.db.get().execute("DELETE FROM results WHERE id = ?", [result])?;
        return Err(anyhow::Error::from(e).context("could not write the subtitle"));
    }
    make_current(&app.db.get(), task, Some(files::stamp(path)?), e)
}

/// Puts back the subtitle that a sync or a new download replaced.
pub fn restore(app: &App, result: i64) -> Result<()> {
    let (id, path, backup): (i64, String, Option<String>) = app
        .db
        .get()
        .query_row(
            "SELECT s.id, s.path, r.backup FROM results r JOIN subtitles s ON s.id = r.subtitle_id WHERE r.id = ?",
            [result],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?
        .context("this result is gone")?;
    let folder = app.folder("backups");
    let old = fs::read(folder.join(backup.context("there is no backup for this result")?))
        .context("the backup has been cleaned up")?;
    let path = PathBuf::from(path);
    let current = if path.is_file() { Some(files::back_up(&path, &folder)?) } else { None };
    files::replace(&path, &old).context("could not write the subtitle")?;
    let stamp = files::stamp(&path)?;
    let now = db::now();
    let mut c = app.db.get();
    let tx = c.transaction()?;
    tx.execute(
        "INSERT INTO results (subtitle_id, at, status, message, backup) VALUES (?, ?, 'restored', 'An earlier version was put back', ?)",
        params![id, now, current],
    )?;
    tx.execute(
        "UPDATE subtitles SET status = 'restored', method = NULL, error = NULL, was = NULL, synced = ?, size = ?, modified = ?, listed = 1
         WHERE id = ?",
        params![now, stamp.size as i64, stamp.modified, id],
    )?;
    tx.commit()?;
    drop(c);
    app.emit("task", json!({ "subtitle": id }));
    Ok(())
}

// ---- fetching ----

/// The subtitle that a replacement is about. It stays where it is until there is another one.
struct Old {
    path: PathBuf,
    /// None if the file was missing already.
    kept: Option<Kept>,
    /// An earlier try was cut off, so another subtitle may have arrived by now.
    resumed: bool,
    /// The files around it. One of them may be synced meanwhile, which doesn't make it a new download.
    around: HashSet<PathBuf>,
}

impl Old {
    /// Backs the file up. What it takes to put it back is saved before Bazarr touches anything, so that even a crash
    /// can't lose it.
    fn of(app: &App, task: &Task) -> Result<Self> {
        let path = row(app, task)?.path;
        let folder = app.folder("backups");
        let files = path.parent().and_then(|dir| fs::read_dir(dir).ok());
        let around = files.into_iter().flatten().flatten().map(|e| e.path()).collect();
        if let Some(kept) = kept_in(&task.data) {
            kept.put_back(&path, &folder).context("could not put the old subtitle back")?;
            return Ok(Old { path, kept: Some(kept), resumed: true, around });
        }
        if !path.is_file() {
            return Ok(Old { path, kept: None, resumed: false, around });
        }
        let kept = Kept::of(&path, &folder).context("could not back up the subtitle")?;
        let data = serde_json::to_string(&kept)?;
        app.db.durably(|c| {
            Ok(c.execute("UPDATE tasks SET data = json_patch(data, ?) WHERE id = ?", params![data, task.id])?)
        })?;
        Ok(Old { path, kept: Some(kept), resumed: false, around })
    }

    /// Whether the file is another one by now. A new date alone doesn't count: the old file may have been put back.
    fn changed(&self, folder: &Path) -> bool {
        let (Some(kept), Ok(now)) = (&self.kept, files::stamp(&self.path)) else { return self.path.is_file() };
        now != kept.stamp && now.size > 0 && fs::read(&self.path).ok() != fs::read(folder.join(&kept.backup)).ok()
    }
}

fn kept_in(data: &Value) -> Option<Kept> {
    serde_json::from_value(data.clone()).ok()
}

/// Once a replacement has ended with a file in place, its old file must not come back by itself any more.
fn forget_kept(app: &App, task: i64) -> Result<()> {
    app.db.get().execute(
        "UPDATE tasks SET data = json_remove(data, '$.backup', '$.size', '$.modified', '$.mode', '$.apart') WHERE id = ?",
        [task],
    )?;
    Ok(())
}

/// Puts back every subtitle that a replacement has left missing, such as after a crash.
pub fn put_back_missing(app: &App) -> Result<()> {
    let kept: Vec<(i64, bool, PathBuf, Kept)> = {
        let c = app.db.get();
        let mut q = c.prepare(
            "SELECT t.id, t.state IN ('queued', 'running'), s.path, t.data FROM tasks t JOIN subtitles s ON s.id = t.subtitle_id
             WHERE t.action = 'replace' AND json_extract(t.data, '$.backup') IS NOT NULL",
        )?;
        let rows = q.query_map([], |r| {
            Ok((r.get(0)?, r.get(1)?, PathBuf::from(r.get::<_, String>(2)?), r.get::<_, String>(3)?))
        })?;
        rows.filter_map(|r| {
            r.map(|(id, open, path, data)| Some((id, open, path, kept_in(&serde_json::from_str(&data).ok()?)?)))
                .transpose()
        })
        .collect::<Result<_, _>>()?
    };
    for (id, open, path, kept) in kept {
        if app.queue.live(id).is_some() {
            continue;
        }
        match kept.put_back(&path, &app.folder("backups")) {
            Ok(back) => {
                if back {
                    println!("put {} back, its replacement was cut off", path.display());
                }
                if !open {
                    forget_kept(app, id)?;
                }
            }
            Err(e) => eprintln!("could not put {} back, trying again later: {e}", path.display()),
        }
    }
    Ok(())
}

/// Deletes the temporary files that a crash has left behind: in our own folders, and next to the subtitles that were being
/// synced. Has to run before anything else gets to work.
pub fn remove_leftovers(app: &App) -> Result<()> {
    let mut folders: HashSet<PathBuf> = ["backups", "cache", "models"].iter().map(|name| app.folder(name)).collect();
    {
        let c = app.db.get();
        let mut q =
            c.prepare("SELECT s.path FROM tasks t JOIN subtitles s ON s.id = t.subtitle_id WHERE t.state = 'running'")?;
        for path in q.query_map([], |r| r.get::<_, String>(0))? {
            let path = PathBuf::from(path?);
            // a link is written where it points to
            let written = [fs::canonicalize(&path).unwrap_or_default(), path];
            folders.extend(written.iter().filter_map(|p| Some(p.parent()?.to_owned())));
        }
    }
    folders.iter().for_each(|folder| files::remove_leftovers(folder));
    Ok(())
}

/// Makes a call that older versions of Bazarr only answer once their search is over. `meanwhile` runs in the meantime
/// and tells whether a cancelled task may stop waiting.
fn ask(
    live: &Live,
    call: impl FnOnce() -> Result<()> + Send + 'static,
    mut meanwhile: impl FnMut() -> bool,
) -> Result<()> {
    let call = thread::spawn(call);
    loop {
        let answered = call.is_finished();
        let free = meanwhile();
        if answered {
            return call.join().unwrap_or_else(|_| Err(anyhow!("an unexpected error stopped it")));
        }
        if free && live.cancel.load(Relaxed) {
            return Err(Cancelled.into());
        }
        thread::sleep(Duration::from_millis(if free { 100 } else { 10 }));
    }
}

/// A search for one subtitle in Bazarr.
struct Search<'a> {
    app: &'a App,
    task: &'a Task,
    live: &'a Live,
    library: &'a Library,
    item: Item,
    old: Option<&'a Old>,
    apart: OnceCell<bool>,
}

impl Search<'_> {
    fn note(&self, line: &str) {
        queue::note(self.app, self.task, self.live, line.to_owned());
    }

    /// Bans the current subtitle, which makes Bazarr delete its file and look for another one. The file is put back the
    /// moment it is gone. False if it is banned already, or Bazarr doesn't know where it came from.
    fn ban(&self) -> Result<bool> {
        let Some(Old { path, kept: Some(kept), .. }) = self.old else { return Ok(false) };
        let (l, item) = (self.library.clone(), self.item);
        let remote = l.to_remote(&path.to_string_lossy());
        // The newest download is the current file. When that is banned already, as after a restart, an older one has
        // nothing to do with it.
        let known = Bazarr::of(&l).history(item)?.into_iter().find_map(|h| {
            let same = h.subtitles_path.as_deref() == Some(&remote);
            same.then_some(h.provider.zip(h.subs_id).zip(Some(h.blacklisted))).flatten()
        });
        let Some(((provider, id), false)) = known else { return Ok(false) };
        files::check_folder(path)
            .context("nothing was changed, as the old subtitle couldn't be put back in its folder")?;
        self.note(&format!("Banning the current subtitle from {provider} and looking for another one"));
        let language = self.task.language.clone();
        let folder = self.app.folder("backups");
        let mut gone = false;
        let answer = ask(
            self.live,
            move || Bazarr::of(&l).blacklist(item, &provider, &id, &language, &remote),
            || {
                gone = gone
                    || kept.put_back(path, &folder).unwrap_or(false)
                    || files::stamp(path).is_ok_and(|s| s != kept.stamp);
                gone
            },
        );
        match answer {
            // the file was deleted, so the search is on, even if the answer got lost
            Err(e) if gone && !e.is::<Cancelled>() => self.note(&format!("Bazarr didn't confirm that: {e:#}")),
            answer => answer?,
        }
        Ok(true)
    }

    /// Asks for the best subtitle that isn't banned. Bazarr does this whether there is a file or not.
    fn direct(&self) -> Result<()> {
        let (l, item, language) = (self.library.clone(), self.item, self.task.language.clone());
        let (hi, forced) = (self.task.data["hi"] == true, self.task.data["forced"] == true);
        ask(self.live, move || Bazarr::of(&l).search(item, &language, hi, forced), || true)
    }

    /// Whether Bazarr wants this language both ways, with and without the extras for the hearing impaired, and the other
    /// one is missing. A file of that kind is then no answer to this search. Has to be known before the ban, and is kept
    /// for a restart.
    fn apart(&self) -> Result<bool> {
        if self.old.is_none() {
            return Ok(false);
        }
        if let Some(known) = self.apart.get().copied().or_else(|| self.task.data["apart"].as_bool()) {
            return Ok(known);
        }
        let b = Bazarr::of(self.library);
        let missing: Vec<Language> = match self.item {
            Item::Series { episode, .. } => b.episode(episode)?.into_iter().flat_map(|e| e.missing).collect(),
            Item::Movies { movie } => b.movies(Some(movie))?.into_iter().flat_map(|m| m.missing).collect(),
        };
        let (hi, forced) = (self.task.data["hi"] == true, self.task.data["forced"] == true);
        let apart = missing.iter().any(|m| m.code2 == self.task.language && m.forced == forced && m.hi != hi);
        self.app.db.get().execute(
            "UPDATE tasks SET data = json_set(data, '$.apart', json(?)) WHERE id = ?",
            params![apart.to_string(), self.task.id],
        )?;
        Ok(*self.apart.get_or_init(|| apart))
    }

    /// The file of a subtitle that has arrived since the task began.
    fn arrived(&self) -> Result<Option<PathBuf>> {
        let since = self.task.started * 1000 - 2000;
        let (hi, forced, apart) = (self.task.data["hi"] == true, self.task.data["forced"] == true, self.apart()?);
        let folder = self.app.folder("backups");
        let mut new: Vec<(i64, PathBuf)> = catalog::reload(self.app, self.library, self.item)?
            .into_iter()
            .filter(|(language, flag, _)| *language == self.task.language && (*flag == "forced") == forced)
            .filter(|(_, flag, _)| !apart || (*flag == "hi") == hi)
            .map(|(.., path)| PathBuf::from(path))
            .filter(|path| self.old.is_none_or(|old| old.path != *path && !old.around.contains(path)))
            .filter_map(|p| Some((files::stamp(&p).ok()?.modified, p)))
            .filter(|(modified, _)| *modified >= since)
            .collect();
        if let Some(old) = self.old.filter(|old| old.changed(&folder)) {
            new.push((files::stamp(&old.path)?.modified, old.path.clone()));
        }
        new.sort();
        Ok(new.pop().map(|(_, path)| path))
    }

    /// The file that has arrived, and whether Bazarr is still at work.
    fn look(&self) -> Result<(Option<PathBuf>, bool)> {
        let found = self.arrived()?;
        let busy = found.is_none() && Bazarr::of(self.library).busy()?;
        Ok((found, busy))
    }

    /// Waits until a subtitle arrives. None if Bazarr's queue stays empty without one.
    fn wait(&self) -> Result<Option<PathBuf>> {
        let mut quiet = 0;
        let mut silent: Option<Instant> = None;
        while db::now() - self.task.started < SEARCH_LIMIT {
            for _ in 0..20 {
                if self.live.cancel.load(Relaxed) {
                    return Err(Cancelled.into());
                }
                thread::sleep(Duration::from_millis(200));
            }
            let (found, busy) = match (self.look(), silent) {
                (Ok(seen), _) => seen,
                (Err(e), Some(since)) if since.elapsed() > NO_ANSWER => return Err(e),
                // the search goes on without an answer
                (Err(e), since) => {
                    if since.is_none() {
                        self.note(&format!("Asking again soon: {e:#}"));
                    }
                    silent = since.or_else(|| Some(Instant::now()));
                    continue;
                }
            };
            silent = None;
            if found.is_some() {
                return Ok(found);
            }
            // Bazarr shows a search in its queue a moment after it was asked
            quiet = if busy { 0 } else { quiet + 1 };
            if quiet == 3 {
                return Ok(None);
            }
        }
        bail!("Bazarr was still busy after 20 minutes")
    }

    fn run(&self) -> Result<Option<PathBuf>> {
        self.apart()?;
        if self.old.is_some_and(|old| old.resumed)
            && let Some(path) = self.arrived()?
        {
            return Ok(Some(path));
        }
        if self.ban()? {
            if let Some(path) = self.wait()? {
                return Ok(Some(path));
            }
            // newer versions notice that the file is back and don't search
            self.note("Asking Bazarr once more, now directly");
        } else {
            self.note("Asking Bazarr for the best subtitle");
        }
        self.direct()?;
        self.wait()
    }

    /// Leaves the old file as the current one after nothing else was found.
    fn keep(&self, old: &Old, stopping: bool) -> Result<()> {
        let Some(kept) = &old.kept else { return Ok(()) };
        kept.put_back(&old.path, &self.app.folder("backups")).context("could not put the old subtitle back")?;
        if stopping {
            return Ok(());
        }
        let listed = |found: Vec<(String, &str, String)>| found.iter().any(|(.., p)| Path::new(p) == old.path);
        let told = catalog::reload(self.app, self.library, self.item)
            .map(listed)
            .and_then(|known| if known { Ok(()) } else { Bazarr::of(self.library).rescan(self.item) });
        if let Err(e) = told {
            self.note(&format!("Bazarr doesn't know yet that the file is back: {e:#}"));
        }
        self.app.db.get().execute("UPDATE subtitles SET listed = 1 WHERE id = ?", [self.task.subtitle])?;
        forget_kept(self.app, self.task.id)
    }

    /// Removes the old file after its replacement got another name. Its backup stays.
    fn retire(&self, old: &Old) -> Result<()> {
        if old.path.exists() {
            fs::remove_file(&old.path).context("could not remove the old subtitle")?;
        }
        self.app.db.get().execute("UPDATE subtitles SET listed = 0 WHERE id = ?", [self.task.subtitle])?;
        if let Err(e) = Bazarr::of(self.library).rescan(self.item) {
            self.note(&format!("Bazarr doesn't know yet that the old file is gone: {e:#}"));
        }
        Ok(())
    }
}

/// Gets another subtitle from Bazarr in place of one, or a missing one.
fn fetch_subtitle(app: &App, task: &Task, live: &Live) -> Result<Outcome> {
    let l = library::get(&app.db, task.library)?.context("the library is gone")?;
    let item: Item = serde_json::from_value(task.data["item"].clone()).context("the task is incomplete")?;
    let old = if task.action == "replace" { Some(Old::of(app, task)?) } else { None };
    let search = Search { app, task, live, library: &l, item, old: old.as_ref(), apart: OnceCell::new() };

    let mut found = search.run();
    let stopping = app.queue.stopping();
    if found.as_ref().is_err_and(|e| e.is::<Cancelled>())
        && !stopping
        && let Ok(Some(path)) = search.arrived()
    {
        // too late to cancel: the new one is there, so it gets synced as well
        found = Ok(Some(path));
    }
    if let (Some(old), Ok(None) | Err(_)) = (&old, &found) {
        search.keep(old, stopping)?;
    }
    let path = match found {
        Ok(Some(path)) => path,
        Ok(None) if old.is_some() => {
            return Ok(Outcome::End(End::Skipped, "Bazarr found no other subtitle, the old one was kept".into()));
        }
        Ok(None) => return Ok(Outcome::End(End::Skipped, "Bazarr found no subtitle".into())),
        Err(e) if e.is::<Cancelled>() => return Err(e),
        Err(e) if old.is_some() => return Err(e.context("could not get another subtitle, the old one was kept")),
        Err(e) => return Err(e.context("could not get a subtitle")),
    };
    let backup = old.as_ref().and_then(|old| old.kept.as_ref()).map(|kept| &kept.backup);
    let before = backup.and_then(|b| fs::read(app.folder("backups").join(b)).ok()).map(|b| texts(&b));
    if fs::read(&path).is_ok_and(|new| before.is_some_and(|old| old == texts(&new))) {
        search.note("It has the same text as before");
    }
    if let Some(old) = old.as_ref().filter(|old| old.path != path) {
        search.retire(old)?;
    }

    let id = {
        let c = app.db.get();
        let video = match &old {
            Some(_) => row_video(&c, task)?,
            None => task.video.clone(),
        };
        let id = catalog::subtitle_id(&c, &l, &video, &path.to_string_lossy())?;
        if let Some(name) = backup {
            c.execute(
                "INSERT INTO results (subtitle_id, at, status, message, backup) VALUES (?, ?, 'replaced', 'Bazarr downloaded another subtitle', ?)",
                params![id, db::now(), name],
            )?;
        }
        // Bazarr's own message about the new file usually comes first
        let coming: bool = c.query_row(
            "SELECT EXISTS (SELECT 1 FROM tasks WHERE subtitle_id = ? AND action = 'sync' AND created >= ?)",
            params![id, task.started],
            |r| r.get(0),
        )?;
        if !coming {
            queue::add_task(&c, task.job, 1, sync_task(id, video, &task.label, &task.language))?;
        }
        id
    };
    forget_kept(app, task.id)?;
    app.queue.wake();
    app.emit("task", json!({ "subtitle": id, "job": task.job }));
    Ok(Outcome::End(End::Done, "Bazarr downloaded a new subtitle".into()))
}

fn row_video(c: &Connection, task: &Task) -> Result<String> {
    Ok(c.query_row("SELECT video FROM subtitles WHERE id = ?", [task.subtitle], |r| r.get(0))?)
}

fn texts(bytes: &[u8]) -> Vec<String> {
    srt::parse(&srt::decode(bytes)).into_iter().map(|c| c.text).collect()
}

pub fn sync_task(subtitle: i64, video: String, label: &str, language: &str) -> NewTask {
    NewTask {
        subtitle: Some(subtitle),
        action: "sync",
        video,
        label: label.to_owned(),
        language: language.to_owned(),
        data: json!({}),
    }
}

/// Queues a subtitle that Bazarr has just downloaded.
pub fn queue_download(app: &App, l: &Library, video: &str, path: &str, source: &str) -> Result<Option<i64>> {
    let (id, title, detail, language) = {
        let c = app.db.get();
        let id = catalog::subtitle_id(&c, l, video, path)?;
        c.query_row(
            "SELECT s.name, s.season, s.episode, s.language, t.title FROM subtitles s
             LEFT JOIN titles t ON t.library_id = s.library_id AND t.kind = s.kind AND t.id = s.title_id WHERE s.id = ?",
            [id],
            |r| {
                let (name, title): (String, Option<String>) = (r.get(0)?, r.get(4)?);
                let number = number(r.get(1)?, r.get(2)?);
                Ok((id, title.unwrap_or_else(|| name.clone()), number, r.get::<_, String>(3)?))
            },
        )?
    };
    let label = if detail.is_empty() { title.clone() } else { format!("{title} {detail}") };
    let job = queue::NewJob { library: l.id, action: "sync", source, label: &title, detail: &detail };
    queue::add_job(app, job, vec![sync_task(id, video.to_owned(), &label, &language)])
}

pub fn number(season: Option<i64>, episode: Option<i64>) -> String {
    match (season, episode) {
        (Some(s), Some(e)) => format!("S{s:02}E{e:02}"),
        _ => String::new(),
    }
}

// ---- housekeeping ----

/// Looks through Bazarr's latest downloads for any it didn't tell us about, such as while this container was off.
pub fn catch_up(app: &App) -> Result<()> {
    for l in library::all(&app.db)? {
        if let Err(e) = catch_up_library(app, &l) {
            eprintln!("{}: could not check for missed downloads: {e:#}", l.name);
        }
    }
    Ok(())
}

fn catch_up_library(app: &App, l: &Library) -> Result<()> {
    let b = Bazarr::of(l);
    for what in ["episodes", "movies"] {
        for h in b.recent(what, 50)? {
            // 1 to 3 are downloads: automatic, by hand, upgrades
            let (1..=3, Some(remote)) = (h.action, &h.subtitles_path) else { continue };
            let Some(path) = l.to_local(remote).filter(|p| p.ends_with(".srt")) else { continue };
            let Ok(stamp) = files::stamp(Path::new(&path)) else { continue };
            // files from before the library was added are the user's to sync, what was done about old ones is forgotten,
            // and for new ones Bazarr's own message may still come
            let now = db::now();
            if stamp.modified < l.added.max(now - MEMORY) * 1000
                || stamp.modified > (now - 300) * 1000
                || is_known(app, l, &path, stamp)?
            {
                continue;
            }
            let item = match (h.series, h.episode, h.movie) {
                (Some(series), Some(episode), _) => Item::Series { series, episode },
                (.., Some(movie)) => Item::Movies { movie },
                _ => continue,
            };
            catalog::reload(app, l, item)?;
            let video: Option<String> = app
                .db
                .get()
                .query_row("SELECT video FROM subtitles WHERE library_id = ? AND path = ?", params![l.id, path], |r| {
                    r.get(0)
                })
                .optional()?;
            if let Some(video) = video {
                queue_download(app, l, &video, &path, "catch-up")?;
            }
        }
    }
    Ok(())
}

/// True when this version of the file has a result already or is about to get one. A sync that was cancelled or failed
/// counts as well, or it would come back again and again.
fn is_known(app: &App, l: &Library, path: &str, stamp: Stamp) -> Result<bool> {
    Ok(app.db.get().query_row(
        "SELECT EXISTS (SELECT 1 FROM subtitles s WHERE s.library_id = ?1 AND s.path = ?2 AND (
             (s.size = ?3 AND s.modified = ?4)
             OR EXISTS (SELECT 1 FROM tasks WHERE subtitle_id = s.id
                 AND (state IN ('queued', 'running') OR (action = 'sync' AND created >= ?4 / 1000)))))",
        params![l.id, path, stamp.size as i64, stamp.modified],
        |r| r.get(0),
    )?)
}

/// Deletes what isn't needed any more: old backups and jobs, and cached transcripts of videos that are gone.
pub fn clean_up(app: &App) -> Result<()> {
    let day = 86400;
    let too_old = |path: &Path, days: u64| {
        let age = fs::metadata(path).and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok());
        age.is_some_and(|a| a.as_secs() > days * day as u64)
    };
    // one that can't be deleted is no reason to keep all the others
    let delete = |path: &Path| match fs::remove_file(path) {
        Err(e) if e.kind() != ErrorKind::NotFound => {
            eprintln!("could not delete {}: {e}", path.display());
            false
        }
        _ => true,
    };
    let needed: HashSet<String> = {
        let c = app.db.get();
        let mut q = c.prepare(
            "SELECT json_extract(data, '$.backup') FROM tasks WHERE action = 'replace' AND json_extract(data, '$.backup') IS NOT NULL",
        )?;
        q.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?
    };
    for entry in fs::read_dir(app.folder("backups")).into_iter().flatten().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !needed.contains(&name) && too_old(&entry.path(), app.config.backup_days) && delete(&entry.path()) {
            app.db.get().execute("UPDATE results SET backup = NULL WHERE backup = ?", [name])?;
        }
    }
    app.db.get().execute("DELETE FROM jobs WHERE finished < ?", [db::now() - MEMORY])?;

    let videos: Vec<(String, PathBuf)> = {
        let c = app.db.get();
        let mut q = c.prepare("SELECT key, path FROM cached_videos")?;
        q.query_map([], |r| Ok((r.get(0)?, r.get::<_, String>(1)?.into())))?.collect::<Result<_, _>>()?
    };
    // a share that isn't mounted right now must not cost all its transcripts
    let mounted = |video: &Path| {
        let top: PathBuf = video.components().take(3).collect();
        fs::read_dir(top).is_ok_and(|mut d| d.next().is_some())
    };
    let gone: Vec<&str> = videos
        .iter()
        .filter(|(key, video)| match fs::metadata(video) {
            Ok(m) => sync::video_key(video, m.len()) != *key,
            Err(_) => mounted(video),
        })
        .map(|(key, _)| key.as_str())
        .collect();
    for entry in fs::read_dir(app.folder("cache")).into_iter().flatten().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let key = name.split('.').next().unwrap_or_default();
        if gone.contains(&key) && too_old(&entry.path(), 7) {
            delete(&entry.path());
        }
    }
    let c = app.db.get();
    let kinds = ["words", "speech", "default.words", "default.speech", "track.srt"];
    for key in gone {
        if !kinds.iter().any(|k| app.folder("cache").join(format!("{key}.{k}")).exists()) {
            c.execute("DELETE FROM cached_videos WHERE key = ?", [key])?;
        }
    }
    Ok(())
}
