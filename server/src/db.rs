//! The SQLite database: one connection behind a lock, which is plenty for one household.

use anyhow::{Context, Result, bail};
use rusqlite::Connection;
use std::{
    path::Path,
    sync::{Mutex, MutexGuard},
    time::{SystemTime, UNIX_EPOCH},
};

pub struct Db(Mutex<Connection>);

/// Each entry brings the database from one version to the next. Never edit one that has been released.
const MIGRATIONS: &[&str] = &[
    "
CREATE TABLE settings (key TEXT PRIMARY KEY, value TEXT NOT NULL) WITHOUT ROWID;

CREATE TABLE libraries (
    id INTEGER PRIMARY KEY,
    name TEXT NOT NULL,
    slug TEXT NOT NULL UNIQUE,
    url TEXT NOT NULL,
    api_key TEXT NOT NULL,
    folders TEXT NOT NULL,              -- JSON: [[path in Bazarr, path here], ...]
    sonarr_url TEXT NOT NULL, sonarr_key TEXT NOT NULL,
    radarr_url TEXT NOT NULL, radarr_key TEXT NOT NULL,
    added INTEGER NOT NULL,
    refreshed INTEGER NOT NULL DEFAULT 0,
    error TEXT
);

CREATE TABLE titles (
    library_id INTEGER NOT NULL REFERENCES libraries ON DELETE CASCADE,
    kind TEXT NOT NULL,                 -- series, movies
    id INTEGER NOT NULL,                -- Sonarr or Radarr id
    title TEXT NOT NULL,
    year INTEGER,
    folder TEXT,
    poster TEXT,
    files INTEGER NOT NULL,
    missing INTEGER NOT NULL,
    loaded TEXT,                        -- what the episode list was last loaded for
    PRIMARY KEY (library_id, kind, id)
) WITHOUT ROWID;

CREATE TABLE subtitles (
    id INTEGER PRIMARY KEY,
    library_id INTEGER NOT NULL REFERENCES libraries ON DELETE CASCADE,
    path TEXT NOT NULL,
    video TEXT NOT NULL,
    kind TEXT, title_id INTEGER, episode_id INTEGER, season INTEGER, episode INTEGER,
    name TEXT NOT NULL,                 -- episode or movie title
    language TEXT NOT NULL,
    flag TEXT NOT NULL,                 -- hi, forced or empty
    listed INTEGER NOT NULL,            -- Bazarr knows it
    status TEXT NOT NULL DEFAULT 'none',
    method TEXT, error REAL, was REAL, synced INTEGER,
    size INTEGER, modified INTEGER,     -- the version of the file that status is about
    UNIQUE (library_id, path)
);
CREATE INDEX subtitles_by_title ON subtitles (library_id, kind, title_id);
CREATE INDEX subtitles_by_status ON subtitles (status);

CREATE TABLE results (
    id INTEGER PRIMARY KEY,
    subtitle_id INTEGER NOT NULL REFERENCES subtitles ON DELETE CASCADE,
    at INTEGER NOT NULL,
    status TEXT NOT NULL,
    seconds INTEGER,
    message TEXT NOT NULL,
    report TEXT,
    backup TEXT
);
CREATE INDEX results_by_subtitle ON results (subtitle_id, id);
CREATE INDEX results_by_time ON results (at);

CREATE TABLE jobs (
    id INTEGER PRIMARY KEY,
    library_id INTEGER NOT NULL REFERENCES libraries ON DELETE CASCADE,
    action TEXT NOT NULL,               -- sync, replace, search
    source TEXT NOT NULL,               -- manual, bazarr, catch-up
    label TEXT NOT NULL,
    detail TEXT NOT NULL,
    created INTEGER NOT NULL,
    finished INTEGER
);

CREATE TABLE tasks (
    id INTEGER PRIMARY KEY,
    job_id INTEGER NOT NULL REFERENCES jobs ON DELETE CASCADE,
    subtitle_id INTEGER REFERENCES subtitles ON DELETE CASCADE,
    action TEXT NOT NULL,
    lane TEXT NOT NULL,                 -- sync, download
    video TEXT NOT NULL,
    label TEXT NOT NULL,
    language TEXT NOT NULL,
    data TEXT NOT NULL DEFAULT '{}',
    priority INTEGER NOT NULL,
    state TEXT NOT NULL DEFAULT 'queued',
    ready INTEGER NOT NULL DEFAULT 0,   -- not to be started before
    tries INTEGER NOT NULL DEFAULT 0,
    created INTEGER NOT NULL, started INTEGER, finished INTEGER,
    message TEXT NOT NULL DEFAULT '',
    log TEXT NOT NULL DEFAULT ''
);
CREATE INDEX tasks_by_job ON tasks (job_id);
CREATE INDEX tasks_open ON tasks (lane, state) WHERE state IN ('queued', 'running');

CREATE TABLE cached_videos (key TEXT PRIMARY KEY, path TEXT NOT NULL) WITHOUT ROWID;
",
    "
ALTER TABLE jobs ADD COLUMN batch INTEGER;                          -- the first of the jobs that were started together
CREATE INDEX tasks_ended ON tasks (action, id) WHERE state IN ('done', 'skipped');  -- how long tasks usually take
CREATE INDEX cached_videos_by_path ON cached_videos (path);
",
];

/// They change no data, so the version stays and an older release can still open the database.
const INDEXES: &str = "
CREATE INDEX IF NOT EXISTS tasks_waiting ON tasks (lane, priority DESC, id) WHERE state = 'queued';
CREATE INDEX IF NOT EXISTS tasks_running ON tasks (lane, video) WHERE state = 'running';
CREATE INDEX IF NOT EXISTS tasks_by_subtitle ON tasks (subtitle_id, state);
";

impl Db {
    pub fn open(path: &Path) -> Result<Self> {
        let c = Connection::open(path).with_context(|| format!("could not open {}", path.display()))?;
        c.busy_timeout(std::time::Duration::from_secs(10))?;
        c.execute_batch(
            "PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL; PRAGMA foreign_keys = ON; PRAGMA cache_size = -2000;",
        )?;
        let version: usize = c.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        if version > MIGRATIONS.len() {
            bail!("the database was written by a newer version of this program");
        }
        for (i, sql) in MIGRATIONS.iter().enumerate().skip(version) {
            c.execute_batch(&format!("BEGIN; {sql}; PRAGMA user_version = {}; COMMIT;", i + 1))?;
        }
        c.execute_batch(INDEXES)?;
        Ok(Db(Mutex::new(c)))
    }

    /// The connection, for a few quick queries. Never keep it across a network call or a long calculation.
    pub fn get(&self) -> MutexGuard<'_, Connection> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Makes a change that even a power cut can't undo. After one, the last moments of all others may be missing.
    pub fn durably<T>(&self, change: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        let mut c = self.get();
        c.pragma_update(None, "synchronous", "FULL")?;
        let saved = (|| {
            let tx = c.transaction()?;
            let done = change(&tx)?;
            tx.commit()?;
            Ok(done)
        })();
        c.pragma_update(None, "synchronous", "NORMAL")?;
        saved
    }

    pub fn setting(&self, key: &str) -> Result<Option<String>> {
        use rusqlite::OptionalExtension;
        Ok(self.get().query_row("SELECT value FROM settings WHERE key = ?", [key], |r| r.get(0)).optional()?)
    }

    pub fn set(&self, key: &str, value: &str) -> Result<()> {
        self.get()
            .execute("INSERT INTO settings VALUES (?1, ?2) ON CONFLICT DO UPDATE SET value = ?2", [key, value])?;
        Ok(())
    }

    /// A random secret, made the first time it is asked for.
    pub fn secret(&self, key: &str) -> Result<String> {
        if let Some(s) = self.setting(key)? {
            return Ok(s);
        }
        let s = random_hex::<32>();
        self.set(key, &s)?;
        Ok(s)
    }
}

pub fn random_hex<const N: usize>() -> String {
    let mut bytes = [0u8; N];
    getrandom::fill(&mut bytes).expect("the system has no random numbers");
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Seconds since 1970.
pub fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}
