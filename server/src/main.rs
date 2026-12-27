use alass_dashboard::{api, app::App, config::Config, queue, worker};
use anyhow::{Context, Result};
use std::{net::SocketAddr, thread, time::Duration};

fn main() {
    alass_dashboard::use_ring();
    let result = match std::env::args().nth(1).as_deref() {
        None => serve(),
        Some("health") => health(),
        Some(other) => Err(anyhow::anyhow!("unknown command {other}")),
    };
    if let Err(e) = result {
        eprintln!("{e:#}");
        std::process::exit(1);
    }
}

fn serve() -> Result<()> {
    let config = Config::from_env()?;
    #[cfg(unix)]
    alass_dashboard::user::drop_root(&config.config_dir)?;
    config.check()?;
    let address = SocketAddr::from(([0, 0, 0, 0], config.port));
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .max_blocking_threads(16)
        .thread_keep_alive(Duration::from_secs(5))
        .enable_all()
        .build()?;
    // before any work starts, so that a stop is never missed and a port in use costs no task a try
    let (stop, listener) = runtime.block_on(async {
        let stop = stop_signal()?;
        let listener = tokio::net::TcpListener::bind(address).await;
        anyhow::Ok((stop, listener.with_context(|| format!("could not listen on {address}"))?))
    })?;

    let app = App::new(config)?;
    worker::remove_leftovers(&app)?;
    queue::recover(&app)?;
    worker::put_back_missing(&app)?;
    worker::start(&app);
    {
        let app = app.clone();
        thread::spawn(move || housekeeping(&app));
    }
    println!("alass-dashboard {} is listening on port {}", env!("CARGO_PKG_VERSION"), address.port());
    runtime.block_on(async {
        tokio::select! {
            r = axum::serve(listener, api::router(app.clone())) => r?,
            _ = stop => println!("stopping"),
        }
        anyhow::Ok(())
    })?;
    // running tasks go back into the queue
    app.queue.stop(Duration::from_secs(8));
    runtime.shutdown_background();
    Ok(())
}

/// Listens for the signals to stop from now on, also while nobody waits for them. The first process of a container
/// doesn't get any that it hasn't asked for.
fn stop_signal() -> Result<impl Future<Output = ()>> {
    #[cfg(unix)]
    let (mut a, mut b) = {
        use tokio::signal::unix::{SignalKind, signal};
        (signal(SignalKind::terminate())?, signal(SignalKind::interrupt())?)
    };
    #[cfg(windows)]
    let (mut a, mut b) = (tokio::signal::windows::ctrl_break()?, tokio::signal::windows::ctrl_c()?);
    Ok(async move {
        tokio::select! {
            _ = a.recv() => {}
            _ = b.recv() => {}
        }
    })
}

fn housekeeping(app: &App) {
    let day = Duration::from_secs(86400);
    let pause = app.config.catch_up.unwrap_or(day).min(day);
    let mut since_clean_up = day;
    thread::sleep(Duration::from_secs(60));
    loop {
        if let Err(e) = worker::put_back_missing(app) {
            eprintln!("looking for missing subtitles failed: {e:#}");
        }
        if since_clean_up >= day {
            since_clean_up = Duration::ZERO;
            if let Err(e) = worker::clean_up(app) {
                eprintln!("cleaning up failed: {e:#}");
            }
        }
        if app.config.catch_up.is_some()
            && let Err(e) = worker::catch_up(app)
        {
            eprintln!("checking for missed downloads failed: {e:#}");
        }
        thread::sleep(pause);
        since_clean_up += pause;
    }
}

/// For the container's health check.
fn health() -> Result<()> {
    let port = alass_dashboard::config::var("PORT").unwrap_or_else(|| "8899".into());
    let agent: ureq::Agent = ureq::Agent::config_builder().timeout_global(Some(Duration::from_secs(4))).build().into();
    agent.get(format!("http://127.0.0.1:{port}/healthz")).call().context("not healthy")?;
    Ok(())
}
