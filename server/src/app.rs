//! What every part of the server shares.

use crate::{config::Config, db::Db, queue::Queue};
use anyhow::{Context, Result};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    fs,
    path::PathBuf,
    sync::{Arc, Mutex},
};
use tokio::sync::broadcast;

pub struct App {
    pub config: Config,
    pub db: Db,
    pub queue: Queue,
    /// Signs sessions.
    pub secret: String,
    pub events: broadcast::Sender<Arc<str>>,
    /// Libraries whose shows and movies are being read from Bazarr.
    pub refreshing: Mutex<HashSet<i64>>,
}

impl App {
    pub fn new(config: Config) -> Result<Arc<Self>> {
        fs::create_dir_all(&config.config_dir)
            .with_context(|| format!("could not create {}", config.config_dir.display()))?;
        let db = Db::open(&config.config_dir.join("alass-dashboard.db"))?;
        let secret = db.secret("session_secret")?;
        let (events, _) = broadcast::channel(256);
        let paused = db.setting("paused")?.is_some_and(|v| v == "1");
        Ok(Arc::new(App { config, db, queue: Queue::new(paused), secret, events, refreshing: Default::default() }))
    }

    /// Tells every open browser window that something changed.
    pub fn emit(&self, kind: &str, data: Value) {
        if self.events.receiver_count() > 0 {
            let _ = self.events.send(json!({ "type": kind, "data": data }).to_string().into());
        }
    }

    pub fn folder(&self, name: &str) -> PathBuf {
        self.config.config_dir.join(name)
    }
}
