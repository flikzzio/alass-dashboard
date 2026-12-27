//! Jobs, batches and what a crash leaves behind, with a real database but without any media.

use alass_dashboard::{
    api,
    app::App,
    auth,
    bazarr::Item,
    catalog,
    config::{Config, Tools},
    files::Kept,
    library,
    queue::{self, Added, End, NewJob, NewTask, Scope},
    worker,
};
use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicI64, AtomicU64, AtomicUsize, Ordering::Relaxed},
    },
    thread,
    time::{Duration, Instant, SystemTime},
};

struct Place {
    app: Arc<App>,
    dir: tempfile::TempDir,
}

impl Place {
    /// Two libraries with four subtitles each: 1 to 4 and 5 to 8.
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let tools = Tools {
            ffmpeg: "ffmpeg".into(),
            ffprobe: "ffprobe".into(),
            alass: "alass".into(),
            transcriber: "transcriber".into(),
            vad_model: "vad".into(),
        };
        let app = App::new(Config {
            port: 0,
            config_dir: dir.path().join("config"),
            web_dir: PathBuf::new(),
            tools,
            speech: None,
            sync_workers: 1,
            login: None,
            allowed_hosts: vec![],
            catch_up: None,
            backup_days: 60,
        })
        .unwrap();
        for library in 1..=2 {
            app.db
                .get()
                .execute(
                    "INSERT INTO libraries (id, name, slug, url, api_key, folders, sonarr_url, sonarr_key, radarr_url, radarr_key, added)
                     VALUES (?1, 'L' || ?1, 'l' || ?1, '', '', '[]', '', '', '', '', 0)",
                    [library],
                )
                .unwrap();
        }
        let place = Place { app, dir };
        for id in 1..=8 {
            let file = place.file(id);
            fs::write(&file, format!("old {id}")).unwrap();
            place
                .app
                .db
                .get()
                .execute(
                    "INSERT INTO subtitles (id, library_id, path, video, name, language, flag, listed, status)
                     VALUES (?1, (?1 + 3) / 4, ?2, 'v' || ?1, 'n', 'en', '', 1, 'still_off')",
                    rusqlite::params![id, file.to_string_lossy()],
                )
                .unwrap();
        }
        place
    }

    /// Connects the first library with a Bazarr.
    fn connect(&self, url: String) {
        let folders = json!([["/movies", self.dir.path().to_string_lossy()]]).to_string();
        let c = self.app.db.get();
        c.execute("UPDATE libraries SET url = ?, folders = ? WHERE id = 1", [url, folders]).unwrap();
    }

    fn file(&self, id: i64) -> PathBuf {
        format!("{}/{id}.en.srt", self.dir.path().display()).into()
    }

    fn add(&self, action: &'static str, source: &'static str, subtitles: &[&[i64]]) -> Added {
        let jobs = subtitles.iter().zip(1..).map(|(ids, library)| {
            let tasks = ids.iter().map(|id| NewTask {
                subtitle: Some(*id),
                action,
                video: format!("v{id}"),
                label: String::new(),
                language: "en".into(),
                data: json!({}),
            });
            (NewJob { library, action, source, label: "", detail: "" }, tasks.collect())
        });
        queue::add_jobs(&self.app, jobs.collect()).unwrap()
    }

    /// A job with all its tasks, in the order they were added.
    fn job(&self, id: i64) -> Value {
        let mut job = queue::job(&self.app, id, None).unwrap().unwrap();
        job["tasks"].as_array_mut().unwrap().sort_by_key(|t| t["id"].as_i64());
        job
    }

    fn states(&self, job: i64) -> Vec<(String, String)> {
        let text = |v: &Value| v.as_str().unwrap().to_owned();
        self.job(job)["tasks"].as_array().unwrap().iter().map(|t| (text(&t["action"]), text(&t["state"]))).collect()
    }

    /// What a page gets from the server.
    fn get(&self, path: &str) -> Value {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let listener = runtime.block_on(tokio::net::TcpListener::bind("127.0.0.1:0")).unwrap();
        let url = format!("http://{}/api{path}", listener.local_addr().unwrap());
        let pages = api::router(self.app.clone());
        runtime.spawn(async { axum::serve(listener, pages).await });
        let session = format!("{}={}", auth::COOKIE, auth::new_session(&self.app));
        ureq::get(url).header("Cookie", session).call().unwrap().body_mut().read_json().unwrap()
    }

    fn set(&self, sql: &str) {
        self.app.db.get().execute(sql, []).unwrap();
    }

    /// As if a replacement had been cut off after Bazarr deleted the file.
    fn cut_off(&self, id: i64) {
        let kept = Kept::of(&self.file(id), &self.app.folder("backups")).unwrap();
        self.app
            .db
            .get()
            .execute(
                "UPDATE tasks SET data = json_patch(data, ?) WHERE subtitle_id = ?",
                rusqlite::params![serde_json::to_string(&kept).unwrap(), id],
            )
            .unwrap();
        fs::remove_file(self.file(id)).unwrap();
    }

    fn kept(&self, id: i64) -> bool {
        self.app
            .db
            .get()
            .query_row(
                "SELECT json_extract(data, '$.backup') IS NOT NULL FROM tasks WHERE subtitle_id = ?",
                [id],
                |r| r.get(0),
            )
            .unwrap()
    }
}

fn all(states: &[(String, String)], state: &str) -> bool {
    states.iter().all(|(_, s)| s == state)
}

fn wait(what: &str, done: impl Fn() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(start.elapsed() < Duration::from_secs(20), "still waiting for {what}");
        thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn a_batch_is_cancelled_as_a_whole() {
    let p = Place::new();
    let added = p.add("replace", "manual", &[&[1, 2], &[5, 6]]);
    assert_eq!((added.jobs.len(), added.tasks, added.busy), (2, 4, 0));
    let other = p.add("sync", "manual", &[&[3]]).jobs[0];
    assert_eq!(p.job(added.jobs[1])["together"], 2);
    queue::cancel(&p.app, Scope::Batch(added.jobs[1])).unwrap();
    assert!(added.jobs.iter().all(|j| all(&p.states(*j), "cancelled")));
    assert!(all(&p.states(other), "queued"), "another job isn't touched");
    assert_eq!(p.job(added.jobs[0])["together"], 0);
}

#[test]
fn one_job_of_a_batch_can_be_cancelled_alone() {
    let p = Place::new();
    let jobs = p.add("replace", "manual", &[&[1], &[5]]).jobs;
    queue::cancel(&p.app, Scope::Job(jobs[0])).unwrap();
    assert!(all(&p.states(jobs[0]), "cancelled") && all(&p.states(jobs[1]), "queued"));
    let alone = p.add("sync", "manual", &[&[2]]).jobs[0];
    queue::cancel(&p.app, Scope::Batch(alone)).unwrap();
    assert!(all(&p.states(alone), "cancelled"), "a single job is its own batch");
}

#[test]
fn what_was_replaced_already_is_still_synced() {
    let p = Place::new();
    let job = p.add("replace", "manual", &[&[1, 2]]).jobs[0];
    p.set("UPDATE tasks SET state = 'done' WHERE subtitle_id = 1");
    queue::add_task(&p.app.db.get(), job, 1, worker::sync_task(1, "v1".into(), "", "en")).unwrap();
    let state = |i: usize| p.states(job)[i].1.clone();
    queue::cancel(&p.app, Scope::Job(job)).unwrap();
    assert_eq!((state(0), state(1), state(2)), ("done".into(), "cancelled".into(), "queued".into()));
    let task = p.job(job)["tasks"][2]["id"].as_i64().unwrap();
    queue::cancel(&p.app, Scope::Task { job, task }).unwrap();
    assert_eq!(state(2), "cancelled", "unless it is cancelled itself");
}

#[test]
fn a_subtitle_is_not_synced_and_replaced_at_once() {
    let p = Place::new();
    let first = p.add("sync", "manual", &[&[1, 2]]).jobs[0];
    p.set("UPDATE tasks SET state = 'running' WHERE subtitle_id = 1");
    let added = p.add("replace", "manual", &[&[1, 2, 3], &[5]]);
    assert_eq!((added.jobs.len(), added.tasks, added.busy), (2, 2, 2));
    let none = p.add("replace", "manual", &[&[1, 2]]);
    assert_eq!((none.jobs.len(), none.busy), (0, 2), "no empty job is left");
    assert_eq!(p.add("sync", "manual", &[&[3]]).busy, 1, "nor the other way round");
    assert_eq!(p.add("sync", "bazarr", &[&[3]]).tasks, 1, "a new download is always synced");
    // trying again must not get around that
    p.set("UPDATE tasks SET state = 'failed' WHERE subtitle_id IN (1, 2)");
    p.add("replace", "manual", &[&[1]]);
    assert_eq!(queue::retry(&p.app, first).unwrap(), 1);
}

#[test]
fn files_missing_after_a_crash_come_back() {
    let p = Place::new();
    let job = p.add("replace", "manual", &[&[1, 2, 3]]).jobs[0];
    (1..=3).for_each(|id| p.cut_off(id));
    p.set("UPDATE tasks SET state = 'running', tries = 1 WHERE subtitle_id = 1");
    p.set("UPDATE tasks SET state = 'running', tries = 3 WHERE subtitle_id = 2");
    queue::recover(&p.app).unwrap();
    worker::put_back_missing(&p.app).unwrap();
    for id in 1..=3 {
        assert_eq!(fs::read_to_string(p.file(id)).unwrap(), format!("old {id}"));
    }
    assert_eq!(p.states(job)[1].1, "failed", "given up after three tries");
    assert_eq!((p.kept(1), p.kept(2)), (true, false), "only what goes on still needs its old file");
    // a file that somebody deletes afterwards stays deleted
    fs::remove_file(p.file(2)).unwrap();
    worker::put_back_missing(&p.app).unwrap();
    assert!(!p.file(2).exists());
}

#[test]
fn cancelling_after_a_crash_brings_the_file_back() {
    let p = Place::new();
    let job = p.add("replace", "manual", &[&[1]]).jobs[0];
    p.cut_off(1);
    queue::cancel(&p.app, Scope::Job(job)).unwrap();
    assert_eq!(fs::read_to_string(p.file(1)).unwrap(), "old 1");
    assert!(!p.kept(1), "another try backs up the file it finds then");
}

/// A job can have thousands of tasks. Its page starts with some of them, which have to be the ones that matter.
#[test]
fn a_page_can_ask_for_the_first_tasks_of_a_job() {
    let p = Place::new();
    let job = p.add("sync", "manual", &[&[1, 2, 3, 4, 5, 6, 7, 8]]).jobs[0];
    let states = ["queued", "done", "cancelled", "failed", "running", "skipped", "queued", "done"];
    for (id, state) in (1..).zip(states) {
        p.set(&format!("UPDATE tasks SET state = '{state}' WHERE id = {id}"));
    }
    let tasks = |query: &str| -> Vec<i64> {
        let answer = p.get(&format!("/jobs/{job}{query}"));
        assert_eq!(answer["job"]["total"], 8, "the page tells how many there are");
        answer["tasks"].as_array().unwrap().iter().map(|t| t["id"].as_i64().unwrap()).collect()
    };
    assert_eq!(tasks("?limit=3"), [5, 4, 1], "what is going on, what went wrong, what waits");
    assert_eq!(tasks(""), [5, 4, 1, 7, 2, 6, 8, 3]);
    p.set("UPDATE jobs SET finished = 1");
    assert_eq!(tasks("?limit=3"), [1, 2, 3], "nothing goes on in a finished job");
    assert_eq!(tasks(""), [1, 2, 3, 4, 5, 6, 7, 8]);
}

/// The number in the menu is about the whole queue, but the list next to it ends after some jobs.
#[test]
fn open_tasks_are_counted_in_all_jobs() {
    let p = Place::new();
    for id in 1..=8 {
        p.add("sync", "manual", &[&[id]]);
    }
    p.set("UPDATE tasks SET state = 'running' WHERE id = 1");
    p.set("UPDATE tasks SET state = 'failed' WHERE id = 2");
    let queue = p.get("/jobs?limit=3");
    assert_eq!((queue["jobs"].as_array().unwrap().len(), &queue["open"]), (3, &json!(7)));
}

/// The queue looks for a task that may start and then for the next one that will. It must not matter that a new second
/// begins in between, which is what this clock does every time.
#[test]
fn a_task_that_becomes_ready_between_two_looks_is_not_missed() {
    let p = Place::new();
    let job = p.add("sync", "manual", &[&[1]]).jobs[0];
    p.set("UPDATE tasks SET ready = 101");
    let app = p.app.clone();
    thread::spawn(move || {
        let clock = AtomicI64::new(100);
        if let Some((task, live)) = queue::next_by(&app, "sync", || clock.fetch_add(1, Relaxed)) {
            queue::finish(&app, &task, &live, End::Done, "").unwrap();
        }
    });
    wait("the task", || all(&p.states(job), "done"));
}

/// Pages work out the time left while the workers empty the queue. All of them need the same locks.
#[test]
fn pages_and_workers_do_not_block_each_other() {
    let p = Arc::new(Place::new());
    let (finished, over) = (Arc::new(AtomicU64::new(0)), Arc::new(AtomicBool::new(false)));
    for lane in ["sync", "download"] {
        let (p, finished) = (p.clone(), finished.clone());
        thread::spawn(move || {
            while let Some((task, live)) = queue::next(&p.app, lane) {
                queue::finish(&p.app, &task, &live, End::Done, "").unwrap();
                finished.fetch_add(1, Relaxed);
            }
        });
    }
    for _ in 0..12 {
        let (p, over) = (p.clone(), over.clone());
        thread::spawn(move || {
            while !over.load(Relaxed) {
                queue::jobs(&p.app, 30).unwrap();
                thread::sleep(Duration::from_millis(1));
            }
        });
    }
    {
        let (p, over) = (p.clone(), over.clone());
        thread::spawn(move || {
            for i in (0..).take_while(|_| !over.load(Relaxed)) {
                p.add(["sync", "replace"][i % 2], "bazarr", &[&[i as i64 % 8 + 1]]);
                thread::sleep(Duration::from_millis(2));
            }
        });
    }
    wait("150 tasks", || finished.load(Relaxed) >= 150);
    over.store(true, Relaxed);
    p.app.queue.stop(Duration::from_secs(5));
}

/// On a full disk the end of a task can't be saved at first. It used to count as running until the next restart.
#[test]
fn a_task_ends_once_its_result_can_be_saved() {
    let p = Place::new();
    p.set(
        "CREATE TRIGGER full BEFORE UPDATE ON tasks WHEN new.finished IS NOT NULL
         BEGIN SELECT raise(ABORT, 'database or disk is full'); END",
    );
    let job = p.add("sync", "manual", &[&[1, 2]]).jobs[0];
    worker::start(&p.app);
    // there are no videos, so the first task has nothing to do but to end
    wait("the first task", || p.states(job)[0].1 == "running");
    thread::sleep(Duration::from_millis(200));
    let open = p.states(job);
    assert_eq!((open[0].1.as_str(), open[1].1.as_str()), ("running", "queued"));
    p.set("DROP TRIGGER full");
    p.app.queue.wake();
    wait("both tasks", || all(&p.states(job), "failed"));
    assert!(p.job(job)["job"]["finished"].is_i64());
    p.app.queue.stop(Duration::from_secs(5));
}

/// A server that answers every request with what it is told to for a "METHOD /path".
fn serve(mut answer: impl FnMut(&str) -> (u16, Value) + Send + 'static) -> String {
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", server.local_addr().unwrap());
    thread::spawn(move || {
        for mut client in server.incoming().flatten() {
            let mut reader = BufReader::new(&client);
            let lines = reader.by_ref().lines().map_while(Result::ok).take_while(|l| !l.is_empty());
            let request: Vec<String> = lines.map(|l| l.to_lowercase()).collect();
            let length = request.iter().find_map(|l| l.strip_prefix("content-length: ")?.parse().ok()).unwrap_or(0);
            reader.take(length).read_to_end(&mut Vec::new()).unwrap();
            let (status, data) = answer(request[0].split([' ', '?']).take(2).collect::<Vec<_>>().join(" ").as_str());
            let body = json!({ "data": data }).to_string();
            let head = format!("HTTP/1.1 {status} -\r\nConnection: close\r\nContent-Length: {}\r\n\r\n", body.len());
            client.write_all((head + &body).as_bytes()).unwrap();
        }
    });
    url
}

/// A Bazarr with one film, for which it has downloaded a subtitle.
fn bazarr() -> String {
    let subtitle = "/movies/1.en.srt";
    serve(move |request| match request {
        "get /api/movies/history" => (200, json!([{ "action": 1, "radarrId": 1, "subtitles_path": subtitle }])),
        "get /api/movies" => (
            200,
            json!([{
                "radarrId": 1, "title": "Film", "path": "/movies/film.mkv",
                "subtitles": [{ "name": "English", "code2": "en", "path": subtitle }],
            }]),
        ),
        _ => (200, json!([])),
    })
}

/// Catching up is for downloads that Bazarr didn't tell us about. One whose sync has ended isn't, whatever the end was.
#[test]
fn catching_up_brings_nothing_back() {
    let p = Place::new();
    p.connect(bazarr());
    let downloaded = |seconds_ago: u64| {
        let file = fs::File::options().write(true).open(p.file(1)).unwrap();
        file.set_modified(SystemTime::now() - Duration::from_secs(seconds_ago)).unwrap();
    };
    let jobs = || -> i64 {
        worker::catch_up(&p.app).unwrap();
        p.app.db.get().query_row("SELECT count(*) FROM jobs WHERE source = 'catch-up'", [], |r| r.get(0)).unwrap()
    };

    downloaded(600);
    assert_eq!(jobs(), 1, "a missed download is synced");
    assert_eq!(jobs(), 1, "it is in the queue already");
    queue::cancel(&p.app, Scope::Job(1)).unwrap();
    assert_eq!(jobs(), 1, "cancelled by the user");

    queue::retry(&p.app, 1).unwrap();
    p.set("UPDATE tasks SET state = 'running', tries = 3");
    queue::recover(&p.app).unwrap();
    assert!(all(&p.states(1), "failed"));
    assert_eq!(jobs(), 1, "given up after three crashes");

    queue::retry(&p.app, 1).unwrap();
    worker::start(&p.app);
    wait("the sync", || all(&p.states(1), "failed"));
    p.app.queue.stop(Duration::from_secs(5));
    assert_eq!(jobs(), 1, "failed, as the film isn't there");

    p.set("UPDATE tasks SET created = created - 500");
    downloaded(400);
    assert_eq!(jobs(), 2, "another subtitle since then");
    p.set("DELETE FROM jobs");
    downloaded(31 * 86400);
    assert_eq!(jobs(), 0, "too old to know what was done about it");
}

/// One file that can't be deleted used to keep all the others as well.
#[cfg(unix)]
#[test]
fn cleaning_up_goes_on_after_an_error() {
    let p = Place::new();
    let (backups, cache) = (p.app.folder("backups"), p.app.folder("cache"));
    let old = |path: &Path| fs::File::open(path).unwrap().set_modified(SystemTime::UNIX_EPOCH).unwrap();
    // a folder can't be deleted like a file
    let stuck = [backups.join("stuck"), cache.join("stuck.words")];
    let others = [backups.join("a"), backups.join("z"), cache.join("a.words"), cache.join("stuck.speech")];
    for path in &stuck {
        fs::create_dir_all(path).unwrap();
        old(path);
    }
    for path in &others {
        fs::write(path, "").unwrap();
        old(path);
    }
    p.set(
        "INSERT INTO results (subtitle_id, at, status, message, backup)
             VALUES (1, 0, 'synced', '', 'a'), (2, 0, 'synced', '', 'stuck'), (3, 0, 'synced', '', 'z')",
    );
    let gone = p.dir.path().join("gone.mkv");
    p.set(&format!("INSERT INTO cached_videos VALUES ('a', '{0}'), ('stuck', '{0}')", gone.display()));
    worker::clean_up(&p.app).unwrap();

    for path in &others {
        assert!(!path.exists(), "{}", path.display());
    }
    let left = |sql: &str| -> Vec<String> {
        let c = p.app.db.get();
        let mut q = c.prepare(sql).unwrap();
        q.query_map([], |r| r.get(0)).unwrap().collect::<Result<_, _>>().unwrap()
    };
    assert_eq!(left("SELECT backup FROM results WHERE backup IS NOT NULL"), ["stuck"], "it can still be restored");
    assert_eq!(left("SELECT key FROM cached_videos"), ["stuck"], "the next clean-up tries it again");
}

/// The 90 minutes for a video that is still being written begin when that is noticed, not when the task was added.
#[test]
fn waiting_in_the_queue_is_not_waiting_for_the_video() {
    let p = Place::new();
    let video = p.dir.path().join("film.mkv");
    fs::write(&video, "just written").unwrap();
    p.app.db.get().execute("UPDATE subtitles SET video = ?", [video.to_string_lossy()]).unwrap();
    p.add("sync", "bazarr", &[&[1]]);
    p.set("UPDATE tasks SET created = created - 7200");
    let is = |state: &str, message: &str| {
        let task = &p.job(1)["tasks"][0];
        task["state"] == state && task["message"].as_str().unwrap().contains(message)
    };
    worker::start(&p.app);
    wait("the first look at the video", || is("queued", "still being written") || is("skipped", ""));
    assert!(is("queued", "still being written"), "two hours in the queue don't count");

    p.set("UPDATE tasks SET data = json_set(data, '$.changing', data ->> '$.changing' - 7200), ready = 0");
    p.app.queue.wake();
    wait("the last look at the video", || is("skipped", "after 90 minutes"));
    p.app.queue.stop(Duration::from_secs(5));
}

#[test]
fn subtitles_that_are_gone_are_forgotten() {
    let p = Place::new();
    p.connect(bazarr());
    p.set("INSERT INTO results (subtitle_id, at, status, message) VALUES (2, 0, 'synced', '')");
    let l = library::get(&p.app.db, 1).unwrap().unwrap();
    let ways: [(&str, &dyn Fn()); 3] = [
        ("a refresh", &|| {
            catalog::refresh(&p.app, 1, true);
            wait("the refresh", || p.app.refreshing.lock().unwrap().is_empty());
        }),
        ("opening the film", &|| drop(catalog::detail(&p.app, &l, "movies", 1).unwrap())),
        ("a new download", &|| drop(catalog::reload(&p.app, &l, Item::Movies { movie: 1 }).unwrap())),
    ];
    for (way, read) in ways {
        p.set(
            "INSERT OR IGNORE INTO subtitles (id, library_id, path, video, name, language, flag, listed)
                 VALUES (3, 1, 'gone', '', '', '', '', 1)",
        );
        p.set("UPDATE subtitles SET kind = 'movies', title_id = 1, listed = 1 WHERE id <= 3");
        read();
        let c = p.app.db.get();
        let mut q = c.prepare("SELECT id, listed FROM subtitles WHERE id <= 3 ORDER BY id").unwrap();
        let left: Vec<(i64, bool)> =
            q.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().collect::<Result<_, _>>().unwrap();
        // Bazarr lists the first, and the second has a result
        assert_eq!(left, [(1, true), (2, false)], "{way}");
    }
}

/// Replaces the subtitle of a film. From the request on that makes Bazarr delete it, `then` gets the folder and the
/// number of each request, and tells the status of the answer. `wanted` is what the film lacks before.
fn replace(wanted: Value, mut then: impl FnMut(&Path, usize) -> u16 + Send + 'static) -> (Place, String, String) {
    let mut asked = None;
    replace_with(move |dir, request| {
        if request == "post /api/movies/blacklist" {
            fs::remove_file(dir.join("1.en.srt")).unwrap();
            asked = Some(0);
        }
        let status = asked.as_mut().map_or(200, |n| {
            *n += 1;
            then(dir, *n - 1)
        });
        let there = |name: &str| dir.join(name).exists();
        let data = match request {
            "get /api/movies" => {
                let one = |hi: bool, path: &str| json!({ "code2": "en", "hi": hi, "path": path });
                let subtitles = [(false, "/movies/1.en.srt"), (true, "/movies/1.en.hi.srt")];
                let subtitles = subtitles.iter().filter(|(_, path)| there(&path[8..])).map(|(hi, path)| one(*hi, path));
                json!([{
                    "radarrId": 1, "title": "Film", "path": "/movies/1.mkv",
                    "subtitles": subtitles.collect::<Vec<_>>(), "missing_subtitles": wanted,
                }])
            }
            "get /api/movies/history" => json!([{
                "action": 1, "radarrId": 1, "subtitles_path": "/movies/1.en.srt", "provider": "p", "subs_id": "1",
            }]),
            "get /api/system/jobs" => json!([{ "status": "running" }]),
            _ => json!([]),
        };
        (status, data)
    })
}

/// Replaces the subtitle of a film with the Bazarr that gives these answers. It has the films in the folder it gets.
fn replace_with(mut answer: impl FnMut(&Path, &str) -> (u16, Value) + Send + 'static) -> (Place, String, String) {
    let p = Place::new();
    let dir = p.dir.path().to_owned();
    p.connect(serve(move |request| answer(&dir, request)));
    p.add("replace", "manual", &[&[1]]);
    let data = json!({ "item": { "kind": "movies", "movie": 1 }, "hi": false, "forced": false }).to_string();
    p.app.db.get().execute("UPDATE tasks SET data = ?", [data]).unwrap();
    worker::start(&p.app);
    let task = || p.job(1)["tasks"][0].clone();
    wait("the replacement", || !["queued", "running"].contains(&task()["state"].as_str().unwrap()));
    p.app.queue.stop(Duration::from_secs(5));
    let text = |key: &str| task()[key].as_str().unwrap().to_owned();
    let (state, message) = (text("state"), text("message"));
    (p, state, message)
}

/// Bazarr goes on searching when it doesn't answer for a moment, so the wait for its find must go on as well.
#[test]
fn a_replacement_survives_failed_answers() {
    let (p, state, message) = replace(json!([]), |dir, n| match n {
        // the ban, then looks that ask for the film, and for the queue if there is nothing new
        0 | 1 | 3 => {
            if n == 3 {
                fs::write(dir.join("1.en.srt"), "new").unwrap();
            }
            500
        }
        _ => 200,
    });
    assert_eq!(state, "done", "{message}");
    assert_eq!(fs::read_to_string(p.file(1)).unwrap(), "new");
}

/// When Bazarr wants English both with and without the extras for the hearing impaired, one doesn't replace the other.
#[test]
fn an_unrelated_subtitle_is_no_replacement() {
    let wanted = json!([{ "code2": "en", "hi": true, "forced": false }]);
    let (p, state, message) = replace(wanted, |dir, n| {
        match n {
            1 => fs::write(dir.join("1.en.hi.srt"), "unrelated").unwrap(),
            3 => fs::write(dir.join("1.en.srt"), "new").unwrap(),
            _ => {}
        }
        200
    });
    assert_eq!(state, "done", "{message}");
    assert_eq!(fs::read_to_string(p.file(1)).unwrap(), "new");
    assert_eq!(fs::read_to_string(p.dir.path().join("1.en.hi.srt")).unwrap(), "unrelated");
}

/// When it only wants English, either kind will do.
#[test]
fn a_replacement_may_be_of_the_other_kind() {
    let (p, state, message) = replace(json!([]), |dir, n| {
        if n == 1 {
            fs::write(dir.join("1.en.hi.srt"), "new").unwrap();
        }
        200
    });
    assert_eq!(state, "done", "{message}");
    assert!(!p.file(1).exists(), "the old one goes");
    assert_eq!(fs::read_to_string(p.dir.path().join("1.en.hi.srt")).unwrap(), "new");
}

/// The newest download in Bazarr's history is the current file. When it is banned already, as after a restart, an older
/// one has nothing to do with it.
#[test]
fn an_older_subtitle_is_not_banned_instead() {
    let bans = Arc::new(AtomicUsize::new(0));
    let counted = bans.clone();
    let (p, state, message) = replace_with(move |dir, request| {
        let subtitle = "/movies/1.en.srt";
        let download = |id: &str, blacklisted: bool| {
            json!({
                "action": 1, "radarrId": 1, "subtitles_path": subtitle, "provider": "p", "subs_id": id,
                "blacklisted": blacklisted,
            })
        };
        let data = match request {
            "post /api/movies/blacklist" => {
                counted.fetch_add(1, Relaxed);
                json!([])
            }
            "patch /api/movies/subtitles" => {
                fs::write(dir.join("1.en.srt"), "new").unwrap();
                json!([])
            }
            "get /api/movies" => json!([{
                "radarrId": 1, "title": "Film", "path": "/movies/1.mkv",
                "subtitles": [{ "code2": "en", "path": subtitle }], "missing_subtitles": [],
            }]),
            "get /api/movies/history" => json!([download("2", true), download("1", false)]),
            _ => json!([]),
        };
        (200, data)
    });
    assert_eq!(state, "done", "{message}");
    assert_eq!(fs::read_to_string(p.file(1)).unwrap(), "new");
    assert_eq!(bans.load(Relaxed), 0);
}
