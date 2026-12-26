//! Runs the server as the user the media belongs to, so that no files owned by root appear next to it.

use anyhow::{Context, Result, bail};
use std::{
    env, fs, io,
    os::unix::fs::{MetadataExt, chown},
    path::Path,
};

fn id(name: &str) -> Result<u32> {
    match env::var(name).ok().filter(|v| !v.trim().is_empty()) {
        Some(v) => v.trim().parse().with_context(|| format!("{name} must be a number, not \"{v}\"")),
        None => Ok(1000),
    }
}

/// Switches from root to PUID and PGID, after handing them the config folder. Does nothing when the container was
/// started as another user already.
pub fn drop_root(config: &Path) -> Result<()> {
    if let Ok(mask) = env::var("UMASK") {
        let mask = u32::from_str_radix(mask.trim(), 8).context("UMASK must be an octal number such as 022")?;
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

fn hand_over(path: &Path, uid: u32, gid: u32) -> io::Result<()> {
    let m = fs::symlink_metadata(path)?;
    if (m.uid(), m.gid()) != (uid, gid) && !m.is_symlink() {
        chown(path, Some(uid), Some(gid))?;
    }
    if m.is_dir() {
        for entry in fs::read_dir(path)? {
            hand_over(&entry?.path(), uid, gid)?;
        }
    }
    Ok(())
}
