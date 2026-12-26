//! Who may do what.
//!
//! - The browser gets a signed session cookie. Everything that changes something also needs the CSRF token that
//!   belongs to that session, in a header another website can't set, and has to come from this site.
//! - Bazarr's messages need the generated webhook token and nothing else gets in with it.
//! - Without a login, only local names and addresses are answered. Otherwise a website could point its own name at this
//!   server and read everything from the visitor's browser.

use crate::{app::App, db::now};
use axum::http::{HeaderMap, header};
use hmac::{Hmac, Mac};
use sha2::Sha256;
use subtle::ConstantTimeEq;

const DAYS: i64 = 30;
pub const COOKIE: &str = "alass_session";

fn sign(app: &App, what: &str) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(app.secret.as_bytes()).expect("any key length works");
    mac.update(what.as_bytes());
    // a new password ends every session
    if let Some(login) = &app.config.login {
        mac.update(format!("\0{}\0{}", login.username, login.password).as_bytes());
    }
    mac.finalize().into_bytes().iter().map(|b| format!("{b:02x}")).collect()
}

pub fn same(a: &str, b: &str) -> bool {
    a.as_bytes().ct_eq(b.as_bytes()).into()
}

pub fn new_session(app: &App) -> String {
    let id = format!("{}.{}", now() + DAYS * 86400, crate::db::random_hex::<16>());
    let signature = sign(app, &format!("session:{id}"));
    format!("{id}.{signature}")
}

pub fn cookie_header(session: &str, headers: &HeaderMap) -> String {
    let secure = headers.get("x-forwarded-proto").is_some_and(|p| p == "https");
    let age = if session.is_empty() { 0 } else { DAYS * 86400 };
    format!(
        "{COOKIE}={session}; Path=/; Max-Age={age}; HttpOnly; SameSite=Strict{}",
        if secure { "; Secure" } else { "" }
    )
}

/// The session in the request, if it is valid.
pub fn session(app: &App, headers: &HeaderMap) -> Option<String> {
    let cookies = headers.get_all(header::COOKIE).iter().filter_map(|v| v.to_str().ok()).flat_map(|v| v.split(';'));
    let session = cookies.filter_map(|c| c.trim().strip_prefix(COOKIE)?.strip_prefix('=')).next()?;
    let (id, signature) = session.rsplit_once('.')?;
    let ends: i64 = id.split('.').next()?.parse().ok()?;
    (ends > now() && same(signature, &sign(app, &format!("session:{id}")))).then(|| session.to_owned())
}

pub fn csrf_token(app: &App, session: &str) -> String {
    sign(app, &format!("csrf:{session}"))
}

pub fn csrf_ok(app: &App, session: &str, headers: &HeaderMap) -> bool {
    let token = headers.get("x-csrf-token").and_then(|v| v.to_str().ok()).unwrap_or_default();
    same(token, &csrf_token(app, session)) && from_this_site(app, headers)
}

/// Browsers say where a request comes from, and a page can't change that.
pub fn from_this_site(app: &App, headers: &HeaderMap) -> bool {
    let text = |name: &str| headers.get(name).and_then(|v| v.to_str().ok());
    if text("sec-fetch-site").is_some_and(|s| s != "same-origin" && s != "none") {
        return false;
    }
    let Some(origin) = text("origin") else { return true };
    let Some((_, host)) = origin.split_once("://") else { return false };
    text("host") == Some(host) || app.config.allowed_hosts.iter().any(|h| *h == name_of(host))
}

fn name_of(host: &str) -> String {
    let host = host.trim().to_lowercase();
    let name = match host.strip_prefix('[') {
        Some(v6) => v6.split(']').next().unwrap_or_default().to_owned(),
        None => host.rsplit_once(':').map_or(host.as_str(), |(name, _)| name).to_owned(),
    };
    name.trim_end_matches('.').to_owned()
}

pub fn host_ok(app: &App, headers: &HeaderMap) -> bool {
    if app.config.login.is_some() {
        return true;
    }
    let Some(host) = headers.get(header::HOST).and_then(|h| h.to_str().ok()) else { return false };
    let name = name_of(host);
    app.config.allowed_hosts.contains(&name) || is_local(&name)
}

/// Names that can't be registered on the internet: addresses, single words and the usual home network endings.
fn is_local(name: &str) -> bool {
    name.parse::<std::net::IpAddr>().is_ok()
        || (!name.is_empty() && !name.contains('.'))
        || [".local", ".lan", ".home", ".internal", ".home.arpa", ".localhost", ".localdomain"]
            .iter()
            .any(|e| name.ends_with(e))
}

pub fn login_ok(app: &App, username: &str, password: &str) -> bool {
    app.config.login.as_ref().is_some_and(|l| same(username, &l.username) & same(password, &l.password))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_names() {
        for host in ["192.168.1.5:8899", "tower:8899", "localhost", "[::1]:8899", "nas.local", "alass.home.arpa:80"] {
            assert!(is_local(&name_of(host)), "{host}");
        }
        for host in ["evil.example.com", "192.168.1.5.evil.com:8899", "", "example.com."] {
            assert!(!is_local(&name_of(host)), "{host}");
        }
    }
}
