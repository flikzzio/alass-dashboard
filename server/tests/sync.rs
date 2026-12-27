//! Whole syncs with stand-ins for ffprobe, ffmpeg, the transcriber and alass. A stand-in is this very program: it is
//! linked under the tool's name into a test's folder and plays its part when it is started from there.

use alass_dashboard::{
    app::App,
    config::{Config, SpeechModel, Tools},
    engine::{models, sync},
    queue::{self, NewJob},
    srt, worker,
};
use serde_json::{Value, json};
use std::{
    env, fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    process::exit,
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

fn main() {
    let args: Vec<String> = env::args().collect();
    let program = Path::new(&args[0]);
    let name = program.file_stem().unwrap().to_string_lossy();
    if ["ffprobe", "ffmpeg", "transcriber", "alass"].contains(&&*name) {
        return stand_in(&name, program.parent().unwrap(), &args[1..]);
    }
    let tests: [(&str, fn()); 7] = [
        ("a_crash_after_writing_keeps_the_way_back", a_crash_after_writing_keeps_the_way_back),
        ("a_sync_waits_for_its_speech_model", a_sync_waits_for_its_speech_model),
        ("a_failed_transcription_is_not_repeated", a_failed_transcription_is_not_repeated),
        ("audio_and_english_track_are_read_together", audio_and_english_track_are_read_together),
        ("an_unreadable_track_costs_no_transcript", an_unreadable_track_costs_no_transcript),
        ("an_unreadable_track_is_tried_again_later", an_unreadable_track_is_tried_again_later),
        ("an_empty_track_from_before_is_no_answer", an_empty_track_from_before_is_no_answer),
    ];
    let wanted: Vec<&String> = args[1..].iter().filter(|a| !a.starts_with('-')).collect();
    for (name, test) in tests {
        if wanted.is_empty() || wanted.iter().any(|w| name.contains(*w)) {
            test();
            println!("test {name} ... ok");
        }
    }
}

// ---- the stand-ins ----

fn stand_in(name: &str, dir: &Path, args: &[String]) {
    let mut started = fs::File::options().create(true).append(true).open(dir.join("started")).unwrap();
    // in one piece, as others may start at the same moment
    started.write_all(format!("{name}\n").as_bytes()).unwrap();
    let broken = |what: &str| {
        if dir.join(format!("broken {what}")).exists() {
            eprintln!("the {what} is broken");
            exit(1);
        }
    };
    match name {
        "ffprobe" => print!("{}", fs::read_to_string(dir.join("probe.json")).unwrap()),
        "ffmpeg" => {
            if let Some(to) = args.iter().find(|a| a.ends_with("track.srt")) {
                broken("track");
                fs::copy(golden("en.plain.srt"), to).unwrap();
            }
            if args.iter().any(|a| a == "s16le") {
                io::stdout().write_all(&[0; 1 << 16]).unwrap();
            }
        }
        "transcriber" => {
            io::stdin().read_to_end(&mut Vec::new()).unwrap();
            broken("speech");
            println!("lang\ten\t0.99");
            for word in fs::read_to_string(golden("film.words")).unwrap().lines().skip(1) {
                println!("word\t{word}");
            }
            println!("end\t420");
        }
        // knows how late the test's subtitles are
        _ => {
            let [.., input, out] = args else { exit(1) };
            let cues = srt::parse(&fs::read_to_string(input).unwrap());
            fs::write(out, srt::render_times(&srt::shifted(&cues, |_| -3.7))).unwrap();
        }
    }
}

fn golden(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden").join(name)
}

// ---- the tests ----

/// A film whose subtitles are 3.7 seconds late.
struct Film {
    app: Arc<App>,
    dir: tempfile::TempDir,
}

impl Film {
    fn new(languages: &[&str]) -> Self {
        // links only work within one disk
        let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
        let tool = |name: &str| {
            let path = dir.path().join(name).with_extension(env::consts::EXE_EXTENSION);
            fs::hard_link(env::current_exe().unwrap(), &path).unwrap();
            path
        };
        let tools = Tools {
            ffmpeg: tool("ffmpeg"),
            ffprobe: tool("ffprobe"),
            alass: tool("alass"),
            transcriber: tool("transcriber"),
            vad_model: "vad".into(),
        };
        let app = App::new(Config {
            port: 0,
            config_dir: dir.path().join("config"),
            web_dir: PathBuf::new(),
            tools,
            speech: Some(SpeechModel { name: "tiny".into(), threads: 1, beam: 1 }),
            sync_workers: 1,
            login: None,
            allowed_hosts: vec![],
            catch_up: None,
            backup_days: 60,
        })
        .unwrap();
        let film = Film { app, dir };
        let english =
            json!({ "index": 2, "codec_type": "subtitle", "codec_name": "subrip", "tags": { "language": "eng" } });
        let streams = json!([{ "index": 0, "codec_type": "video" }, { "index": 1, "codec_type": "audio" }, english]);
        let probe = json!({ "streams": streams, "format": { "duration": "420" } });
        fs::write(film.dir.path().join("probe.json"), probe.to_string()).unwrap();
        film.add_model();
        // the time of the last change can't be set on Unix, so the video is a link to something old there
        #[cfg(unix)]
        std::os::unix::fs::symlink("/bin/sh", film.video()).unwrap();
        #[cfg(not(unix))]
        fs::write(film.video(), "a video")
            .and_then(|_| fs::File::options().write(true).open(film.video())?.set_modified(std::time::UNIX_EPOCH))
            .unwrap();
        film.run(
            "INSERT INTO libraries (id, name, slug, url, api_key, folders, sonarr_url, sonarr_key, radarr_url, radarr_key, added)
                 VALUES (1, 'L', 'l', '', '', '[]', '', '', '', '', 0)",
        );
        for (language, id) in languages.iter().zip(1i64..) {
            fs::copy(golden(&format!("{language}.late.srt")), film.subtitle(language)).unwrap();
            film.app
                .db
                .get()
                .execute(
                    "INSERT INTO subtitles (id, library_id, path, video, name, language, flag, listed) VALUES (?, 1, ?, ?, '', ?, '', 1)",
                    rusqlite::params![id, film.subtitle(language).to_string_lossy(), film.video().to_string_lossy(), language],
                )
                .unwrap();
        }
        film
    }

    fn video(&self) -> PathBuf {
        self.dir.path().join("Film.mkv")
    }

    fn subtitle(&self, language: &str) -> PathBuf {
        self.dir.path().join(format!("Film.{language}.srt"))
    }

    /// Only its size is looked at.
    fn add_model(&self) {
        let folder = self.app.folder("models");
        fs::create_dir_all(&folder).unwrap();
        fs::File::create(models::file(&folder, "tiny"))
            .and_then(|f| f.set_len(models::find("tiny").unwrap().size))
            .unwrap();
    }

    fn run(&self, sql: &str) {
        self.app.db.get().execute(sql, []).unwrap();
    }

    /// Syncs these subtitles in one job.
    fn sync(&self, ids: &[i64]) -> i64 {
        let video = self.video().to_string_lossy().into_owned();
        let tasks = ids.iter().map(|id| worker::sync_task(*id, video.clone(), "Film", "")).collect();
        let job = NewJob { library: 1, action: "sync", source: "manual", label: "Film", detail: "" };
        queue::add_job(&self.app, job, tasks).unwrap().unwrap()
    }

    /// State, message and log of a job's tasks, once they are all in one of these states.
    fn wait(&self, job: i64, states: &[&str]) -> Vec<(String, String, String)> {
        let start = Instant::now();
        loop {
            let tasks = queue::job(&self.app, job, None).unwrap().unwrap()["tasks"].as_array().unwrap().clone();
            let text = |t: &Value, key: &str| t[key].as_str().unwrap().to_owned();
            if tasks.iter().all(|t| states.contains(&t["state"].as_str().unwrap()) && t["message"] != "") {
                let log = |t: &Value| queue::log(&self.app, t["id"].as_i64().unwrap()).unwrap().join("\n");
                return tasks.iter().map(|t| (text(t, "state"), text(t, "message"), log(t))).collect();
            }
            assert!(start.elapsed() < Duration::from_secs(30), "still waiting: {tasks:?}");
            thread::sleep(Duration::from_millis(20));
        }
    }

    /// How often a tool was started.
    fn started(&self, tool: &str) -> usize {
        fs::read_to_string(self.dir.path().join("started")).unwrap_or_default().lines().filter(|l| *l == tool).count()
    }

    fn cached(&self, kind: &str) -> Option<String> {
        let files = fs::read_dir(self.app.folder("cache")).into_iter().flatten().flatten();
        let file = files.map(|e| e.path()).find(|p| p.to_string_lossy().ends_with(kind))?;
        Some(fs::read_to_string(file).unwrap())
    }
}

impl Drop for Film {
    fn drop(&mut self) {
        self.app.queue.stop(Duration::from_secs(5));
    }
}

/// The result with the backup has to be there before the file changes.
fn a_crash_after_writing_keeps_the_way_back() {
    let film = Film::new(&["en"]);
    film.run("CREATE TRIGGER crash BEFORE UPDATE OF status ON subtitles BEGIN SELECT raise(ABORT, 'crash'); END");
    worker::start(&film.app);
    let (state, message, _) = film.wait(film.sync(&[1]), &["done", "failed"]).remove(0);
    assert_eq!((&*state, message.contains("crash")), ("failed", true), "{message}");
    let (before, after) = (golden("en.late.srt"), film.subtitle("en"));
    assert_ne!(fs::read(&before).unwrap(), fs::read(&after).unwrap(), "it was written");
    film.run("DROP TRIGGER crash");
    let result: Option<i64> = film.app.db.get().query_row("SELECT max(id) FROM results", [], |r| r.get(0)).unwrap();
    worker::restore(&film.app, result.expect("there is a result")).unwrap();
    assert_eq!(fs::read(&before).unwrap(), fs::read(&after).unwrap());
    let safety: i64 = film.app.db.get().query_row("PRAGMA synchronous", [], |r| r.get(0)).unwrap();
    assert_eq!(safety, 1, "only that one is written with extra care");
}

fn a_sync_waits_for_its_speech_model() {
    let film = Film::new(&["en"]);
    let models = film.app.folder("models");
    fs::remove_dir_all(&models).unwrap();
    // so that nothing can be downloaded to it
    fs::write(&models, "").unwrap();
    let job = film.sync(&[1]);
    worker::start(&film.app);
    let waits = || {
        let (state, message, _) = film.wait(job, &["queued", "done", "failed", "skipped"]).remove(0);
        assert!(
            state == "queued" && message.starts_with("Waiting: could not save the speech model"),
            "{state}: {message}"
        );
    };
    let again = |hours: i64| {
        let since = format!("json_set(data, '$.no_model', data ->> '$.no_model' - {hours} * 3600)");
        film.run(&format!("UPDATE tasks SET ready = 0, message = '', data = {since}"));
        film.app.queue.wake();
    };
    waits();
    again(23);
    waits();
    again(2);
    let (state, message, _) = film.wait(job, &["done", "failed", "skipped"]).remove(0);
    assert!(state == "failed" && message.ends_with("set SPEECH_MODEL to off"), "{state}: {message}");
    assert_eq!(film.started("ffmpeg"), 0, "nothing else was tried");
    queue::retry(&film.app, job).unwrap();
    waits();

    fs::remove_file(&models).unwrap();
    film.add_model();
    again(0);
    let (state, message, _) = film.wait(job, &["done", "failed", "skipped"]).remove(0);
    assert!(state == "done" && message.starts_with("Synced"), "{state}: {message}");
}

fn a_failed_transcription_is_not_repeated() {
    let film = Film::new(&["en", "de"]);
    fs::write(film.dir.path().join("broken speech"), "").unwrap();
    let job = film.sync(&[1, 2]);
    worker::start(&film.app);
    for (state, message, log) in film.wait(job, &["done", "failed", "skipped"]) {
        assert!(state == "skipped" && message.starts_with("No speech was found"), "{state}: {message}");
        assert!(log.contains("transcriber failed: the speech is broken"), "{log}");
    }
    assert_eq!((film.started("transcriber"), film.started("ffmpeg")), (1, 2), "for the words and for the speech");
    // whoever asks for it later has a reason to
    thread::sleep(Duration::from_millis(1100));
    fs::remove_file(film.dir.path().join("broken speech")).unwrap();
    let (state, message, _) = film.wait(film.sync(&[1]), &["done", "failed", "skipped"]).remove(0);
    assert_eq!(state, "done", "{message}");
    assert_eq!(film.started("transcriber"), 2);
}

fn audio_and_english_track_are_read_together() {
    let film = Film::new(&["de"]);
    worker::start(&film.app);
    let (state, message, log) = film.wait(film.sync(&[1]), &["done", "failed", "skipped"]).remove(0);
    assert_eq!(state, "done", "{message}\n{log}");
    assert!(log.contains("Reference: track in the video"), "{log}");
    assert_eq!(film.started("ffmpeg"), 1, "{log}");
    assert_eq!(film.cached("track.srt"), fs::read_to_string(golden("en.plain.srt")).ok());
}

fn an_unreadable_track_costs_no_transcript() {
    let film = Film::new(&["de"]);
    fs::write(film.dir.path().join("broken track"), "").unwrap();
    worker::start(&film.app);
    let (state, message, log) = film.wait(film.sync(&[1]), &["done", "failed", "skipped"]).remove(0);
    assert!(state == "done" && log.contains("Transcript: "), "{state}: {message}\n{log}");
    assert_eq!((film.started("ffmpeg"), film.cached("track.srt")), (2, None), "{log}");
}

/// An error, as when a share is gone for a moment, doesn't mean that the video has no English track.
fn an_unreadable_track_is_tried_again_later() {
    let film = Film::new(&["de"]);
    let broken = film.dir.path().join("broken track");
    fs::write(&broken, "").unwrap();
    worker::start(&film.app);
    let sync = || {
        fs::copy(golden("de.late.srt"), film.subtitle("de")).unwrap();
        thread::sleep(Duration::from_millis(1100));
        let (state, message, log) = film.wait(film.sync(&[1]), &["done", "failed", "skipped"]).remove(0);
        assert_eq!(state, "done", "{message}\n{log}");
        log
    };
    sync();
    let log = sync();
    assert!(log.contains("No English track: ffmpeg failed: the track is broken"), "{log}");
    assert_eq!((film.started("ffmpeg"), film.cached("track.srt")), (3, None), "{log}");
    fs::remove_file(broken).unwrap();
    let log = sync();
    assert!(log.contains("Reference: track in the video"), "{log}");
    assert_eq!(film.cached("track.srt"), fs::read_to_string(golden("en.plain.srt")).ok());
}

/// Version 2.0 saved an empty track after an error.
fn an_empty_track_from_before_is_no_answer() {
    let film = Film::new(&["de"]);
    let key = sync::video_key(&film.video(), fs::metadata(film.video()).unwrap().len());
    let cache = film.app.folder("cache");
    fs::create_dir_all(&cache).and_then(|_| fs::write(cache.join(format!("{key}.track.srt")), "")).unwrap();
    worker::start(&film.app);
    let (state, message, log) = film.wait(film.sync(&[1]), &["done", "failed", "skipped"]).remove(0);
    assert!(state == "done" && log.contains("Reference: track in the video"), "{state}: {message}\n{log}");
}
