//! Runs the external tools: at low priority, with a time limit, and stoppable at any moment.

use crate::config::Tools;
use anyhow::{Context, Result, anyhow};
use std::{
    fmt,
    io::Read,
    path::Path,
    process::{Child, ChildStderr, ChildStdout, Command, ExitStatus, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering::Relaxed},
    },
    thread,
    time::{Duration, Instant},
};

/// What a sync needs from its surroundings.
pub struct Ctx<'a> {
    pub tools: &'a Tools,
    pub speech: Option<&'a crate::config::SpeechModel>,
    pub models: &'a Path,
    pub cache: &'a Path,
    pub tmp: &'a Path,
    /// When this sync was asked for, in seconds since 1970.
    pub asked: i64,
    pub cancel: Arc<AtomicBool>,
    pub note: &'a (dyn Fn(String) + Sync),
    pub progress: &'a (dyn Fn(f64) + Sync),
}

impl Ctx<'_> {
    pub fn note(&self, line: impl Into<String>) {
        (self.note)(line.into());
    }

    pub fn check(&self) -> Result<()> {
        if self.cancel.load(Relaxed) { Err(Cancelled.into()) } else { Ok(()) }
    }
}

#[derive(Debug)]
pub struct Cancelled;

impl fmt::Display for Cancelled {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("cancelled")
    }
}

impl std::error::Error for Cancelled {}

/// A running tool. It is killed, along with anything it started, when it runs too long, when the job is cancelled and
/// when this value is dropped.
pub struct Running {
    name: String,
    child: Arc<Mutex<Child>>,
    done: Arc<AtomicBool>,
    late: Arc<AtomicBool>,
    cancel: Arc<AtomicBool>,
    pub stdout: Option<ChildStdout>,
    stderr: Option<thread::JoinHandle<String>>,
}

impl Running {
    pub fn start(ctx: &Ctx, mut command: Command, limit: Duration) -> Result<Self> {
        ctx.check()?;
        let name = Path::new(command.get_program()).file_stem().unwrap_or_default().to_string_lossy().into_owned();
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            command.process_group(0);
            unsafe {
                command.pre_exec(|| {
                    libc::setpriority(libc::PRIO_PROCESS as _, 0, 10);
                    Ok(())
                });
            }
        }
        let mut child = command
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .with_context(|| format!("could not start {name}"))?;
        let stdout = child.stdout.take();
        let stderr = child.stderr.take().map(|e| thread::spawn(move || tail(e)));
        let running = Running {
            name,
            child: Arc::new(Mutex::new(child)),
            done: Arc::default(),
            late: Arc::default(),
            cancel: ctx.cancel.clone(),
            stdout,
            stderr,
        };
        let (child, done, late, cancel) =
            (running.child.clone(), running.done.clone(), running.late.clone(), ctx.cancel.clone());
        let deadline = Instant::now() + limit;
        thread::spawn(move || {
            while !done.load(Relaxed) {
                late.fetch_or(Instant::now() > deadline, Relaxed);
                if cancel.load(Relaxed) || late.load(Relaxed) {
                    return kill(&mut child.lock().unwrap());
                }
                thread::sleep(Duration::from_millis(150));
            }
        });
        Ok(running)
    }

    /// Waits for the tool to end and reports a failure with the last thing it said.
    pub fn finish(mut self) -> Result<()> {
        let status = self.wait()?;
        let said = self.stderr.take().and_then(|t| t.join().ok()).unwrap_or_default();
        if self.cancel.load(Relaxed) {
            return Err(Cancelled.into());
        }
        if self.late.load(Relaxed) {
            return Err(anyhow!("{} took too long and was stopped", self.name));
        }
        if !status.success() {
            let why = said.lines().rfind(|l| !l.trim().is_empty()).unwrap_or("no message").trim();
            return Err(anyhow!("{} failed: {why}", self.name));
        }
        Ok(())
    }

    fn wait(&mut self) -> Result<ExitStatus> {
        let mut pause = 1;
        loop {
            if let Some(status) = self.child.lock().unwrap().try_wait()? {
                self.done.store(true, Relaxed);
                return Ok(status);
            }
            thread::sleep(Duration::from_millis(pause));
            pause = (pause * 2).min(50);
        }
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        if !self.done.swap(true, Relaxed) {
            kill(&mut self.child.lock().unwrap());
        }
    }
}

fn kill(child: &mut Child) {
    #[cfg(unix)]
    if matches!(child.try_wait(), Ok(None)) {
        unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL) };
    }
    let _ = child.kill();
    let _ = child.wait();
}

/// The end of a tool's error output.
fn tail(mut stderr: ChildStderr) -> String {
    let mut kept = Vec::new();
    let mut buf = [0; 4096];
    while let Ok(n @ 1..) = stderr.read(&mut buf) {
        kept.extend_from_slice(&buf[..n]);
        if kept.len() > 16384 {
            kept.drain(..kept.len() - 8192);
        }
    }
    String::from_utf8_lossy(&kept).into_owned()
}

/// Runs a tool to its end and returns what it printed.
pub fn output(ctx: &Ctx, mut command: Command, limit: Duration) -> Result<String> {
    command.stdin(Stdio::null());
    let mut run = Running::start(ctx, command, limit)?;
    let mut out = Vec::new();
    if let Some(mut stdout) = run.stdout.take() {
        stdout.read_to_end(&mut out)?;
    }
    run.finish()?;
    Ok(String::from_utf8_lossy(&out).into_owned())
}
