//! Settings that belong to the container, read once from environment variables. Libraries are set up in the web UI.

use anyhow::{Context, Result, bail};
use std::{env, path::PathBuf, time::Duration};

pub struct Config {
    pub port: u16,
    pub config_dir: PathBuf,
    pub web_dir: PathBuf,
    pub tools: Tools,
    pub speech: Option<SpeechModel>,
    pub sync_workers: usize,
    pub login: Option<Login>,
    pub allowed_hosts: Vec<String>,
    pub catch_up: Option<Duration>,
    pub backup_days: u64,
}

pub struct Tools {
    pub ffmpeg: PathBuf,
    pub ffprobe: PathBuf,
    pub alass: PathBuf,
    pub transcriber: PathBuf,
    pub vad_model: PathBuf,
}

pub struct SpeechModel {
    pub name: String,
    pub threads: usize,
    pub beam: usize,
}

pub struct Login {
    pub username: String,
    pub password: String,
}

/// A setting that is there but empty counts as not set. Unraid passes on every field, filled in or not.
pub fn var(name: &str) -> Option<String> {
    env::var(name).ok().map(|v| v.trim().to_owned()).filter(|v| !v.is_empty())
}

fn number<T: std::str::FromStr>(name: &str, default: T) -> Result<T> {
    match var(name) {
        Some(v) => v.parse().ok().with_context(|| format!("{name} must be a number, not \"{v}\"")),
        None => Ok(default),
    }
}

fn path(name: &str, default: &str) -> PathBuf {
    var(name).unwrap_or_else(|| default.to_owned()).into()
}

impl Config {
    /// Fails when a part of the installation can't be read. Syncing would go on without a transcriber, only worse.
    pub fn check(&self) -> Result<()> {
        let mut parts = vec![self.web_dir.join("index.html")];
        if self.speech.is_some() {
            parts.extend([self.tools.transcriber.clone(), self.tools.vad_model.clone()]);
        }
        // a bare name is looked up in PATH
        for part in parts.iter().filter(|p| p.is_absolute()) {
            std::fs::File::open(part).with_context(|| format!("can't read {}", part.display()))?;
        }
        Ok(())
    }

    pub fn from_env() -> Result<Self> {
        let cores = std::thread::available_parallelism().map_or(1, |n| n.get());
        let model = var("SPEECH_MODEL").unwrap_or_else(|| "base".into()).to_lowercase();
        let speech = if matches!(model.as_str(), "off" | "none" | "false") {
            None
        } else {
            if crate::engine::models::find(&model).is_none() {
                bail!("SPEECH_MODEL must be off or one of {}", crate::engine::models::names());
            }
            Some(SpeechModel {
                name: model,
                threads: number("SPEECH_THREADS", cores.min(3))?.max(1),
                beam: number("SPEECH_BEAM", 5)?.clamp(1, 8),
            })
        };
        let login = var("AUTH_PASSWORD")
            .map(|password| Login { username: var("AUTH_USERNAME").unwrap_or_else(|| "admin".into()), password });
        let minutes: u64 = number("CATCH_UP_MINUTES", 15)?;
        Ok(Config {
            port: number("PORT", 8899)?,
            config_dir: path("CONFIG_DIR", "/config"),
            web_dir: path("WEB_DIR", "/app/web"),
            tools: Tools {
                ffmpeg: path("FFMPEG", "ffmpeg"),
                ffprobe: path("FFPROBE", "ffprobe"),
                alass: path("ALASS", "alass"),
                transcriber: path("TRANSCRIBER", "transcriber"),
                vad_model: path("VAD_MODEL", "/app/models/silero-vad.bin"),
            },
            speech,
            sync_workers: number("SYNC_WORKERS", 1)?.clamp(1, 16),
            login,
            allowed_hosts: var("ALLOWED_HOSTS")
                .map(|v| v.split(',').map(|h| h.trim().to_lowercase()).filter(|h| !h.is_empty()).collect())
                .unwrap_or_default(),
            catch_up: (minutes > 0).then(|| Duration::from_secs(minutes * 60)),
            backup_days: number("BACKUP_DAYS", 60)?,
        })
    }
}
