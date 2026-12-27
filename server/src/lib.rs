pub mod api;
pub mod app;
pub mod auth;
pub mod bazarr;
pub mod catalog;
pub mod config;
pub mod db;
pub mod engine;
pub mod eta;
pub mod files;
pub mod import;
pub mod library;
pub mod queue;
pub mod srt;
#[cfg(unix)]
pub mod user;
pub mod worker;

/// Encrypts connections with ring. Has to be called once, before the first of them.
#[allow(deprecated)] // for its lack of post-quantum algorithms, which nothing here needs
pub fn use_ring() {
    let _ = rustls::crypto::ring::default_provider().install_default();
}
