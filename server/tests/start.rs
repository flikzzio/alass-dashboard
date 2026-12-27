//! Starting and stopping the real program, with a database but without any media.

use alass_dashboard::db::Db;
use std::{
    net::TcpListener,
    path::Path,
    process::{Child, Command, Stdio},
};

/// A database with one task that waits to be done.
fn database(folder: &Path) -> Db {
    let db = Db::open(&folder.join("alass-dashboard.db")).unwrap();
    db.secret("session_secret").unwrap();
    db.get()
        .execute_batch(
            "INSERT INTO libraries (id, name, slug, url, api_key, folders, sonarr_url, sonarr_key, radarr_url, radarr_key, added)
                 VALUES (1, 'L', 'l', '', '', '[]', '', '', '', '', 0);
             INSERT INTO subtitles (id, library_id, path, video, name, language, flag, listed)
                 VALUES (1, 1, '/none/a.srt', '/none/a.mkv', '', 'en', '', 1);
             INSERT INTO jobs (id, library_id, action, source, label, detail, created) VALUES (1, 1, 'sync', 'manual', '', '', 0);
             INSERT INTO tasks (job_id, subtitle_id, action, lane, video, label, language, priority, created)
                 VALUES (1, 1, 'sync', 'sync', '/none/a.mkv', '', 'en', 0, 0);",
        )
        .unwrap();
    db
}

fn untouched(db: &Db) -> bool {
    db.get().query_row("SELECT state = 'queued' AND tries = 0 FROM tasks", [], |r| r.get(0)).unwrap()
}

fn start(folder: &Path, port: u16) -> Child {
    Command::new(env!("CARGO_BIN_EXE_alass-dashboard"))
        .env("CONFIG_DIR", folder)
        .env("WEB_DIR", "web")
        .env("PORT", port.to_string())
        .env("SPEECH_MODEL", "off")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap()
}

/// A container that can't get its port is started again and again, which must not use up the tries of its tasks.
#[test]
fn a_taken_port_costs_no_task_a_try() {
    let folder = tempfile::tempdir().unwrap();
    let db = database(folder.path());
    let taken = TcpListener::bind("0.0.0.0:0").unwrap();
    let out = start(folder.path(), taken.local_addr().unwrap().port()).wait_with_output().unwrap();
    let said = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.code() == Some(1) && said.contains("could not listen on"), "{:?}: {said}", out.status);
    assert!(untouched(&db));
}

/// The start hangs here because something else writes to the database.
#[cfg(unix)]
#[test]
fn a_stop_during_the_start_is_heard() {
    use std::{net::TcpStream, thread, time::Duration};

    let folder = tempfile::tempdir().unwrap();
    let db = database(folder.path());
    let port = TcpListener::bind("0.0.0.0:0").unwrap().local_addr().unwrap().port();
    db.get().execute_batch("BEGIN IMMEDIATE").unwrap();
    let app = start(folder.path(), port);
    let mut tries = 0;
    while TcpStream::connect(("127.0.0.1", port)).is_err() {
        tries += 1;
        assert!(tries < 500, "the port isn't open");
        thread::sleep(Duration::from_millis(10));
    }
    assert!(Command::new("kill").arg(app.id().to_string()).status().unwrap().success());
    thread::sleep(Duration::from_millis(200));
    db.get().execute_batch("COMMIT").unwrap();
    let out = app.wait_with_output().unwrap();
    let said = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success() && said.contains("stopping"), "{:?}: {said}", out.status);
}
