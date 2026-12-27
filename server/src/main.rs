use alass_dashboard::{api, app::App, config::Config, queue, worker};
use anyhow::{Context, Result};
use std::{net::SocketAddr, thread, time::Duration};

fn main() {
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
    let app = App::new(config)?;
    queue::recover(&app)?;
    worker::put_back_missing(&app)?;
    worker::start(&app);
    {
        let app = app.clone();
        thread::spawn(move || housekeeping(&app));
    }

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .max_blocking_threads(16)
        .thread_keep_alive(Duration::from_secs(5))
        .enable_all()
        .build()?;
    runtime.block_on(async {
        let listener =
            tokio::net::TcpListener::bind(address).await.with_context(|| format!("could not listen on {address}"))?;
        println!("alass-dashboard {} is listening on port {}", env!("CARGO_PKG_VERSION"), address.port());
        tokio::select! {
            r = axum::serve(listener, api::router(app.clone())) => r?,
            _ = stop_signal() => println!("stopping"),
        }
        anyhow::Ok(())
    })?;
    // running tasks go back into the queue
    app.queue.stop(Duration::from_secs(8));
    runtime.shutdown_background();
    Ok(())
}

async fn stop_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        if let Ok(mut term) = signal(SignalKind::terminate()) {
            tokio::select! {
                _ = term.recv() => {}
                _ = tokio::signal::ctrl_c() => {}
            }
            return;
        }
    }
    let _ = tokio::signal::ctrl_c().await;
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
