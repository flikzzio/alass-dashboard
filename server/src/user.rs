//! Runs the server as the user the media belongs to, so that no files owned by root appear next to it.

use crate::config::var;
use anyhow::{Context, Result, bail};
use std::{
    fs, io,
    os::unix::fs::{MetadataExt, chown},
    path::Path,
};

fn id(name: &str) -> Result<u32> {
    match var(name) {
        Some(v) => v.parse().with_context(|| format!("{name} must be a number, not \"{v}\"")),
        None => Ok(1000),
    }
}

/// Switches from root to PUID and PGID, after handing them the config folder. Does nothing when the container was
/// started as another user already.
pub fn drop_root(config: &Path) -> Result<()> {
    if let Some(mask) = var("UMASK") {
        let mask = u32::from_str_radix(&mask, 8).context("UMASK must be an octal number such as 022")?;
        unsafe { libc::umask(mask as libc::mode_t) };
    }
    if unsafe { libc::geteuid() } != 0 {
        return Ok(());
    }
    let (uid, gid) = (id("PUID")?, id("PGID")?);
    fs::create_dir_all(config).with_context(|| format!("could not create {}", config.display()))?;
    hand_over(config, uid, gid).with_context(|| format!("could not change the owner of {}", config.display()))?;
    if uid == 0 {
        return Ok(());
    }
    let dropped = unsafe { libc::setgroups(1, &gid) == 0 && libc::setgid(gid) == 0 && libc::setuid(uid) == 0 };
    if !dropped {
        bail!("could not switch to user {uid}:{gid}: {}", io::Error::last_os_error());
    }
    Ok(())
}

/// Changes the owner of a folder and of everything in it. Only the folder itself has to work: one file that stays as it
/// is, such as one mounted read-only, is no reason not to start.
fn hand_over(path: &Path, uid: u32, gid: u32) -> io::Result<()> {
    let m = fs::symlink_metadata(path)?;
    if (m.uid(), m.gid()) != (uid, gid) && !m.is_symlink() {
        chown(path, Some(uid), Some(gid))?;
    }
    if m.is_dir() {
        for entry in fs::read_dir(path)? {
            let path = entry?.path();
            if let Err(e) = hand_over(&path, uid, gid) {
                eprintln!("could not change the owner of {}: {e}", path.display());
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs::Permissions, os::unix::fs::PermissionsExt};

    /// Tests don't run as root, who alone may give a file to somebody else. But everybody may give one to another group
    /// of their own.
    #[test]
    fn one_file_that_cannot_be_handed_over_stops_nothing() {
        let folder = tempfile::tempdir().unwrap();
        let path = |name: &str| folder.path().join(name);
        let (uid, old) = fs::metadata(folder.path()).map(|m| (m.uid(), m.gid())).unwrap();
        let mut groups = [0; 64];
        let n = unsafe { libc::getgroups(groups.len() as _, groups.as_mut_ptr()) };
        let new = groups[..n.max(0) as usize].iter().copied().find(|g| *g != old).unwrap_or(old);
        for name in ["a", "b", "y", "z"] {
            fs::write(path(name), "").unwrap();
        }
        fs::create_dir(path("locked")).unwrap();
        fs::set_permissions(path("locked"), Permissions::from_mode(0o000)).unwrap();
        let done = hand_over(folder.path(), uid, new);
        fs::set_permissions(path("locked"), Permissions::from_mode(0o700)).unwrap();
        done.unwrap();
        for name in [".", "a", "b", "y", "z"] {
            assert_eq!(fs::metadata(path(name)).unwrap().gid(), new, "{name}");
        }
        assert!(hand_over(&path("missing"), uid, new).is_err(), "the folder itself has to work");
    }
}
