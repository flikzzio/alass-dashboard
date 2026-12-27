//! File writes that can't leave a half-written subtitle behind.

use std::{fs, io, io::Write, path::Path};

/// Replaces a file in one step: the data goes to a temporary file in the same folder, which is then renamed over the
/// original. Owner and permissions are kept, and a symlink stays a symlink.
pub fn replace(path: &Path, data: &[u8]) -> io::Result<()> {
    let target = fs::canonicalize(path).unwrap_or_else(|_| path.to_owned());
    let dir = target.parent().ok_or_else(|| io::Error::other("not a file path"))?;
    let mut tmp = tempfile::Builder::new().prefix(".sync-").suffix(".tmp").tempfile_in(dir)?;
    tmp.write_all(data)?;
    match fs::metadata(&target) {
        Ok(old) => keep_owner(tmp.path(), &old)?,
        Err(_) => default_mode(tmp.path())?,
    }
    tmp.as_file().sync_all()?;
    tmp.persist(&target).map_err(|e| e.error)?;
    #[cfg(unix)]
    let _ = fs::File::open(dir).and_then(|d| d.sync_all());
    Ok(())
}

#[cfg(unix)]
fn keep_owner(tmp: &Path, old: &fs::Metadata) -> io::Result<()> {
    use std::os::unix::fs::MetadataExt;
    // changing the owner needs privileges we may not have; the content matters more
    let _ = std::os::unix::fs::chown(tmp, Some(old.uid()), Some(old.gid()));
    fs::set_permissions(tmp, old.permissions())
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
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Stamp {
    pub size: u64,
    /// Milliseconds since 1970.
    pub modified: i64,
}

pub fn stamp(path: &Path) -> io::Result<Stamp> {
    let m = fs::metadata(path)?;
    let modified = m.modified()?.duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64);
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
