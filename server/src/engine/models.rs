//! Speech models. They are downloaded on first use and checked against a known checksum.

use super::run::Ctx;
use crate::config::SpeechModel;
use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};
use std::{fs, io::Read, io::Write, path::PathBuf, sync::Mutex, time::Duration};

pub struct Model {
    pub name: &'static str,
    pub size: u64,
    sha256: &'static str,
}

const SOURCE: &str = "https://huggingface.co/ggerganov/whisper.cpp/resolve/5359861c739e955e79d9a303bcbc70fb988958b1";
const MODELS: &[Model] = &[
    Model {
        name: "tiny",
        size: 43_537_433,
        sha256: "c2085835d3f50733e2ff6e4b41ae8a2b8d8110461e18821b09a15c40c42d1cca",
    },
    Model {
        name: "base",
        size: 81_768_585,
        sha256: "c577b9a86e7e048a0b7eada054f4dd79a56bbfa911fbdacf900ac5b567cbb7d9",
    },
    Model {
        name: "small",
        size: 264_464_607,
        sha256: "49c8fb02b65e6049d5fa6c04f81f53b867b5ec9540406812c643f177317f779f",
    },
    Model {
        name: "medium",
        size: 823_369_779,
        sha256: "42a1ffcbe4167d224232443396968db4d02d4e8e87e213d3ee2e03095dea6502",
    },
    Model {
        name: "large-v3-turbo",
        size: 874_188_075,
        sha256: "317eb69c11673c9de1e1f0d459b253999804ec71ac4c23c17ecf5fbe24e259a1",
    },
];

pub fn find(name: &str) -> Option<&'static Model> {
    MODELS.iter().find(|m| m.name == name)
}

pub fn names() -> String {
    MODELS.iter().map(|m| m.name).collect::<Vec<_>>().join(", ")
}

pub fn file(models: &std::path::Path, name: &str) -> PathBuf {
    models.join(format!("ggml-{name}-q8_0.bin"))
}

static DOWNLOAD: Mutex<()> = Mutex::new(());

/// The model's file, downloading it first if it isn't there yet.
pub fn ensure(ctx: &Ctx, wanted: &SpeechModel) -> Result<PathBuf> {
    let model = find(&wanted.name).context("unknown speech model")?;
    let path = file(ctx.models, model.name);
    let _one = DOWNLOAD.lock().unwrap_or_else(|e| e.into_inner());
    if fs::metadata(&path).is_ok_and(|m| m.len() == model.size) {
        return Ok(path);
    }
    ctx.note(format!("Downloading the {} speech model ({} MB), only needed once", model.name, model.size / 1_000_000));
    fs::create_dir_all(ctx.models)?;
    let url = format!("{SOURCE}/ggml-{}-q8_0.bin", model.name);
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_connect(Some(Duration::from_secs(20)))
        .timeout_recv_response(Some(Duration::from_secs(60)))
        .build()
        .into();
    let mut body = agent.get(&url).call().context("could not download the speech model")?.into_body().into_reader();
    let mut tmp = tempfile::Builder::new().prefix(".model-").tempfile_in(ctx.models)?;
    let (mut hash, mut size, mut buf) = (Sha256::new(), 0u64, vec![0; 1 << 16]);
    loop {
        ctx.check()?;
        let n = body.read(&mut buf).context("the speech model download was interrupted")?;
        if n == 0 {
            break;
        }
        hash.update(&buf[..n]);
        tmp.write_all(&buf[..n])?;
        size += n as u64;
    }
    let sum: String = hash.finalize().iter().map(|b| format!("{b:02x}")).collect();
    ensure!(size == model.size && sum == model.sha256, "the downloaded speech model is damaged");
    tmp.as_file().sync_all()?;
    tmp.persist(&path)?;
    Ok(path)
}
