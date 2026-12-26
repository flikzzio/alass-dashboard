//! Shows, movies and their subtitles, as Bazarr lists them. A copy is kept so that pages open at once; it is only
//! brought up to date while somebody looks at it.

use crate::{
    app::App,
    bazarr::{self, Bazarr, Episode, Item, Language, Movie, Subtitle},
    db::now,
    library::{self, Library},
};
use anyhow::{Context, Result, anyhow};
use regex::Regex;
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    fs,
    path::Path,
    sync::{Arc, LazyLock},
    thread,
};

/// The list is read again when it is looked at and older than this (seconds).
const FRESH: i64 = 600;
/// Shows whose episodes are asked for at once.
const CHUNK: usize = 20;

/// Starts reading a library in the background unless that is happening already.
pub fn refresh(app: &Arc<App>, id: i64, everything: bool) {
    if !app.refreshing.lock().unwrap().insert(id) {
        return;
    }
    let app = app.clone();
    app.emit("library", json!({ "id": id }));
    thread::spawn(move || {
        let error = read_library(&app, id, everything).err().map(|e| format!("{e:#}"));
        if let Some(e) = &error {
            eprintln!("library {id}: {e}");
        }
        let _ = app
            .db
            .get()
            .execute("UPDATE libraries SET refreshed = ?, error = ? WHERE id = ?", params![now(), error, id]);
        app.refreshing.lock().unwrap().remove(&id);
        app.emit("library", json!({ "id": id }));
    });
}

pub fn refresh_if_old(app: &Arc<App>, l: &Library) {
    if now() - l.refreshed > FRESH {
        refresh(app, l.id, false);
    }
}

fn read_library(app: &App, id: i64, everything: bool) -> Result<()> {
    let l = library::get(&app.db, id)?.context("the library is gone")?;
    let b = Bazarr::of(&l);

    let series = b.series()?;
    {
        let mut c = app.db.get();
        let tx = c.transaction()?;
        for s in &series {
            put_title(&tx, &l, "series", s.id, &s.title, &s.year, l.to_local(&s.path), &s.poster, s.files, s.missing)?;
        }
        drop_gone(&tx, l.id, "series", series.iter().map(|s| s.id))?;
        tx.commit()?;
    }
    app.emit("titles", json!({ "library": id }));

    // the episodes of a show are only asked for when its number of files or missing subtitles has changed
    let loaded: HashMap<i64, String> = {
        let c = app.db.get();
        let mut q =
            c.prepare("SELECT id, loaded FROM titles WHERE library_id = ? AND kind = 'series' AND loaded IS NOT NULL")?;
        q.query_map([id], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<Result<_, _>>()?
    };
    let state = |s: &bazarr::Series| format!("{}/{}", s.files, s.missing);
    let changed: Vec<&bazarr::Series> =
        series.iter().filter(|s| everything || loaded.get(&s.id) != Some(&state(s))).collect();
    for chunk in changed.chunks(CHUNK) {
        let ids: Vec<i64> = chunk.iter().map(|s| s.id).collect();
        let mut episodes: HashMap<i64, Vec<Episode>> = HashMap::new();
        for e in b.episodes(&ids)? {
            episodes.entry(e.series).or_default().push(e);
        }
        let mut c = app.db.get();
        let tx = c.transaction()?;
        for s in chunk {
            put_episodes(&tx, &l, s.id, episodes.get(&s.id).map_or(&[], |v| v))?;
            tx.execute(
                "UPDATE titles SET loaded = ? WHERE library_id = ? AND kind = 'series' AND id = ?",
                params![state(s), id, s.id],
            )?;
        }
        tx.commit()?;
        drop(c);
        app.emit("titles", json!({ "library": id }));
    }

    let movies = b.movies(None)?;
    let mut c = app.db.get();
    let tx = c.transaction()?;
    for m in &movies {
        put_movie(&tx, &l, m)?;
    }
    drop_gone(&tx, l.id, "movies", movies.iter().map(|m| m.id))?;
    adopt(&tx, &l)?;
    tx.commit()?;
    drop(c);
    app.emit("titles", json!({ "library": id }));
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn put_title(
    tx: &Transaction,
    l: &Library,
    kind: &str,
    id: i64,
    title: &str,
    year: &str,
    folder: Option<String>,
    poster: &Option<String>,
    files: i64,
    missing: i64,
) -> Result<()> {
    tx.prepare_cached(
        "INSERT INTO titles (library_id, kind, id, title, year, folder, poster, files, missing)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
         ON CONFLICT DO UPDATE SET title = ?4, year = ?5, folder = ?6, poster = ?7, files = ?8, missing = ?9",
    )?
    .execute(params![
        l.id,
        kind,
        id,
        title,
        year.get(..4).and_then(|y| y.parse::<i64>().ok()),
        folder.map(|f| f.trim_end_matches('/').to_owned()),
        poster,
        files,
        missing
    ])?;
    Ok(())
}

fn drop_gone(tx: &Transaction, library: i64, kind: &str, ids: impl Iterator<Item = i64>) -> Result<()> {
    let ids = serde_json::to_string(&ids.collect::<Vec<_>>())?;
    tx.execute(
        "DELETE FROM titles WHERE library_id = ? AND kind = ? AND id NOT IN (SELECT value FROM json_each(?))",
        params![library, kind, ids],
    )?;
    tx.execute(
        "UPDATE subtitles SET listed = 0 WHERE library_id = ? AND kind = ? AND title_id NOT IN (SELECT value FROM json_each(?))",
        params![library, kind, ids],
    )?;
    forget_unused(tx, library)
}

/// Subtitles that are gone stay only if there is something to tell about them.
fn forget_unused(tx: &Transaction, library: i64) -> Result<()> {
    tx.execute(
        "DELETE FROM subtitles WHERE library_id = ? AND listed = 0
             AND NOT EXISTS (SELECT 1 FROM results WHERE subtitle_id = subtitles.id)
             AND NOT EXISTS (SELECT 1 FROM tasks WHERE subtitle_id = subtitles.id AND state IN ('queued', 'running'))",
        [library],
    )?;
    Ok(())
}

fn put_episodes(tx: &Transaction, l: &Library, series: i64, episodes: &[Episode]) -> Result<()> {
    tx.execute(
        "UPDATE subtitles SET listed = 0 WHERE library_id = ? AND kind = 'series' AND title_id = ?",
        params![l.id, series],
    )?;
    for e in episodes {
        let place = Place { kind: "series", title: series, episode: Some((e.id, e.season, e.episode)), name: &e.title };
        put_subtitles(tx, l, &place, &e.path, &e.subtitles)?;
    }
    forget_unused(tx, l.id)
}

fn put_movie(tx: &Transaction, l: &Library, m: &Movie) -> Result<()> {
    let folder = l.to_local(&m.path).and_then(|p| Some(p.rsplit_once('/')?.0.to_owned()));
    let missing = m.missing.len() as i64;
    put_title(tx, l, "movies", m.id, &m.title, &m.year, folder, &m.poster, !m.path.is_empty() as i64, missing)?;
    tx.execute(
        "UPDATE subtitles SET listed = 0 WHERE library_id = ? AND kind = 'movies' AND title_id = ?",
        params![l.id, m.id],
    )?;
    let place = Place { kind: "movies", title: m.id, episode: None, name: &m.title };
    put_subtitles(tx, l, &place, &m.path, &m.subtitles)?;
    forget_unused(tx, l.id)
}

struct Place<'a> {
    kind: &'static str,
    title: i64,
    episode: Option<(i64, i64, i64)>,
    name: &'a str,
}

fn put_subtitles(tx: &Transaction, l: &Library, place: &Place, video: &str, subtitles: &[Subtitle]) -> Result<()> {
    let Some(video) = l.to_local(video) else { return Ok(()) };
    for s in subtitles {
        let Some(path) = s.path.as_deref().and_then(|p| l.to_local(p)) else { continue };
        let (id, season, episode) = place.episode.map_or((None, None, None), |(a, b, c)| (Some(a), Some(b), Some(c)));
        tx.prepare_cached(
            "INSERT INTO subtitles (library_id, path, video, kind, title_id, episode_id, season, episode, name, language, flag, listed)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, 1)
             ON CONFLICT DO UPDATE SET video = ?3, kind = ?4, title_id = ?5, episode_id = ?6, season = ?7, episode = ?8,
                 name = ?9, language = ?10, flag = ?11, listed = 1",
        )?
        .execute(params![
            l.id, path, video, place.kind, place.title, id, season, episode, place.name, s.language.code2, flag(&s.language)
        ])?;
    }
    Ok(())
}

fn flag(l: &Language) -> &'static str {
    match (l.forced, l.hi) {
        (true, _) => "forced",
        (_, true) => "hi",
        _ => "",
    }
}

/// Links subtitles that were synced before their show or movie was known, by the folder they are in.
pub fn adopt(c: &Connection, l: &Library) -> Result<()> {
    c.execute(
        "UPDATE subtitles SET (kind, title_id) = (
             SELECT kind, id FROM titles t WHERE t.library_id = subtitles.library_id AND t.folder <> ''
                 AND substr(subtitles.path, 1, length(t.folder) + 1) = t.folder || '/' ORDER BY length(t.folder) DESC LIMIT 1)
         WHERE library_id = ? AND title_id IS NULL",
        [l.id],
    )?;
    Ok(())
}

static NUMBER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\bS(\d{1,4})E(\d{1,4})\b").unwrap());

/// The row for a subtitle, made from its file name if Bazarr's list doesn't have it yet.
pub fn subtitle_id(c: &Connection, l: &Library, video: &str, path: &str) -> Result<i64> {
    let found = c
        .query_row("SELECT id FROM subtitles WHERE library_id = ? AND path = ?", params![l.id, path], |r| r.get(0))
        .optional()?;
    if let Some(id) = found {
        c.execute("UPDATE subtitles SET video = ? WHERE id = ?", params![video, id])?;
        return Ok(id);
    }
    let base = Path::new(video).file_stem().unwrap_or_default().to_string_lossy();
    let (language, flag) = language_of(path);
    let number = |i: usize| NUMBER.captures(&base).and_then(|c| c[i].parse::<i64>().ok());
    c.execute(
        "INSERT INTO subtitles (library_id, path, video, season, episode, name, language, flag, listed)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, 1)",
        params![l.id, path, video, number(1), number(2), base, language, flag],
    )?;
    let id = c.last_insert_rowid();
    adopt(c, l)?;
    Ok(id)
}

/// Language and flag from a name such as "Film.en.hi.srt".
fn language_of(path: &str) -> (String, &'static str) {
    let name = path.rsplit('/').next().unwrap_or(path);
    let mut parts = name.rsplit('.').skip(1).peekable();
    let flag = match parts.peek() {
        Some(&"forced") => "forced",
        Some(&("hi" | "sdh" | "cc")) => "hi",
        _ => "",
    };
    if !flag.is_empty() {
        parts.next();
    }
    let code = parts.next().unwrap_or("");
    let is_code = (2..=3).contains(&code.split('-').next().unwrap_or("").len())
        && code.bytes().all(|b| b.is_ascii_alphabetic() || b == b'-');
    (if is_code { code.to_owned() } else { "?".into() }, flag)
}

// ---- what the pages show ----

pub fn titles(app: &App, library: i64, kind: &str) -> Result<Vec<Value>> {
    let c = app.db.get();
    #[derive(Default)]
    struct Sum {
        counts: serde_json::Map<String, Value>,
        synced: Option<i64>,
        languages: Vec<String>,
    }
    let mut sums: HashMap<i64, Sum> = HashMap::new();
    let mut q = c.prepare_cached(
        "SELECT title_id, status, count(*), max(synced), group_concat(DISTINCT language) FROM subtitles
         WHERE library_id = ? AND kind = ? AND listed = 1 GROUP BY title_id, status",
    )?;
    let mut rows = q.query(params![library, kind])?;
    while let Some(r) = rows.next()? {
        let sum = sums.entry(r.get(0)?).or_default();
        sum.counts.insert(r.get(1)?, r.get::<_, i64>(2)?.into());
        sum.synced = sum.synced.max(r.get(3)?);
        for l in r.get::<_, String>(4)?.split(',') {
            if !sum.languages.iter().any(|x| x == l) {
                sum.languages.push(l.to_owned());
            }
        }
    }
    let mut q = c.prepare_cached(
        "SELECT id, title, year, files, missing, poster IS NOT NULL FROM titles WHERE library_id = ? AND kind = ?",
    )?;
    let rows = q.query_map(params![library, kind], |r| {
        let id: i64 = r.get(0)?;
        let Sum { counts, synced, languages } = sums.remove(&id).unwrap_or_default();
        Ok(json!({
            "id": id, "title": r.get::<_, String>(1)?, "year": r.get::<_, Option<i64>>(2)?,
            "files": r.get::<_, i64>(3)?, "missing": r.get::<_, i64>(4)?, "poster": r.get::<_, bool>(5)?,
            "counts": counts, "synced": synced, "languages": languages,
        }))
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}

#[derive(Serialize)]
struct Entry {
    id: Option<i64>,
    season: Option<i64>,
    episode: Option<i64>,
    name: String,
    missing: Vec<Language>,
    /// Languages of the tracks inside the video.
    inside: Vec<String>,
    subtitles: Vec<Value>,
}

/// A show or movie with all its subtitles. Asks Bazarr, and falls back to what is known when it doesn't answer.
pub fn detail(app: &App, l: &Library, kind: &str, id: i64) -> Result<Value> {
    let fresh = if kind == "series" {
        Bazarr::of(l).episodes(&[id]).and_then(|mut episodes| {
            episodes.sort_by_key(|e| (e.season, e.episode));
            let mut c = app.db.get();
            let tx = c.transaction()?;
            put_episodes(&tx, l, id, &episodes)?;
            tx.commit()?;
            Ok(episodes
                .into_iter()
                .map(|e| entry(Some((e.id, e.season, e.episode)), e.title, e.missing, &e.subtitles))
                .collect::<Vec<_>>())
        })
    } else {
        Bazarr::of(l).movies(Some(id)).and_then(|movies| {
            let mut c = app.db.get();
            let tx = c.transaction()?;
            for m in &movies {
                put_movie(&tx, l, m)?;
            }
            tx.commit()?;
            Ok(movies.into_iter().map(|m| entry(None, m.title, m.missing, &m.subtitles)).collect())
        })
    };
    let (mut entries, error) = match fresh {
        Ok(entries) => (entries, None),
        Err(e) => (Vec::new(), Some(format!("{e:#}"))),
    };

    let c = app.db.get();
    let title = c
        .query_row(
            "SELECT title, year, folder, poster IS NOT NULL, files, missing FROM titles WHERE library_id = ? AND kind = ? AND id = ?",
            params![l.id, kind, id],
            |r| {
                Ok(json!({
                    "id": id, "kind": kind, "title": r.get::<_, String>(0)?, "year": r.get::<_, Option<i64>>(1)?,
                    "folder": r.get::<_, Option<String>>(2)?, "poster": r.get::<_, bool>(3)?,
                    "files": r.get::<_, i64>(4)?, "missing": r.get::<_, i64>(5)?,
                }))
            },
        )
        .optional()?
        .ok_or_else(|| anyhow!("this title is no longer in Bazarr"))?;
    let mut q = c.prepare_cached(&format!(
        "{SUBTITLE} WHERE s.library_id = ? AND s.kind = ? AND s.title_id = ? AND s.listed = 1 ORDER BY s.season, s.episode, s.language, s.flag"
    ))?;
    let mut rows = q.query(params![l.id, kind, id])?;
    while let Some(r) = rows.next()? {
        let (episode_id, season, episode): (Option<i64>, Option<i64>, Option<i64>) =
            (r.get("episode_id")?, r.get("season")?, r.get("episode")?);
        let same = |e: &Entry| kind == "movies" || (e.season, e.episode) == (season, episode);
        let at = match entries.iter().position(same) {
            Some(at) => at,
            None => {
                let name = r.get("name")?;
                entries.push(Entry {
                    id: episode_id,
                    season,
                    episode,
                    name,
                    missing: vec![],
                    inside: vec![],
                    subtitles: vec![],
                });
                entries.len() - 1
            }
        };
        entries[at].subtitles.push(subtitle_row(r)?);
    }
    Ok(json!({ "title": title, "entries": entries, "error": error, "mapped": title["folder"].is_string() }))
}

fn entry(number: Option<(i64, i64, i64)>, name: String, missing: Vec<Language>, subtitles: &[Subtitle]) -> Entry {
    Entry {
        id: number.map(|n| n.0),
        season: number.map(|n| n.1),
        episode: number.map(|n| n.2),
        name,
        missing,
        inside: subtitles.iter().filter(|s| s.path.is_none()).map(|s| s.language.code2.clone()).collect(),
        subtitles: Vec::new(),
    }
}

pub const SUBTITLE: &str = "SELECT s.*, t.title AS title, l.name AS library FROM subtitles s
    JOIN libraries l ON l.id = s.library_id
    LEFT JOIN titles t ON t.library_id = s.library_id AND t.kind = s.kind AND t.id = s.title_id";

pub fn subtitle_row(r: &rusqlite::Row) -> rusqlite::Result<Value> {
    let path: String = r.get("path")?;
    Ok(json!({
        "id": r.get::<_, i64>("id")?,
        "library_id": r.get::<_, i64>("library_id")?,
        "library": r.get::<_, String>("library")?,
        "kind": r.get::<_, Option<String>>("kind")?,
        "title_id": r.get::<_, Option<i64>>("title_id")?,
        "title": r.get::<_, Option<String>>("title")?,
        "season": r.get::<_, Option<i64>>("season")?,
        "episode": r.get::<_, Option<i64>>("episode")?,
        "name": r.get::<_, String>("name")?,
        "file": path.rsplit('/').next(),
        "path": path,
        "language": r.get::<_, String>("language")?,
        "flag": r.get::<_, String>("flag")?,
        "listed": r.get::<_, bool>("listed")?,
        "status": r.get::<_, String>("status")?,
        "method": r.get::<_, Option<String>>("method")?,
        "error": r.get::<_, Option<f64>>("error")?,
        "was": r.get::<_, Option<f64>>("was")?,
        "synced": r.get::<_, Option<i64>>("synced")?,
    }))
}

/// Updates what is known about one episode or movie and returns its subtitles as (language, flag, path here).
pub fn reload(app: &App, l: &Library, item: Item) -> Result<Vec<(String, &'static str, String)>> {
    let b = Bazarr::of(l);
    let mut found = Vec::new();
    let mut keep = |subtitles: &[Subtitle]| {
        for s in subtitles {
            if let Some(path) = s.path.as_deref().and_then(|p| l.to_local(p)) {
                found.push((s.language.code2.clone(), flag(&s.language), path));
            }
        }
    };
    match item {
        Item::Series { episode, .. } => {
            for e in b.episode(episode)? {
                keep(&e.subtitles);
                let place = Place {
                    kind: "series",
                    title: e.series,
                    episode: Some((e.id, e.season, e.episode)),
                    name: &e.title,
                };
                let mut c = app.db.get();
                let tx = c.transaction()?;
                put_subtitles(&tx, l, &place, &e.path, &e.subtitles)?;
                tx.commit()?;
            }
        }
        Item::Movies { movie } => {
            for m in b.movies(Some(movie))? {
                keep(&m.subtitles);
                let mut c = app.db.get();
                let tx = c.transaction()?;
                put_movie(&tx, l, &m)?;
                tx.commit()?;
            }
        }
    }
    Ok(found)
}

/// A poster from the cache, or from Bazarr, or from Sonarr or Radarr. An empty file remembers that there is none.
pub fn poster(app: &App, l: &Library, kind: &str, id: i64) -> Result<Option<Vec<u8>>> {
    let folder = app.folder("posters");
    let file = folder.join(format!("{}-{kind}-{id}", l.id));
    let age = fs::metadata(&file).and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).map(|d| d.as_secs());
    if let Some(age) = age {
        let picture = fs::read(&file)?;
        if age < if picture.is_empty() { 3600 } else { 30 * 86400 } {
            return Ok(Some(picture).filter(|p| !p.is_empty()));
        }
    }
    let path: Option<String> = app
        .db
        .get()
        .query_row(
            "SELECT poster FROM titles WHERE library_id = ? AND kind = ? AND id = ?",
            params![l.id, kind, id],
            |r| r.get(0),
        )
        .optional()?
        .flatten();
    let arr = if kind == "series" { &l.sonarr } else { &l.radarr };
    let mut picture = None;
    if !arr.url.is_empty() {
        picture = bazarr::arr_poster(arr, id).unwrap_or(None);
    }
    if let (None, Some(path)) = (&picture, path) {
        picture = Bazarr::of(l).poster(&path)?;
    }
    fs::create_dir_all(&folder)?;
    fs::write(&file, picture.as_deref().unwrap_or(&[]))?;
    Ok(picture)
}

// ---- setting up a library ----

/// Finds where Bazarr's folders are in this container, by looking for the same show and movie folders under /media.
pub fn suggest_folders(paths: &[String], root: &Path) -> Vec<(String, Option<String>)> {
    let mut samples: Vec<(String, Vec<String>)> = Vec::new();
    for p in paths {
        let Some((parent, name)) = p.trim_end_matches('/').rsplit_once('/') else { continue };
        let parent = if parent.is_empty() { "/" } else { parent };
        match samples.iter_mut().find(|(k, _)| k == parent) {
            Some((_, names)) if names.len() < 8 => names.push(name.to_owned()),
            Some(_) => {}
            None => samples.push((parent.to_owned(), vec![name.to_owned()])),
        }
    }
    samples.truncate(12);
    let mut found: Vec<(usize, Option<String>)> = vec![(0, None); samples.len()];
    let mut level = vec![root.to_owned()];
    let mut seen = 0;
    for _ in 0..5 {
        let mut next = Vec::new();
        for dir in level {
            seen += 1;
            if seen > 3000 {
                break;
            }
            for (i, (parent, names)) in samples.iter().enumerate() {
                let here = names.iter().filter(|n| dir.join(n).is_dir()).count();
                // the same folder name counts for something when two places have equally many shows
                let same_name = dir.file_name().is_some_and(|n| parent.ends_with(&*n.to_string_lossy()));
                let score = here * 2 + (here > 0 && same_name) as usize;
                if here * 2 >= names.len() && score > found[i].0 {
                    found[i] = (score, Some(dir.to_string_lossy().replace('\\', "/")));
                }
            }
            let folders = fs::read_dir(&dir).into_iter().flatten().flatten();
            next.extend(folders.filter(|e| e.file_type().is_ok_and(|t| t.is_dir())).map(|e| e.path()));
        }
        level = next;
    }
    samples.into_iter().zip(found).map(|((parent, _), (_, here))| (parent, here)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn languages_in_file_names() {
        assert_eq!(language_of("/a/Film (2020).en.srt"), ("en".into(), ""));
        assert_eq!(language_of("/a/Film.pt-BR.hi.srt"), ("pt-BR".into(), "hi"));
        assert_eq!(language_of("/a/Film.en.forced.srt"), ("en".into(), "forced"));
        assert_eq!(language_of("/a/Show.S01E01.srt").0, "?");
    }

    #[test]
    fn finds_folders_by_their_shows() {
        let dir = tempfile::tempdir().unwrap();
        for f in ["TV/1080p/Show A", "TV/1080p/Show B", "TV/4K/Show A", "Movies/Film (2020)"] {
            fs::create_dir_all(dir.path().join(f)).unwrap();
        }
        let paths = ["/tv/Show A", "/tv/Show B", "/movies/Film (2020)", "/anime/Other"].map(str::to_owned);
        let got = suggest_folders(&paths, dir.path());
        let root = dir.path().to_string_lossy().replace('\\', "/");
        assert_eq!(got[0], ("/tv".into(), Some(format!("{root}/TV/1080p"))));
        assert_eq!(got[1], ("/movies".into(), Some(format!("{root}/Movies"))));
        assert_eq!(got[2], ("/anime".into(), None));
    }
}
