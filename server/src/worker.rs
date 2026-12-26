//! The threads that do the work: syncing subtitles and fetching other ones from Bazarr.

use crate::{
    app::App,
    bazarr::{Bazarr, Download, Item},
    catalog, db,
    engine::{
        run::{Cancelled, Ctx},
        sync::{self, Skip, Status},
    },
    files::{self, Stamp},
    library::{self, Library},
    queue::{self, End, Live, NewTask, Task},
    srt,
};
use anyhow::{Context, Result, anyhow, bail};
use rusqlite::{OptionalExtension, params};
use serde_json::json;
use std::{
    fs,
    panic::{AssertUnwindSafe, catch_unwind},
    path::{Path, PathBuf},
    sync::{Arc, atomic::Ordering::Relaxed},
    thread,
    time::Duration,
};

/// A video is left alone until it hasn't changed for this long (seconds).
const SETTLED: i64 = 60;
/// Copying a large file can take an hour. After this the subtitle is left as it is.
const PATIENCE: i64 = 90 * 60;
/// How long Bazarr gets to come up with another subtitle.
const SEARCH_LIMIT: i64 = 20 * 60;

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
    let done = match result {
        // a shutdown cancels everything, and the tasks continue after the restart
        Err(e) if e.is::<Cancelled>() && app.queue.stopping() => {
            queue::put_off(app, task, 0, "Interrupted by a restart")
        }
        Err(e) if e.is::<Cancelled>() => queue::finish(app, task, live, End::Cancelled, "Cancelled"),
        Err(e) => {
            let why = format!("{e:#}");
            eprintln!("{} [{}]: {why}", task.label, task.language);
            queue::finish(app, task, live, End::Failed, &why)
        }
        Ok(Outcome::End(end, message)) => {
            println!("{} [{}]: {message}", task.label, task.language);
            queue::finish(app, task, live, end, &message)
        }
        Ok(Outcome::Later(at, why)) => queue::put_off(app, task, at, &why),
    };
    if let Err(e) = done {
        eprintln!("could not save the result of a task: {e:#}");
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
    if let Some(at) = still_changing(&video)? {
        return Ok(if db::now() - task.created > PATIENCE {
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
        Err(e) => {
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
    let mut entry = Entry { status, message: &message, ..Default::default() };
    let mut stamp = stamp;
    if let Some(new) = &report.cues {
        if files::stamp(&path)? != stamp {
            return Ok(Outcome::Later(db::now() + 5, "The subtitle changed during the sync, starting again".into()));
        }
        entry.backup = Some(files::back_up(&path, &app.folder("backups")).context("could not back up the subtitle")?);
        files::replace(&path, srt::render(new).as_bytes()).context("could not write the subtitle")?;
        stamp = files::stamp(&path)?;
    }
    entry.method = report.method;
    // only a distance from the speech can be compared between subtitles
    entry.error = report.reference_error.is_none().then_some(report.error);
    entry.was = Some(report.was);
    entry.report = Some(serde_json::to_string(&report)?);
    save(app, task, Some(stamp), &entry)?;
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
    let Some(id) = task.subtitle else { return Ok(()) };
    let now = db::now();
    let mut c = app.db.get();
    let tx = c.transaction()?;
    tx.execute(
        "INSERT INTO results (subtitle_id, at, status, seconds, message, report, backup) VALUES (?, ?, ?, ?, ?, ?, ?)",
        params![id, now, e.status, now - task.started, e.message, e.report, e.backup],
    )?;
    tx.execute(
        "UPDATE subtitles SET status = ?, method = ?, error = ?, was = ?, synced = ?, size = ?, modified = ? WHERE id = ?",
        params![e.status, e.method, e.error, e.was, now, stamp.map(|s| s.size as i64), stamp.map(|s| s.modified), id],
    )?;
    tx.commit()?;
    Ok(())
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

/// Gets another subtitle from Bazarr in place of one, or a missing one. The old file is put back if none turns up.
fn fetch_subtitle(app: &App, task: &Task, live: &Live) -> Result<Outcome> {
    let l = library::get(&app.db, task.library)?.context("the library is gone")?;
    let b = Bazarr::of(&l);
    let item: Item = serde_json::from_value(task.data["item"].clone()).context("the task is incomplete")?;
    let (hi, forced) = (task.data["hi"] == true, task.data["forced"] == true);
    let note = |line: &str| queue::note(app, task, live, line.to_owned());
    let old = if task.action == "replace" { Some(row(app, task)?.path) } else { None };
    let folder = app.folder("backups");

    // the name of the backup is saved before Bazarr touches anything, so a restart can still put the file back
    let mut backup = task.data["backup"].as_str().map(str::to_owned);
    if let (Some(path), None) = (&old, &backup)
        && path.is_file()
    {
        let name = files::back_up(path, &folder).context("could not back up the subtitle")?;
        let mut data = task.data.clone();
        data["backup"] = name.as_str().into();
        app.db.get().execute("UPDATE tasks SET data = ? WHERE id = ?", params![data.to_string(), task.id])?;
        backup = Some(name);
    }
    let before = backup.as_ref().and_then(|b| fs::read(folder.join(b)).ok()).map(|b| texts(&b));

    let since = task.started * 1000 - 2000;
    let found = (|| -> Result<Option<PathBuf>> {
        let known = match &old {
            Some(path) => {
                let remote = l.to_remote(&path.to_string_lossy());
                b.history(item)?.into_iter().find(|h| {
                    h.subtitles_path.as_deref() == Some(&remote)
                        && h.provider.is_some()
                        && h.subs_id.is_some()
                        && !h.blacklisted
                })
            }
            None => None,
        };
        match (&old, known) {
            (Some(path), Some(Download { provider: Some(provider), subs_id: Some(subs_id), .. })) => {
                note(&format!("Banning the current subtitle from {provider} and looking for another one"));
                b.blacklist(item, &provider, &subs_id, &task.language, &l.to_remote(&path.to_string_lossy()))?;
            }
            _ => {
                note("Asking Bazarr for the best subtitle");
                b.search(item, &task.language, hi, forced)?;
            }
        }
        let mut quiet = 0;
        while db::now() - task.started < SEARCH_LIMIT {
            for _ in 0..20 {
                if live.cancel.load(Relaxed) {
                    return Err(Cancelled.into());
                }
                thread::sleep(Duration::from_millis(200));
            }
            let mut new: Vec<(i64, PathBuf)> = catalog::reload(app, &l, item)?
                .into_iter()
                .filter(|(language, ..)| *language == task.language)
                .map(|(.., path)| PathBuf::from(path))
                .chain(old.clone())
                .filter_map(|p| Some((files::stamp(&p).ok()?.modified, p)))
                .filter(|(modified, _)| *modified >= since)
                .collect();
            new.sort();
            if let Some((_, path)) = new.pop() {
                return Ok(Some(path));
            }
            // Bazarr shows a search in its queue a moment after it was asked
            quiet = if b.busy()? { 0 } else { quiet + 1 };
            if quiet == 3 {
                return Ok(None);
            }
        }
        bail!("Bazarr was still busy after 20 minutes")
    })();

    let mut put_back = "";
    if let (Some(path), Some(name)) = (&old, &backup)
        && !path.exists()
        && !matches!(&found, Ok(Some(_)))
    {
        files::replace(path, &fs::read(folder.join(name))?).context("could not put the old subtitle back")?;
        put_back = ", the old one was put back";
        if let Err(e) = b.rescan(item) {
            note(&format!("Bazarr doesn't know yet that the file is back: {e:#}"));
        }
    }
    let path = match found {
        Ok(Some(path)) => path,
        Ok(None) if old.is_some() => {
            return Ok(Outcome::End(End::Skipped, format!("Bazarr found no other subtitle{put_back}")));
        }
        Ok(None) => return Ok(Outcome::End(End::Skipped, "Bazarr found no subtitle".into())),
        Err(e) if e.is::<Cancelled>() => return Err(e),
        Err(e) => return Err(e.context(format!("could not get another subtitle{put_back}"))),
    };
    if fs::read(&path).is_ok_and(|new| before.as_ref().is_some_and(|old| *old == texts(&new))) {
        note("It has the same text as before");
    }

    let id = {
        let c = app.db.get();
        let video = match &old {
            Some(_) => row_video(&c, task)?,
            None => task.video.clone(),
        };
        let id = catalog::subtitle_id(&c, &l, &video, &path.to_string_lossy())?;
        if let Some(name) = &backup {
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
    app.queue.wake();
    app.emit("task", json!({ "subtitle": id, "job": task.job }));
    Ok(Outcome::End(End::Done, "Bazarr downloaded a new subtitle".into()))
}

fn row_video(c: &rusqlite::Connection, task: &Task) -> Result<String> {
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
            // files from before the library was added are the user's to sync, and Bazarr's own message may still come
            if stamp.modified < l.added * 1000
                || stamp.modified > (db::now() - 300) * 1000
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

/// True when this version of the file has a result already, or is about to get one.
fn is_known(app: &App, l: &Library, path: &str, stamp: Stamp) -> Result<bool> {
    Ok(app.db.get().query_row(
        "SELECT EXISTS (SELECT 1 FROM subtitles s WHERE s.library_id = ?1 AND s.path = ?2 AND (
             (s.size = ?3 AND s.modified = ?4)
             OR EXISTS (SELECT 1 FROM tasks WHERE subtitle_id = s.id AND state IN ('queued', 'running'))))",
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
    for entry in fs::read_dir(app.folder("backups")).into_iter().flatten().flatten() {
        if too_old(&entry.path(), app.config.backup_days) {
            fs::remove_file(entry.path())?;
            let name = entry.file_name().to_string_lossy().into_owned();
            app.db.get().execute("UPDATE results SET backup = NULL WHERE backup = ?", [name])?;
        }
    }
    app.db.get().execute("DELETE FROM jobs WHERE finished < ?", [db::now() - 30 * day])?;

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
            fs::remove_file(entry.path())?;
        }
    }
    let c = app.db.get();
    for key in gone {
        if !["words", "speech", "track.srt"].iter().any(|k| app.folder("cache").join(format!("{key}.{k}")).exists()) {
            c.execute("DELETE FROM cached_videos WHERE key = ?", [key])?;
        }
    }
    Ok(())
}
