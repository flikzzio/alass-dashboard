//! A library is one Bazarr with its shows and movies, and where its folders are in this container.

use crate::db::{Db, now};
use anyhow::{Result, ensure};
use rusqlite::{OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default)]
pub struct Library {
    pub id: i64,
    pub name: String,
    pub slug: String,
    pub url: String,
    pub api_key: String,
    pub folders: Vec<(String, String)>,
    pub sonarr: Server,
    pub radarr: Server,
    pub added: i64,
    pub refreshed: i64,
    pub error: Option<String>,
}

/// Sonarr and Radarr are only asked for posters.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct Server {
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub api_key: String,
}

/// What the settings page sends. An empty key keeps the one that is stored.
#[derive(Deserialize)]
pub struct Form {
    pub name: String,
    pub url: String,
    #[serde(default)]
    pub api_key: String,
    #[serde(default)]
    pub folders: Vec<(String, String)>,
    #[serde(default)]
    pub sonarr: Server,
    #[serde(default)]
    pub radarr: Server,
}

/// What the browser gets to see: never the keys.
#[derive(Serialize)]
pub struct View {
    id: i64,
    name: String,
    slug: String,
    url: String,
    folders: Vec<(String, String)>,
    sonarr_url: String,
    radarr_url: String,
    has_sonarr_key: bool,
    has_radarr_key: bool,
    refreshed: i64,
    pub refreshing: bool,
    error: Option<String>,
}

impl From<Library> for View {
    fn from(l: Library) -> Self {
        View {
            id: l.id,
            name: l.name,
            slug: l.slug,
            url: l.url,
            folders: l.folders,
            has_sonarr_key: !l.sonarr.api_key.is_empty(),
            has_radarr_key: !l.radarr.api_key.is_empty(),
            sonarr_url: l.sonarr.url,
            radarr_url: l.radarr.url,
            refreshed: l.refreshed,
            refreshing: false,
            error: l.error,
        }
    }
}

const COLUMNS: &str = "SELECT id, name, slug, url, api_key, folders, sonarr_url, sonarr_key, radarr_url, radarr_key, \
                       added, refreshed, error FROM libraries";

fn read(r: &Row) -> rusqlite::Result<Library> {
    Ok(Library {
        id: r.get(0)?,
        name: r.get(1)?,
        slug: r.get(2)?,
        url: r.get(3)?,
        api_key: r.get(4)?,
        folders: serde_json::from_str(&r.get::<_, String>(5)?).unwrap_or_default(),
        sonarr: Server { url: r.get(6)?, api_key: r.get(7)? },
        radarr: Server { url: r.get(8)?, api_key: r.get(9)? },
        added: r.get(10)?,
        refreshed: r.get(11)?,
        error: r.get(12)?,
    })
}

pub fn all(db: &Db) -> Result<Vec<Library>> {
    let c = db.get();
    let mut q = c.prepare_cached(&format!("{COLUMNS} ORDER BY id"))?;
    Ok(q.query_map([], read)?.collect::<Result<_, _>>()?)
}

pub fn get(db: &Db, id: i64) -> Result<Option<Library>> {
    Ok(db.get().query_row(&format!("{COLUMNS} WHERE id = ?"), [id], read).optional()?)
}

pub fn by_slug(db: &Db, slug: &str) -> Result<Option<Library>> {
    Ok(db.get().query_row(&format!("{COLUMNS} WHERE slug = ?"), [slug], read).optional()?)
}

pub fn save(db: &Db, id: Option<i64>, form: Form) -> Result<i64> {
    let name = form.name.trim();
    ensure!(!name.is_empty(), "Give the library a name");
    let url = clean_url(&form.url)?;
    ensure!(!url.is_empty(), "Enter Bazarr's address");
    let folders: Vec<(String, String)> = form
        .folders
        .iter()
        .map(|(a, b)| (clean_folder(a), clean_folder(b)))
        .filter(|(a, b)| !a.is_empty() && !b.is_empty())
        .collect();
    let folders = serde_json::to_string(&folders)?;
    let (sonarr, radarr) = (clean_url(&form.sonarr.url)?, clean_url(&form.radarr.url)?);
    let c = db.get();
    if let Some(id) = id {
        c.execute(
            "UPDATE libraries SET name = ?2, url = ?3, api_key = coalesce(nullif(?4, ''), api_key), folders = ?5,
                 sonarr_url = ?6, sonarr_key = CASE ?6 WHEN '' THEN '' ELSE coalesce(nullif(?7, ''), sonarr_key) END,
                 radarr_url = ?8, radarr_key = CASE ?8 WHEN '' THEN '' ELSE coalesce(nullif(?9, ''), radarr_key) END,
                 refreshed = 0, error = NULL WHERE id = ?1",
            params![
                id,
                name,
                url,
                form.api_key.trim(),
                folders,
                sonarr,
                form.sonarr.api_key.trim(),
                radarr,
                form.radarr.api_key.trim()
            ],
        )?;
        // the folders may have changed, so every episode list has to be read again
        c.execute("UPDATE titles SET loaded = NULL WHERE library_id = ?", [id])?;
        return Ok(id);
    }
    ensure!(!form.api_key.trim().is_empty(), "Enter Bazarr's API key");
    let taken = |s: &str| -> rusqlite::Result<bool> {
        c.query_row("SELECT EXISTS (SELECT 1 FROM libraries WHERE slug = ?)", [s], |r| r.get(0))
    };
    let wanted = slug(name);
    let mut slug = wanted.clone();
    let mut n = 2;
    while taken(&slug)? {
        slug = format!("{wanted}-{n}");
        n += 1;
    }
    c.execute(
        "INSERT INTO libraries (id, name, slug, url, api_key, folders, sonarr_url, sonarr_key, radarr_url, radarr_key, added)
         VALUES (1 + max((SELECT ifnull(max(id), 0) FROM libraries),
                         ifnull((SELECT CAST(value AS INTEGER) FROM settings WHERE key = 'last_library'), 0)),
             ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        params![name, slug, url, form.api_key.trim(), folders, sonarr, form.sonarr.api_key.trim(), radarr, form.radarr.api_key.trim(), now()],
    )?;
    Ok(c.last_insert_rowid())
}

/// Deletes a library with everything known about it. Its number is never given to another one, because browsers keep the
/// posters they have loaded under it.
pub fn delete(db: &Db, id: i64) -> Result<()> {
    let mut c = db.get();
    let tx = c.transaction()?;
    tx.execute("DELETE FROM libraries WHERE id = ?", [id])?;
    tx.execute(
        "INSERT INTO settings VALUES ('last_library', ?1)
         ON CONFLICT DO UPDATE SET value = max(CAST(value AS INTEGER), ?1)",
        [id],
    )?;
    tx.commit()?;
    Ok(())
}

fn slug(name: &str) -> String {
    let words: Vec<String> = name
        .to_lowercase()
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_owned)
        .collect();
    if words.is_empty() { "library".into() } else { words.join("-") }
}

pub fn clean_url(url: &str) -> Result<String> {
    let url = url.trim().trim_end_matches('/');
    if url.is_empty() {
        return Ok(String::new());
    }
    let url = if url.contains("://") { url.to_owned() } else { format!("http://{url}") };
    ensure!(
        url.starts_with("http://") || url.starts_with("https://"),
        "The address has to start with http:// or https://"
    );
    Ok(url)
}

fn clean_folder(path: &str) -> String {
    let path = path.trim();
    let short = path.trim_end_matches('/');
    if short.is_empty() && !path.is_empty() { "/".into() } else { short.into() }
}

impl Library {
    /// Where a path from Bazarr is in this container. None when no folder covers it.
    pub fn to_local(&self, path: &str) -> Option<String> {
        if path.split('/').any(|part| part == "..") {
            return None;
        }
        if self.folders.is_empty() {
            return Some(path.to_owned());
        }
        swap(path, self.folders.iter().map(|(a, b)| (a.as_str(), b.as_str())))
    }

    pub fn to_remote(&self, path: &str) -> String {
        swap(path, self.folders.iter().map(|(a, b)| (b.as_str(), a.as_str()))).unwrap_or_else(|| path.to_owned())
    }
}

/// Swaps the longest matching folder at the start of a path. /data/TV does not match /data/TV-4K.
fn swap<'a>(path: &str, folders: impl Iterator<Item = (&'a str, &'a str)>) -> Option<String> {
    folders
        .filter_map(|(from, to)| {
            let rest = path.strip_prefix(from.trim_end_matches('/'))?;
            (rest.is_empty() || rest.starts_with('/')).then_some((from.len(), to, rest))
        })
        .max_by_key(|(len, ..)| *len)
        .map(|(_, to, rest)| format!("{}{rest}", to.trim_end_matches('/')))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn library(folders: &[(&str, &str)]) -> Library {
        Library { folders: folders.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect(), ..Default::default() }
    }

    #[test]
    fn maps_folders_both_ways() {
        let l = library(&[("/tv", "/media/TV"), ("/tv/kids", "/kids"), ("/tv-4k", "/media/4K")]);
        assert_eq!(l.to_local("/tv/Show/a.mkv").as_deref(), Some("/media/TV/Show/a.mkv"));
        assert_eq!(l.to_local("/tv/kids/a.mkv").as_deref(), Some("/kids/a.mkv"));
        assert_eq!(l.to_local("/tv-4k/a.mkv").as_deref(), Some("/media/4K/a.mkv"));
        assert_eq!(l.to_local("/tv-old/a.mkv"), None);
        assert_eq!(l.to_remote("/kids/a.mkv"), "/tv/kids/a.mkv");
    }

    #[test]
    fn never_leaves_the_mapped_folders() {
        let l = library(&[("/tv", "/media/TV")]);
        assert_eq!(l.to_local("/tv/../etc/passwd"), None);
        assert_eq!(l.to_local("/etc/passwd"), None);
        assert_eq!(library(&[]).to_local("/a/../b"), None);
    }

    #[test]
    fn root_folder() {
        assert_eq!(library(&[("/", "/media")]).to_local("/tv/a.mkv").as_deref(), Some("/media/tv/a.mkv"));
    }

    #[test]
    fn saving_keeps_a_key_that_was_left_empty() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("t.db")).unwrap();
        let form = |name: &str, key: &str| Form {
            name: name.into(),
            url: "bazarr:6767/".into(),
            api_key: key.into(),
            folders: vec![("/tv/".into(), "/media/TV".into())],
            sonarr: Default::default(),
            radarr: Default::default(),
        };
        assert!(save(&db, None, form("4K Films", "")).is_err());
        let id = save(&db, None, form("4K Films", "secret")).unwrap();
        save(&db, Some(id), form("4K", "")).unwrap();
        let l = get(&db, id).unwrap().unwrap();
        assert_eq!((l.api_key.as_str(), l.url.as_str(), l.slug.as_str()), ("secret", "http://bazarr:6767", "4k-films"));
        assert_eq!(l.folders, [("/tv".into(), "/media/TV".into())]);
        let other = save(&db, None, form("4k films", "x")).unwrap();
        assert_eq!(get(&db, other).unwrap().unwrap().slug, "4k-films-2");
        // a new library must not be taken for a deleted one
        delete(&db, id).unwrap();
        delete(&db, other).unwrap();
        delete(&db, id).unwrap();
        assert_eq!(save(&db, None, form("New", "x")).unwrap(), other + 1);
    }
}
