//! File writes that can't leave a half-written subtitle behind.

use serde::{Deserialize, Serialize};
use std::{
    fs, io,
    io::Write,
    path::Path,
    time::{Duration, UNIX_EPOCH},
};
use tempfile::NamedTempFile;

/// Replaces a file in one step: the data goes to a temporary file in the same folder, which is then renamed over the
/// original. Owner and permissions are kept, and a symlink stays a symlink.
pub fn replace(path: &Path, data: &[u8]) -> io::Result<()> {
    let target = fs::canonicalize(path).unwrap_or_else(|_| path.to_owned());
    let tmp = beside(&target, data)?;
    match fs::metadata(&target) {
        Ok(old) => keep_owner(tmp.path(), &old)?,
        Err(_) => default_mode(tmp.path())?,
    }
    tmp.as_file().sync_all()?;
    tmp.persist(&target).map_err(|e| e.error)?;
    sync_folder(&target);
    Ok(())
}

fn beside(target: &Path, data: &[u8]) -> io::Result<NamedTempFile> {
    let dir = target.parent().ok_or_else(|| io::Error::other("not a file path"))?;
    let mut tmp = tempfile::Builder::new().prefix(".sync-").suffix(".tmp").tempfile_in(dir)?;
    tmp.write_all(data)?;
    Ok(tmp)
}

/// Deletes the temporary files that a crash has left in a folder. Nothing may be writing there yet.
pub fn remove_leftovers(folder: &Path) {
    let ours = |name: &str| {
        let random = name.strip_prefix(".sync-").and_then(|n| n.strip_suffix(".tmp"));
        random
            .or(name.strip_prefix(".model-"))
            .is_some_and(|r| r.len() == 6 && r.bytes().all(|b| b.is_ascii_alphanumeric()))
    };
    for entry in fs::read_dir(folder).into_iter().flatten().flatten() {
        if entry.file_name().to_str().is_some_and(ours) {
            match fs::remove_file(entry.path()) {
                Ok(()) => println!("removed {}, a crash had left it behind", entry.path().display()),
                Err(e) => eprintln!("could not remove {}: {e}", entry.path().display()),
            }
        }
    }
}

/// Fails if no file could be put next to this one.
pub fn check_folder(file: &Path) -> io::Result<()> {
    beside(file, b"").map(drop)
}

fn sync_folder(_file: &Path) {
    #[cfg(unix)]
    let _ = _file.parent().map(|d| fs::File::open(d).and_then(|d| d.sync_all()));
}

/// A subtitle as it was before something else may delete it: the name of its backup, and what makes the restored file
/// the same version as the original.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Kept {
    pub backup: String,
    #[serde(flatten)]
    pub stamp: Stamp,
    pub mode: Option<u32>,
}

impl Kept {
    pub fn of(path: &Path, folder: &Path) -> io::Result<Self> {
        let stamp = stamp(path)?;
        #[cfg(unix)]
        let mode = Some(std::os::unix::fs::MetadataExt::mode(&fs::metadata(path)?) & 0o777);
        #[cfg(not(unix))]
        let mode = None;
        Ok(Kept { backup: back_up(path, folder)?, stamp, mode })
    }

    /// Puts the file back if it is missing, and tells whether it had to. A file that has turned up there in the
    /// meantime is never overwritten. The old date stays, so the file doesn't look like a new download.
    pub fn put_back(&self, path: &Path, folder: &Path) -> io::Result<bool> {
        if path.exists() {
            return Ok(false);
        }
        let tmp = beside(path, &fs::read(folder.join(&self.backup))?)?;
        default_mode(tmp.path())?;
        #[cfg(unix)]
        if let Some(mode) = self.mode {
            fs::set_permissions(tmp.path(), std::os::unix::fs::PermissionsExt::from_mode(mode))?;
        }
        tmp.as_file().set_modified(UNIX_EPOCH + Duration::from_millis(self.stamp.modified.max(0) as u64))?;
        tmp.as_file().sync_all()?;
        let put = match tmp.persist_noclobber(path) {
            Ok(_) => true,
            Err(e) if path.exists() => {
                drop(e);
                false
            }
            // some network and pooled file systems can't do that in one step
            Err(e) => e.file.persist(path).map(|_| true).map_err(|e| e.error)?,
        };
        sync_folder(path);
        Ok(put)
    }
}

#[cfg(unix)]
fn keep_owner(tmp: &Path, old: &fs::Metadata) -> io::Result<()> {
    use std::os::unix::fs::MetadataExt;
    // the permissions first, as only the owner may change them
    fs::set_permissions(tmp, old.permissions())?;
    // changing the owner needs privileges we may not have; the content matters more
    let _ = std::os::unix::fs::chown(tmp, Some(old.uid()), Some(old.gid()));
    Ok(())
}

#[cfg(unix)]
fn default_mode(tmp: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let mask = unsafe {
        let m = libc::umask(0o022);
        libc::umask(m);
        m as u32
    };
    fs::set_permissions(tmp, fs::Permissions::from_mode(0o666 & !mask))
}

#[cfg(not(unix))]
fn keep_owner(_: &Path, _: &fs::Metadata) -> io::Result<()> {
    Ok(())
}

#[cfg(not(unix))]
fn default_mode(_: &Path) -> io::Result<()> {
    Ok(())
}

/// Identifies a version of a file, to notice when something else has changed it.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
pub struct Stamp {
    pub size: u64,
    /// Milliseconds since 1970.
    pub modified: i64,
}

pub fn stamp(path: &Path) -> io::Result<Stamp> {
    let m = fs::metadata(path)?;
    let modified = m.modified()?.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64);
    Ok(Stamp { size: m.len(), modified })
}

/// Copies a file into the backup folder and returns the name it got there.
pub fn back_up(path: &Path, folder: &Path) -> io::Result<String> {
    fs::create_dir_all(folder)?;
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let data = fs::read(path)?;
    let mut id = [0u8; 8];
    getrandom::fill(&mut id).map_err(|e| io::Error::other(e.to_string()))?;
    let id = u64::from_le_bytes(id);
    let mut keep = name.len().min(200);
    while !name.is_char_boundary(name.len() - keep) {
        keep -= 1;
    }
    let stored = format!("{id:016x}.{}", &name[name.len() - keep..]);
    replace(&folder.join(&stored), &data)?;
    Ok(stored)
}

/// What a subtitle's name adds to the name of its video: "Film.en.hi.srt" is English for the hearing impaired.
/// "Film.srt" and "Film.hi.srt" don't tell their language, that is how Bazarr names files when it leaves it out.
pub fn language_of(subtitle: &str, video: &str) -> (Option<String>, &'static str) {
    let file = |p: &str| p.rsplit(['/', '\\']).next().unwrap_or_default().to_owned();
    let stem = |f: String| f.rsplit_once('.').map(|(s, _)| s.to_owned()).unwrap_or(f);
    let (name, video) = (stem(file(subtitle)), stem(file(video)));
    let added = match name.strip_prefix(&video) {
        Some(rest) if rest.is_empty() || rest.starts_with('.') => rest,
        _ => name.find('.').map_or("", |i| &name[i..]),
    };
    let mut parts: Vec<&str> = added.split('.').skip(1).collect();
    let flag = match parts.last().map(|p| p.to_lowercase()).as_deref() {
        Some("forced") => "forced",
        Some("hi" | "sdh" | "cc") => "hi",
        _ => "",
    };
    if !flag.is_empty() {
        parts.pop();
    }
    let code = parts.last().filter(|c| {
        (2..=3).contains(&c.split('-').next().unwrap_or_default().len())
            && c.bytes().all(|b| b.is_ascii_alphabetic() || b == b'-')
    });
    (code.map(|c| c.to_string()), flag)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn languages_in_file_names() {
        let of = |s: &str, v: &str| {
            let (language, flag) = language_of(s, v);
            (language.unwrap_or_default(), flag)
        };
        let film = "/m/Film (2020).mkv";
        assert_eq!(of("/m/Film (2020).en.srt", film), ("en".into(), ""));
        assert_eq!(of("/m/Film (2020).pt-BR.hi.srt", film), ("pt-BR".into(), "hi"));
        assert_eq!(of("/m/Film (2020).en.forced.srt", film), ("en".into(), "forced"));
        assert_eq!(of("/m/Film (2020).srt", film), ("".into(), ""));
        assert_eq!(of("/m/Film (2020).hi.srt", film), ("".into(), "hi"));
        // nothing of the video's own name is a language
        let show = "/m/Show.S01E01.WEB.mkv";
        assert_eq!(of("/m/Show.S01E01.WEB.hi.srt", show), ("".into(), "hi"));
        assert_eq!(of("/m/Show.S01E01.WEB.srt", show), ("".into(), ""));
        assert_eq!(of("/m/Show.S01E01.WEB.uk.srt", show), ("uk".into(), ""));
        assert_eq!(
            of("/m/Show - S01E01 [EAC3 5.1][h264]-NTb.hi.srt", "/m/Show - S01E01 [EAC3 5.1][h264]-NTb.mkv").0,
            ""
        );
        assert_eq!(of("/m/Other name.de.srt", film), ("de".into(), ""));
    }

    #[test]
    fn replaces_in_one_step_and_leaves_nothing_behind() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("Show - S01E01.en.srt");
        fs::write(&file, "old").unwrap();
        replace(&file, b"new").unwrap();
        assert_eq!(fs::read(&file).unwrap(), b"new");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn a_failed_replace_leaves_the_original_alone() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("gone").join("a.srt");
        assert!(replace(&file, b"new").is_err());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn removes_only_its_own_leftovers() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.srt");
        fs::write(&file, "old").unwrap();
        for tmp in
            [beside(&file, b"half").unwrap(), tempfile::Builder::new().prefix(".model-").tempfile_in(&dir).unwrap()]
        {
            tmp.keep().unwrap();
        }
        let others = [".sync-notes.tmp", ".sync-abc123.srt", ".syncthing.a.srt.tmp", ".model-large", "a.srt"];
        for name in others {
            fs::write(dir.path().join(name), "").unwrap();
        }
        assert_eq!(fs::read_dir(&dir).unwrap().count(), others.len() + 2);
        remove_leftovers(dir.path());
        assert!(others.iter().all(|name| dir.path().join(name).exists()));
        assert_eq!(fs::read_dir(&dir).unwrap().count(), others.len());
    }

    #[cfg(unix)]
    #[test]
    fn keeps_permissions_and_symlinks() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let (file, link) = (dir.path().join("a.srt"), dir.path().join("b.srt"));
        fs::write(&file, "old").unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o664)).unwrap();
        std::os::unix::fs::symlink(&file, &link).unwrap();
        replace(&link, b"new").unwrap();
        assert!(fs::symlink_metadata(&link).unwrap().is_symlink());
        assert_eq!(fs::read(&file).unwrap(), b"new");
        assert_eq!(fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o664);
    }

    #[test]
    fn a_kept_file_comes_back_as_it_was() {
        let dir = tempfile::tempdir().unwrap();
        let (file, store) = (dir.path().join("a.en.srt"), dir.path().join("backups"));
        fs::write(&file, "old").unwrap();
        fs::File::options()
            .write(true)
            .open(&file)
            .and_then(|f| f.set_modified(UNIX_EPOCH + Duration::from_millis(1_600_000_000_123)))
            .unwrap();
        let before = stamp(&file).unwrap();
        let kept = Kept::of(&file, &store).unwrap();
        assert!(!kept.put_back(&file, &store).unwrap(), "it is still there");
        fs::remove_file(&file).unwrap();
        assert!(kept.put_back(&file, &store).unwrap());
        assert_eq!(fs::read(&file).unwrap(), b"old");
        assert_eq!(stamp(&file).unwrap(), before, "the same version as before");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2, "nothing else stays behind");
    }

    #[test]
    fn a_new_download_is_not_overwritten_by_the_old_file() {
        let dir = tempfile::tempdir().unwrap();
        let (file, store) = (dir.path().join("a.en.srt"), dir.path().join("backups"));
        fs::write(&file, "old").unwrap();
        let kept = Kept::of(&file, &store).unwrap();
        fs::write(&file, "a new one").unwrap();
        assert!(!kept.put_back(&file, &store).unwrap());
        assert_eq!(fs::read(&file).unwrap(), b"a new one");
        assert_ne!(stamp(&file).unwrap(), kept.stamp);
    }

    #[test]
    fn backups_get_their_own_names() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("é".repeat(120) + ".en.srt");
        fs::write(&file, "text").unwrap();
        let store = dir.path().join("backups");
        let (a, b) = (back_up(&file, &store).unwrap(), back_up(&file, &store).unwrap());
        assert_ne!(a, b);
        assert_eq!(fs::read(store.join(a)).unwrap(), b"text");
    }
}
