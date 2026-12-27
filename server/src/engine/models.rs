//! Speech models. They are downloaded on first use and checked against a known checksum.

use super::run::{Cancelled, Ctx};
use crate::config::SpeechModel;
use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};
use std::{
    fmt, fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::Mutex,
    time::{Duration, Instant},
};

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

pub fn file(models: &Path, name: &str) -> PathBuf {
    models.join(format!("ggml-{name}-q8_0.bin"))
}

/// The model isn't there and couldn't be downloaded. It may work later.
#[derive(Debug)]
pub struct NoModel(String);

impl fmt::Display for NoModel {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for NoModel {}

/// Held during a download, and remembers when and why the last one failed.
static DOWNLOAD: Mutex<Option<(Instant, String)>> = Mutex::new(None);
/// How long nothing is downloaded after that. A full queue would ask for it again and again.
const PAUSE: Duration = Duration::from_secs(4 * 60);
/// A download that brings nothing for this long has stalled. All syncs wait for it.
const SILENCE: Duration = Duration::from_secs(60);

/// The model's file, downloading it first if it isn't there yet.
pub fn ensure(ctx: &Ctx, wanted: &SpeechModel) -> Result<PathBuf> {
    let model = find(&wanted.name).context("unknown speech model")?;
    let path = file(ctx.models, model.name);
    let mut failed = DOWNLOAD.lock().unwrap_or_else(|e| e.into_inner());
    if fs::metadata(&path).is_ok_and(|m| m.len() == model.size) {
        return Ok(path);
    }
    if let Some((_, why)) = failed.as_ref().filter(|(at, _)| at.elapsed() < PAUSE) {
        return Err(NoModel(why.clone()).into());
    }
    ctx.note(format!("Downloading the {} speech model ({} MB), only needed once", model.name, model.size / 1_000_000));
    match fetch(ctx, model, &path) {
        Ok(()) => Ok(path),
        Err(e) if e.is::<Cancelled>() => Err(e),
        Err(e) => {
            let why = format!("{e:#}");
            *failed = Some((Instant::now(), why.clone()));
            Err(NoModel(why).into())
        }
    }
}

fn fetch(ctx: &Ctx, model: &Model, path: &Path) -> Result<()> {
    const NO_ROOM: &str = "could not save the speech model";
    fs::create_dir_all(ctx.models).context(NO_ROOM)?;
    let mut tmp = tempfile::Builder::new().prefix(".model-").tempfile_in(ctx.models).context(NO_ROOM)?;
    let url = format!("{SOURCE}/ggml-{}-q8_0.bin", model.name);
    let (size, sum) = download(&url, SILENCE, &mut tmp, || ctx.check())?;
    ensure!(size == model.size && sum == model.sha256, "the downloaded speech model is damaged");
    tmp.as_file().sync_all().context(NO_ROOM)?;
    tmp.persist(path).context(NO_ROOM)?;
    Ok(())
}

/// Downloads a file and returns its size and checksum. Gives up after a time of `silence`, or when `go_on` fails.
fn download(
    url: &str,
    silence: Duration,
    to: &mut impl Write,
    go_on: impl Fn() -> Result<()>,
) -> Result<(u64, String)> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_connect(Some(Duration::from_secs(20)))
        .timeout_recv_response(Some(Duration::from_secs(60)))
        .timeout_per_read(Some(silence))
        .build()
        .into();
    let mut body = agent.get(url).call().context("could not download the speech model")?.into_body().into_reader();
    let (mut hash, mut size, mut buf) = (Sha256::new(), 0u64, vec![0; 1 << 16]);
    loop {
        go_on()?;
        let n = body.read(&mut buf).context("the speech model download was interrupted")?;
        if n == 0 {
            break;
        }
        hash.update(&buf[..n]);
        to.write_all(&buf[..n]).context("could not save the speech model")?;
        size += n as u64;
    }
    Ok((size, hash.finalize().iter().map(|b| format!("{b:02x}")).collect()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{BufRead, BufReader},
        net::TcpListener,
        sync::mpsc,
        thread,
        time::Instant,
    };

    /// Serves one download that breaks off after three bytes, with the connection left open for a while.
    #[test]
    fn a_stalled_download_ends() {
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/model.bin", server.local_addr().unwrap());
        let (over, wait) = mpsc::channel::<()>();
        let server = thread::spawn(move || {
            let (mut client, _) = server.accept().unwrap();
            BufReader::new(&client).lines().map_while(Result::ok).take_while(|l| !l.is_empty()).for_each(drop);
            client.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 1000\r\n\r\nabc").unwrap();
            let _ = wait.recv_timeout(Duration::from_secs(20));
        });
        let (start, mut got) = (Instant::now(), Vec::new());
        let e = download(&url, Duration::from_millis(300), &mut got, || Ok(())).unwrap_err();
        assert!(start.elapsed() < Duration::from_secs(10), "it took {:?}", start.elapsed());
        assert!(e.to_string().contains("was interrupted"), "{e:#}");
        assert_eq!(got, b"abc");
        drop(over);
        server.join().unwrap();
    }
}
