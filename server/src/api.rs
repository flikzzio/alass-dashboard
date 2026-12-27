//! The HTTP interface: the web UI's API, Bazarr's webhook and the static files.

use crate::{
    app::App,
    auth,
    bazarr::Bazarr,
    catalog, import,
    library::{self, Library},
    queue::{self, Added, NewJob, NewTask, Scope},
    worker,
};
use anyhow::{Context, anyhow};
use axum::{
    Json, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, Path, Query, Request, State},
    http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response, Sse, sse::Event},
    routing::{get, post},
};
use rusqlite::{OptionalExtension, params, params_from_iter, types::Value as Sql};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{collections::HashMap, convert::Infallible, path::Path as FsPath, sync::Arc, time::Duration};
use tokio_stream::{
    Stream, StreamExt,
    wrappers::{BroadcastStream, errors::BroadcastStreamRecvError},
};
use tower_http::{
    compression::CompressionLayer,
    services::{ServeDir, ServeFile},
    set_header::SetResponseHeaderLayer,
};

type Shared = State<Arc<App>>;
type Answer<T = Json<Value>> = Result<T, Failure>;

/// An error the user should see, with the status it is sent with.
pub struct Failure(StatusCode, String);

impl IntoResponse for Failure {
    fn into_response(self) -> Response {
        (self.0, Json(json!({ "error": self.1 }))).into_response()
    }
}

impl<E: Into<anyhow::Error>> From<E> for Failure {
    fn from(e: E) -> Self {
        Failure(StatusCode::BAD_REQUEST, format!("{:#}", e.into()))
    }
}

fn not_found(what: &str) -> Failure {
    Failure(StatusCode::NOT_FOUND, format!("{what} doesn't exist any more"))
}

/// Runs database and network work away from the threads that serve requests.
async fn work<T: Send + 'static>(app: Arc<App>, f: impl FnOnce(Arc<App>) -> Answer<T> + Send + 'static) -> Answer<T> {
    tokio::task::spawn_blocking(move || f(app)).await.unwrap_or_else(|_| {
        Err(Failure(StatusCode::INTERNAL_SERVER_ERROR, "Something went wrong, see the container's log".into()))
    })
}

fn library_of(app: &App, id: i64) -> Answer<Library> {
    library::get(&app.db, id)?.ok_or_else(|| not_found("This library"))
}

pub fn router(app: Arc<App>) -> Router {
    let api = Router::new()
        .route("/session", get(session))
        .route("/login", post(login))
        .route("/logout", post(logout))
        .route("/events", get(events))
        .route("/overview", get(overview))
        .route("/activity", get(activity))
        .route("/libraries", get(libraries).post(add_library))
        .route("/libraries/check", post(check_library))
        .route("/libraries/{id}", axum::routing::put(change_library).delete(delete_library))
        .route("/libraries/{id}/refresh", post(refresh_library))
        .route("/libraries/{id}/import", post(import_log).layer(DefaultBodyLimit::max(128 << 20)))
        .route("/libraries/{id}/{kind}", get(titles))
        .route("/libraries/{id}/{kind}/{title}", get(title))
        .route("/libraries/{id}/{kind}/{title}/poster", get(poster))
        .route("/subtitles", get(subtitles))
        .route("/problems", get(problems).post(fix_problems))
        .route("/subtitles/{id}", get(subtitle))
        .route("/results/{id}/restore", post(restore))
        .route("/jobs", get(jobs).post(add_job))
        .route("/jobs/{id}", get(job))
        .route("/jobs/{id}/cancel", post(cancel_job))
        .route("/jobs/{id}/retry", post(retry_job))
        .route("/tasks/{id}/log", get(task_log))
        .route("/queue", post(set_queue))
        .route("/settings", get(settings))
        .route("/settings/token", post(new_token))
        .fallback(|| async { Failure(StatusCode::NOT_FOUND, "There is nothing here".into()) })
        .layer(middleware::from_fn_with_state(app.clone(), guard));
    let hooks = Router::new().route("/bazarr", post(webhook)).route("/bazarr/{library}", post(webhook));

    let index = app.config.web_dir.join("index.html");
    let files =
        ServeDir::new(&app.config.web_dir).precompressed_gzip().fallback(ServeFile::new(index).precompressed_gzip());
    let fixed = |name: HeaderName, value: &'static str| {
        SetResponseHeaderLayer::if_not_present(name, HeaderValue::from_static(value))
    };
    let pages = Router::new()
        .fallback_service(files)
        .layer(middleware::from_fn(cache_files))
        .layer(middleware::from_fn_with_state(app.clone(), known_host));

    Router::new()
        .nest("/api/hooks", hooks)
        .nest("/api", api)
        .route("/healthz", get(health))
        .merge(pages)
        .layer(CompressionLayer::new().gzip(true))
        .layer(fixed(
            header::CONTENT_SECURITY_POLICY,
            "default-src 'self'; img-src 'self' data:; style-src 'self' 'unsafe-inline'; frame-ancestors 'self'; base-uri 'none'; form-action 'self'",
        ))
        .layer(fixed(header::X_CONTENT_TYPE_OPTIONS, "nosniff"))
        .layer(fixed(header::REFERRER_POLICY, "same-origin"))
        .with_state(app)
}

fn wrong_host() -> Failure {
    Failure(
        StatusCode::MISDIRECTED_REQUEST,
        "This address isn't allowed. Add its name to ALLOWED_HOSTS or set AUTH_PASSWORD, see the README".into(),
    )
}

async fn known_host(State(app): Shared, request: Request, next: Next) -> Response {
    if auth::host_ok(&app, request.headers()) { next.run(request).await } else { wrong_host().into_response() }
}

/// Every API call needs a session, and the ones that change something the session's CSRF token.
async fn guard(State(app): Shared, request: Request, next: Next) -> Response {
    let (path, headers) = (request.uri().path(), request.headers());
    if !auth::host_ok(&app, headers) {
        return wrong_host().into_response();
    }
    let reading = matches!(*request.method(), Method::GET | Method::HEAD);
    let open = matches!(path, "/session" | "/login");
    if !open {
        let Some(session) = auth::session(&app, headers) else {
            return Failure(StatusCode::UNAUTHORIZED, "Please sign in".into()).into_response();
        };
        if !reading && !auth::csrf_ok(&app, &session, headers) {
            return Failure(
                StatusCode::FORBIDDEN,
                "This request didn't come from this page. Reload it and try again".into(),
            )
            .into_response();
        }
    } else if !reading && !auth::from_this_site(&app, headers) {
        return Failure(StatusCode::FORBIDDEN, "This request came from another site".into()).into_response();
    }
    let mut answer = next.run(request).await;
    answer.headers_mut().entry(header::CACHE_CONTROL).or_insert(HeaderValue::from_static("no-store"));
    answer
}

/// Built files have their contents' hash in the name; everything else has to be checked for a new version.
async fn cache_files(request: Request, next: Next) -> Response {
    let hashed = request.uri().path().starts_with("/assets/");
    let mut answer = next.run(request).await;
    let value = if hashed && answer.status().is_success() { "public, max-age=31536000, immutable" } else { "no-cache" };
    answer.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static(value));
    answer
}

async fn health(State(app): Shared) -> Answer<&'static str> {
    work(app, |app| {
        app.db.get().query_row("SELECT count(*) FROM settings", [], |_| Ok(()))?;
        Ok("ok")
    })
    .await
    .map_err(|f| Failure(StatusCode::SERVICE_UNAVAILABLE, f.1))
}

// ---- session ----

async fn session(State(app): Shared, headers: HeaderMap) -> Response {
    let login = app.config.login.is_some();
    let current = auth::session(&app, &headers);
    let fresh = if current.is_none() && !login { Some(auth::new_session(&app)) } else { None };
    let csrf = current.as_deref().or(fresh.as_deref()).map(|s| auth::csrf_token(&app, s));
    let body = Json(json!({ "login": login, "csrf": csrf, "version": env!("CARGO_PKG_VERSION") }));
    match fresh {
        Some(s) => ([(header::SET_COOKIE, auth::cookie_header(&s, &headers))], body).into_response(),
        None => body.into_response(),
    }
}

#[derive(Deserialize)]
struct Credentials {
    username: String,
    password: String,
}

async fn login(State(app): Shared, headers: HeaderMap, Json(c): Json<Credentials>) -> Response {
    static GUESSING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    if !auth::login_ok(&app, &c.username, &c.password) {
        // one wrong guess a second, however many come at once
        let _one = GUESSING.lock().await;
        tokio::time::sleep(Duration::from_secs(1)).await;
        return Failure(StatusCode::UNAUTHORIZED, "Wrong name or password".into()).into_response();
    }
    let session = auth::new_session(&app);
    let csrf = auth::csrf_token(&app, &session);
    ([(header::SET_COOKIE, auth::cookie_header(&session, &headers))], Json(json!({ "csrf": csrf }))).into_response()
}

async fn logout(headers: HeaderMap) -> Response {
    ([(header::SET_COOKIE, auth::cookie_header("", &headers))], Json(json!({}))).into_response()
}

async fn events(State(app): Shared) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let stream = BroadcastStream::new(app.events.subscribe()).map(|e| {
        Ok(Event::default().data(match e {
            Ok(text) => text.to_string(),
            // too slow to keep up: the page reads everything again
            Err(BroadcastStreamRecvError::Lagged(_)) => json!({ "type": "missed" }).to_string(),
        }))
    });
    Sse::new(stream).keep_alive(axum::response::sse::KeepAlive::new().interval(Duration::from_secs(30)))
}

// ---- libraries ----

async fn libraries(State(app): Shared) -> Answer {
    work(app, |app| {
        let busy = app.refreshing.lock().unwrap().clone();
        let views: Vec<library::View> = library::all(&app.db)?
            .into_iter()
            .map(|l| {
                let refreshing = busy.contains(&l.id);
                let mut v = library::View::from(l);
                v.refreshing = refreshing;
                v
            })
            .collect();
        Ok(Json(json!(views)))
    })
    .await
}

#[derive(Deserialize)]
struct Check {
    id: Option<i64>,
    url: String,
    #[serde(default)]
    api_key: String,
}

/// Tries a Bazarr connection and works out where its folders are in this container.
async fn check_library(State(app): Shared, Json(c): Json<Check>) -> Answer {
    work(app, move |app| {
        let url = library::clean_url(&c.url)?;
        let stored = match c.id {
            Some(id) => library_of(&app, id)?.api_key,
            None => String::new(),
        };
        let key = if c.api_key.trim().is_empty() { stored } else { c.api_key.trim().to_owned() };
        let b = Bazarr::new(&url, &key);
        let version = b.version()?;
        let (series, movies) = (b.series()?, b.movies(None)?);
        let mut paths: Vec<String> = series.iter().map(|s| s.path.clone()).collect();
        paths.extend(movies.iter().filter_map(|m| Some(m.path.rsplit_once('/')?.0.to_owned())));
        let folders: Vec<Value> = catalog::suggest_folders(&paths, FsPath::new("/media"))
            .into_iter()
            .map(|(remote, local)| {
                let same = FsPath::new(&remote).is_dir().then(|| remote.clone());
                json!({ "remote": remote, "local": local.or(same) })
            })
            .collect();
        Ok(Json(json!({ "version": version, "series": series.len(), "movies": movies.len(), "folders": folders })))
    })
    .await
}

async fn add_library(State(app): Shared, Json(form): Json<library::Form>) -> Answer {
    save_library(app, None, form).await
}

async fn change_library(State(app): Shared, Path(id): Path<i64>, Json(form): Json<library::Form>) -> Answer {
    save_library(app, Some(id), form).await
}

async fn save_library(app: Arc<App>, id: Option<i64>, form: library::Form) -> Answer {
    work(app, move |app| {
        let before = id.map(|id| library_of(&app, id)).transpose()?;
        let id = library::save(&app.db, id, form)?;
        // the numbers of its films mean something else at another address
        let from = |l: &library::Library| [l.url.clone(), l.sonarr.url.clone(), l.radarr.url.clone()];
        let now = library_of(&app, id)?;
        if before.is_none_or(|before| from(&before) != from(&now)) {
            catalog::forget_posters(&app, id);
        }
        catalog::refresh(&app, id, true);
        Ok(Json(json!({ "id": id })))
    })
    .await
}

async fn delete_library(State(app): Shared, Path(id): Path<i64>) -> Answer {
    work(app, move |app| {
        queue::cancel(&app, Scope::Library(id))?;
        library::delete(&app.db, id)?;
        catalog::forget_posters(&app, id);
        app.emit("library", json!({ "id": id }));
        Ok(Json(json!({})))
    })
    .await
}

async fn refresh_library(State(app): Shared, Path(id): Path<i64>) -> Answer {
    work(app, move |app| {
        library_of(&app, id)?;
        catalog::refresh(&app, id, true);
        Ok(Json(json!({})))
    })
    .await
}

#[derive(Deserialize)]
struct ImportQuery {
    #[serde(default)]
    offset: i64,
}

async fn import_log(State(app): Shared, Path(id): Path<i64>, Query(q): Query<ImportQuery>, body: Bytes) -> Answer {
    work(app, move |app| {
        let l = library_of(&app, id)?;
        let (added, skipped) = import::import(&app, &l, &String::from_utf8_lossy(&body), q.offset)?;
        catalog::refresh(&app, id, true);
        Ok(Json(json!({ "added": added, "skipped": skipped })))
    })
    .await
}

fn kind_of(kind: &str) -> Answer<&'static str> {
    match kind {
        "series" => Ok("series"),
        "movies" => Ok("movies"),
        _ => Err(Failure(StatusCode::NOT_FOUND, "There is nothing here".into())),
    }
}

async fn titles(State(app): Shared, Path((id, kind)): Path<(i64, String)>) -> Answer {
    work(app, move |app| {
        let kind = kind_of(&kind)?;
        catalog::refresh_if_old(&app, &library_of(&app, id)?);
        Ok(Json(json!(catalog::titles(&app, id, kind)?)))
    })
    .await
}

async fn title(State(app): Shared, Path((id, kind, title)): Path<(i64, String, i64)>) -> Answer {
    work(app, move |app| {
        let kind = kind_of(&kind)?;
        Ok(Json(catalog::detail(&app, &library_of(&app, id)?, kind, title)?))
    })
    .await
}

async fn poster(State(app): Shared, Path((id, kind, title)): Path<(i64, String, i64)>) -> Answer<Response> {
    work(app, move |app| {
        let kind = kind_of(&kind)?;
        let picture =
            catalog::poster(&app, &library_of(&app, id)?, kind, title)?.ok_or_else(|| not_found("This poster"))?;
        let mime = match picture.get(..4) {
            Some(b"\x89PNG") => "image/png",
            Some(b"RIFF") => "image/webp",
            _ => "image/jpeg",
        };
        Ok(([(header::CONTENT_TYPE, mime), (header::CACHE_CONTROL, "private, max-age=604800")], picture)
            .into_response())
    })
    .await
}

// ---- subtitles and results ----

#[derive(Deserialize)]
struct Filter {
    library: Option<i64>,
    #[serde(default)]
    status: String,
    #[serde(default)]
    q: String,
    #[serde(default)]
    offset: i64,
}

const PAGE: i64 = 50;

impl Filter {
    /// Conditions on the subtitle `s` and title `t`, with `status` being the column to compare.
    fn sql(&self, status: &str) -> (String, Vec<Sql>) {
        let (mut sql, mut values) = (String::from("1 = 1"), Vec::new());
        if let Some(l) = self.library {
            sql += " AND s.library_id = ?";
            values.push(Sql::from(l));
        }
        let wanted: Vec<&str> = self.status.split(',').filter(|s| !s.is_empty()).collect();
        if !wanted.is_empty() {
            sql += &format!(" AND {status} IN ({})", vec!["?"; wanted.len()].join(", "));
            values.extend(wanted.iter().map(|s| Sql::from(s.to_string())));
        }
        for word in self.q.split_whitespace() {
            sql += " AND (coalesce(t.title, '') || ' ' || s.name || ' ' || s.path) LIKE ? ESCAPE '\\'";
            let word = word.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_");
            values.push(Sql::from(format!("%{word}%")));
        }
        (sql, values)
    }
}

const JOINS: &str = "JOIN libraries l ON l.id = s.library_id
    LEFT JOIN titles t ON t.library_id = s.library_id AND t.kind = s.kind AND t.id = s.title_id";

async fn subtitles(State(app): Shared, Query(f): Query<Filter>) -> Answer {
    work(app, move |app| {
        let (sql, mut values) = f.sql("s.status");
        let c = app.db.get();
        let total: i64 = c.query_row(
            &format!("SELECT count(*) FROM subtitles s {JOINS} WHERE s.listed = 1 AND {sql}"),
            params_from_iter(&values),
            |r| r.get(0),
        )?;
        values.extend([Sql::from(PAGE), Sql::from(f.offset)]);
        let mut q = c.prepare(&format!(
            "SELECT *, (SELECT message FROM results WHERE subtitle_id = x.id ORDER BY at DESC, id DESC LIMIT 1) AS message
             FROM ({} WHERE s.listed = 1 AND {sql} ORDER BY s.synced DESC, s.id LIMIT ? OFFSET ?) x",
            catalog::SUBTITLE
        ))?;
        let rows = q.query_map(params_from_iter(&values), |r| {
            let mut row = catalog::subtitle_row(r)?;
            row["message"] = r.get::<_, Option<String>>("message")?.into();
            Ok(row)
        })?;
        let rows: Vec<Value> = rows.collect::<Result<_, _>>()?;
        Ok(Json(json!({ "total": total, "rows": rows })))
    })
    .await
}

fn result_row(r: &rusqlite::Row) -> rusqlite::Result<Value> {
    let report: Option<String> = r.get("report")?;
    Ok(json!({
        "id": r.get::<_, i64>("id")?, "at": r.get::<_, i64>("at")?, "status": r.get::<_, String>("status")?,
        "seconds": r.get::<_, Option<i64>>("seconds")?, "message": r.get::<_, String>("message")?,
        "report": report.and_then(|t| serde_json::from_str::<Value>(&t).ok()),
        "backup": r.get::<_, Option<String>>("backup")?.is_some(),
    }))
}

async fn subtitle(State(app): Shared, Path(id): Path<i64>) -> Answer {
    work(app, move |app| {
        let c = app.db.get();
        let mut row = c
            .query_row(&format!("{} WHERE s.id = ?", catalog::SUBTITLE), [id], catalog::subtitle_row)
            .optional()?
            .ok_or_else(|| not_found("This subtitle"))?;
        let mut q = c.prepare("SELECT * FROM results WHERE subtitle_id = ? ORDER BY at DESC, id DESC LIMIT 100")?;
        row["results"] = q.query_map([id], result_row)?.collect::<Result<Vec<_>, _>>()?.into();
        let busy: Option<i64> = c
            .query_row(
                "SELECT job_id FROM tasks WHERE subtitle_id = ? AND state IN ('queued', 'running') LIMIT 1",
                [id],
                |r| r.get(0),
            )
            .optional()?;
        row["job"] = busy.into();
        Ok(Json(row))
    })
    .await
}

async fn activity(State(app): Shared, Query(f): Query<Filter>) -> Answer {
    work(app, move |app| {
        let (sql, mut values) = f.sql("r.status");
        let c = app.db.get();
        let from = format!("FROM results r JOIN subtitles s ON s.id = r.subtitle_id {JOINS} WHERE {sql}");
        let total: i64 = c.query_row(&format!("SELECT count(*) {from}"), params_from_iter(&values), |r| r.get(0))?;
        values.extend([Sql::from(PAGE), Sql::from(f.offset)]);
        Ok(Json(json!({ "total": total, "rows": results(&c, &from, &values)? })))
    })
    .await
}

fn results(c: &rusqlite::Connection, from: &str, values: &[Sql]) -> anyhow::Result<Vec<Value>> {
    let mut q = c.prepare(&format!(
        "SELECT r.*, s.id AS subtitle, s.name, s.kind, s.title_id, s.library_id, s.season, s.episode, s.language, s.flag,
             t.title, l.name AS library {from} ORDER BY r.at DESC, r.id DESC LIMIT ? OFFSET ?"
    ))?;
    let rows = q.query_map(params_from_iter(values), |r| {
        let mut v = result_row(r)?;
        for key in ["subtitle", "title_id", "library_id", "season", "episode"] {
            v[key] = r.get::<_, Option<i64>>(key)?.into();
        }
        for key in ["name", "kind", "language", "flag", "title", "library"] {
            v[key] = r.get::<_, Option<String>>(key)?.into();
        }
        Ok(v)
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}

async fn restore(State(app): Shared, Path(id): Path<i64>) -> Answer {
    work(app, move |app| {
        worker::restore(&app, id)?;
        Ok(Json(json!({})))
    })
    .await
}

#[derive(Deserialize)]
struct OverviewQuery {
    #[serde(default)]
    offset: i64,
}

async fn overview(State(app): Shared, Query(q): Query<OverviewQuery>) -> Answer {
    work(app, move |app| {
        let c = app.db.get();
        let pairs = |sql: &str, values: &[Sql]| -> anyhow::Result<Vec<(Value, i64)>> {
            let mut q = c.prepare(sql)?;
            let rows = q.query_map(params_from_iter(values), |r| {
                let key = match r.get(0)? {
                    Sql::Text(s) => s.into(),
                    Sql::Integer(n) => n.into(),
                    _ => Value::Null,
                };
                Ok((key, r.get(1)?))
            })?;
            Ok(rows.collect::<Result<_, _>>()?)
        };
        let as_map = |rows: Vec<(Value, i64)>| -> HashMap<String, i64> {
            rows.into_iter().filter_map(|(k, n)| Some((k.as_str()?.to_owned(), n))).collect()
        };
        let status = as_map(pairs("SELECT status, count(*) FROM subtitles WHERE listed = 1 GROUP BY status", &[])?);
        let methods = as_map(pairs("SELECT method, count(*) FROM subtitles WHERE listed = 1 AND method IS NOT NULL GROUP BY method", &[])?);
        // how far off the synced subtitles were
        let was = pairs(
            "SELECT CASE WHEN was < 0.25 THEN 0 WHEN was < 0.5 THEN 1 WHEN was < 1 THEN 2 WHEN was < 2 THEN 3
                 WHEN was < 5 THEN 4 WHEN was < 10 THEN 5 ELSE 6 END, count(*)
             FROM subtitles WHERE listed = 1 AND status = 'synced' AND was IS NOT NULL GROUP BY 1",
            &[],
        )?;
        let shift = -q.offset * 60;
        let today = (crate::db::now() + shift).div_euclid(86400);
        let mut days = vec![[0i64; 3]; 30];
        let mut s = c.prepare(
            "SELECT (at + ?1) / 86400, status, count(*) FROM results WHERE at >= ?2 AND status IN ('synced', 'in_sync', 'still_off', 'failed') GROUP BY 1, 2",
        )?;
        let mut rows = s.query(params![shift, (today - 29) * 86400 - shift])?;
        while let Some(r) = rows.next()? {
            let at = (r.get::<_, i64>(0)? - (today - 29)).clamp(0, 29) as usize;
            let what = match r.get::<_, String>(1)?.as_str() {
                "synced" => 0,
                "in_sync" => 1,
                _ => 2,
            };
            days[at][what] += r.get::<_, i64>(2)?;
        }
        let error: Option<f64> = c
            .query_row(
                "SELECT error FROM subtitles WHERE listed = 1 AND status IN ('synced', 'in_sync') AND error IS NOT NULL ORDER BY error
                 LIMIT 1 OFFSET (SELECT count(*) / 2 FROM subtitles WHERE listed = 1 AND status IN ('synced', 'in_sync') AND error IS NOT NULL)",
                [],
                |r| r.get(0),
            )
            .optional()?;
        let recent = results(
            &c,
            &format!("FROM results r JOIN subtitles s ON s.id = r.subtitle_id {JOINS}"),
            &[Sql::from(8), Sql::from(0)],
        )?;
        Ok(Json(json!({ "status": status, "methods": methods, "was": was, "today": today, "days": days, "error": error, "recent": recent })))
    })
    .await
}

// ---- jobs ----

#[derive(Deserialize)]
struct JobQuery {
    limit: Option<i64>,
}

async fn jobs(State(app): Shared, Query(q): Query<JobQuery>) -> Answer {
    work(app, move |app| Ok(Json(queue::jobs(&app, q.limit.unwrap_or(50).clamp(1, 500))?))).await
}

async fn job(State(app): Shared, Path(id): Path<i64>, Query(q): Query<JobQuery>) -> Answer {
    work(app, move |app| queue::job(&app, id, q.limit)?.map(Json).ok_or_else(|| not_found("This job"))).await
}

async fn task_log(State(app): Shared, Path(id): Path<i64>) -> Answer {
    work(app, move |app| Ok(Json(json!(queue::log(&app, id)?)))).await
}

#[derive(Deserialize)]
struct CancelQuery {
    task: Option<i64>,
    /// Also the jobs that were started together with this one.
    #[serde(default)]
    batch: bool,
}

async fn cancel_job(State(app): Shared, Path(id): Path<i64>, Query(q): Query<CancelQuery>) -> Answer {
    work(app, move |app| {
        let scope = match q.task {
            Some(task) => Scope::Task { job: id, task },
            None if q.batch => Scope::Batch(id),
            None => Scope::Job(id),
        };
        queue::cancel(&app, scope)?;
        Ok(Json(json!({})))
    })
    .await
}

async fn retry_job(State(app): Shared, Path(id): Path<i64>) -> Answer {
    work(app, move |app| Ok(Json(json!({ "tasks": queue::retry(&app, id)? })))).await
}

#[derive(Deserialize)]
struct QueueForm {
    paused: bool,
}

async fn set_queue(State(app): Shared, Json(f): Json<QueueForm>) -> Answer {
    work(app, move |app| {
        queue::set_paused(&app, f.paused)?;
        Ok(Json(json!({})))
    })
    .await
}

/// What to work on. Everything left out means all of it.
#[derive(Default, Deserialize)]
struct JobForm {
    action: String,
    library: i64,
    kind: Option<String>,
    title: Option<i64>,
    season: Option<i64>,
    #[serde(default)]
    subtitles: Vec<i64>,
    #[serde(default)]
    languages: Vec<String>,
    #[serde(default)]
    only: Vec<String>,
    /// Missing subtitles to search for.
    #[serde(default)]
    missing: Vec<Missing>,
}

#[derive(Deserialize)]
struct Missing {
    episode: Option<i64>,
    label: String,
    language: String,
    #[serde(default)]
    hi: bool,
    #[serde(default)]
    forced: bool,
}

async fn add_job(State(app): Shared, Json(f): Json<JobForm>) -> Answer {
    work(app, move |app| {
        let l = library_of(&app, f.library)?;
        let title: Option<String> = match (&f.kind, f.title) {
            (Some(kind), Some(id)) => app
                .db
                .get()
                .query_row(
                    "SELECT title FROM titles WHERE library_id = ? AND kind = ? AND id = ?",
                    params![l.id, kind, id],
                    |r| r.get(0),
                )
                .optional()?,
            _ => None,
        };
        let (action, (tasks, unknown)) = match f.action.as_str() {
            "sync" => ("sync", chosen(&app, &f, "sync")?),
            "replace" => ("replace", chosen(&app, &f, "replace")?),
            "search" => ("search", (searches(&app, &l, &f)?, 0)),
            _ => return Err(anyhow!("unknown action").into()),
        };
        if tasks.is_empty() {
            return Err(nothing_to_do(unknown).into());
        }
        let mut detail: Vec<String> =
            f.season.map(|s| if s == 0 { "Specials".into() } else { format!("Season {s}") }).into_iter().collect();
        if tasks.len() == 1 && tasks[0].label != title.as_deref().unwrap_or("") {
            detail = vec![tasks[0].label.clone()];
        }
        if !f.languages.is_empty() {
            detail.push(f.languages.join(", "));
        }
        let label = title.unwrap_or_else(|| match f.kind.as_deref() {
            _ if !f.subtitles.is_empty() => "Selected subtitles".into(),
            Some("series") => format!("All shows in {}", l.name),
            Some("movies") => format!("All movies in {}", l.name),
            _ => l.name.clone(),
        });
        let job = NewJob { library: l.id, action, source: "manual", label: &label, detail: &detail.join(" · ") };
        let added = queue::add_jobs(&app, vec![(job, tasks)])?;
        Ok(Json(summary(&added, unknown)))
    })
    .await
}

fn nothing_to_do(unknown: usize) -> anyhow::Error {
    if unknown > 0 {
        anyhow!("Bazarr doesn't know the show or movie, so it can't look for another subtitle")
    } else {
        anyhow!("There is nothing to do: no subtitle matches")
    }
}

/// What was added, and how much was left out for which reason.
fn summary(added: &Added, unknown: usize) -> Value {
    json!({ "id": added.jobs.first(), "jobs": added.jobs.len(), "added": added.tasks, "busy": added.busy, "unknown": unknown })
}

/// The listed subtitles a job is about, as its tasks. The number is of those that can't be replaced, because Bazarr
/// doesn't know what they belong to.
fn chosen(app: &App, f: &JobForm, action: &'static str) -> anyhow::Result<(Vec<NewTask>, usize)> {
    let list = |v: Vec<Value>| Value::from(v).to_string();
    let c = app.db.get();
    let mut q = c.prepare(
        "SELECT s.id, s.video, s.name, s.season, s.episode, s.language, s.flag, s.kind, s.title_id, s.episode_id, t.title
         FROM subtitles s LEFT JOIN titles t ON t.library_id = s.library_id AND t.kind = s.kind AND t.id = s.title_id
         WHERE s.listed = 1 AND s.library_id = ?1 AND (?2 IS NULL OR s.kind = ?2) AND (?3 IS NULL OR s.title_id = ?3)
             AND (?4 IS NULL OR s.season = ?4)
             AND (?5 = '[]' OR s.id IN (SELECT value FROM json_each(?5)))
             AND (?6 = '[]' OR s.language IN (SELECT value FROM json_each(?6)))
             AND (?7 = '[]' OR s.status IN (SELECT value FROM json_each(?7)))
         ORDER BY t.title, s.season, s.episode, s.video, s.language",
    )?;
    let one = f.title.is_some();
    let rows = q.query_map(
        params![
            f.library,
            f.kind,
            f.title,
            f.season,
            list(f.subtitles.iter().map(|&i| i.into()).collect()),
            list(f.languages.iter().map(|s| s.as_str().into()).collect()),
            list(f.only.iter().map(|s| s.as_str().into()).collect()),
        ],
        |r| {
            let number = worker::number(r.get(3)?, r.get(4)?);
            let (name, title): (String, Option<String>) = (r.get(2)?, r.get(10)?);
            let label = match (number.is_empty(), title) {
                (false, Some(title)) if !one => format!("{title} {number} {name}"),
                (false, _) => format!("{number} {name}"),
                (true, _) => name,
            };
            let flag: String = r.get(6)?;
            let (kind, title_id, episode): (Option<String>, Option<i64>, Option<i64>) =
                (r.get(7)?, r.get(8)?, r.get(9)?);
            let item = match (kind.as_deref(), title_id, episode) {
                (Some("series"), Some(series), Some(episode)) => {
                    json!({ "kind": "series", "series": series, "episode": episode })
                }
                (Some("movies"), Some(movie), _) => json!({ "kind": "movies", "movie": movie }),
                _ => Value::Null,
            };
            Ok(NewTask {
                subtitle: Some(r.get(0)?),
                action,
                video: r.get(1)?,
                label,
                language: r.get(5)?,
                data: if action == "sync" {
                    json!({})
                } else {
                    json!({ "item": item, "hi": flag == "hi", "forced": flag == "forced" })
                },
            })
        },
    )?;
    let mut tasks: Vec<NewTask> = rows.collect::<Result<_, _>>()?;
    let all = tasks.len();
    tasks.retain(|t| action == "sync" || !t.data["item"].is_null());
    let unknown = all - tasks.len();
    Ok((tasks, unknown))
}

// ---- problems ----

const PROBLEMS: [&str; 2] = ["still_off", "failed"];

/// The subtitles that have a problem right now, by library. `status` and `offset` of the filter don't matter.
fn with_problems(app: &App, mut f: Filter) -> anyhow::Result<Vec<(Library, Vec<i64>)>> {
    f.status = PROBLEMS.join(",");
    let (sql, values) = f.sql("s.status");
    let mut ids: HashMap<i64, Vec<i64>> = HashMap::new();
    {
        let c = app.db.get();
        let mut q =
            c.prepare(&format!("SELECT s.library_id, s.id FROM subtitles s {JOINS} WHERE s.listed = 1 AND {sql}"))?;
        let mut rows = q.query(params_from_iter(&values))?;
        while let Some(r) = rows.next()? {
            ids.entry(r.get(0)?).or_default().push(r.get(1)?);
        }
    }
    Ok(library::all(&app.db)?.into_iter().filter_map(|l| Some((ids.remove(&l.id)?, l))).map(|(i, l)| (l, i)).collect())
}

/// How many subtitles syncing again or replacing would be about, for the question before it.
async fn problems(State(app): Shared, Query(f): Query<Filter>) -> Answer {
    work(app, move |app| {
        let mut libraries = Vec::new();
        for (l, ids) in with_problems(&app, f)? {
            // the same order as when they are added: what Bazarr doesn't know is left out first
            let (busy, unknown, both): (i64, i64, i64) = app.db.get().query_row(
                "SELECT coalesce(sum(busy), 0), coalesce(sum(unknown), 0), coalesce(sum(busy AND unknown), 0) FROM (
                     SELECT EXISTS (SELECT 1 FROM tasks WHERE subtitle_id = s.id AND state IN ('queued', 'running')) AS busy,
                         (s.title_id IS NULL OR s.kind IS NULL OR (s.kind = 'series' AND s.episode_id IS NULL)) AS unknown
                     FROM subtitles s WHERE s.id IN (SELECT value FROM json_each(?)))",
                [json!(ids).to_string()],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )?;
            libraries.push(json!({
                "id": l.id, "name": l.name, "total": ids.len(), "busy": busy, "unknown": unknown, "both": both,
            }));
        }
        Ok(Json(json!(libraries)))
    })
    .await
}

#[derive(Deserialize)]
struct FixForm {
    action: String,
    #[serde(flatten)]
    filter: Filter,
}

/// Syncs or replaces all subtitles with a problem: one job for each library, which can be cancelled together.
async fn fix_problems(State(app): Shared, Json(f): Json<FixForm>) -> Answer {
    work(app, move |app| {
        let action = match f.action.as_str() {
            "sync" => "sync",
            "replace" => "replace",
            _ => return Err(anyhow!("unknown action").into()),
        };
        let (mut parts, mut unknown) = (Vec::new(), 0);
        for (l, subtitles) in with_problems(&app, f.filter)? {
            let only = PROBLEMS.map(str::to_owned).to_vec();
            let form = JobForm { library: l.id, subtitles, only, ..Default::default() };
            let (tasks, left_out) = chosen(&app, &form, action)?;
            unknown += left_out;
            if !tasks.is_empty() {
                parts.push((l, tasks));
            }
        }
        if parts.is_empty() {
            return Err(nothing_to_do(unknown).into());
        }
        let labels: Vec<String> = parts.iter().map(|(l, _)| format!("problem subtitles in {}", l.name)).collect();
        let jobs = parts
            .into_iter()
            .zip(&labels)
            .map(|((l, tasks), label)| (NewJob { library: l.id, action, source: "manual", label, detail: "" }, tasks));
        let added = queue::add_jobs(&app, jobs.collect())?;
        Ok(Json(summary(&added, unknown)))
    })
    .await
}

fn searches(app: &App, l: &Library, f: &JobForm) -> anyhow::Result<Vec<NewTask>> {
    let title = f.title.context("no show or movie was chosen")?;
    let b = Bazarr::of(l);
    let videos: HashMap<Option<i64>, String> = if f.kind.as_deref() == Some("series") {
        b.episodes(&[title])?.into_iter().filter_map(|e| Some((Some(e.id), l.to_local(&e.path)?))).collect()
    } else {
        b.movies(Some(title))?.into_iter().filter_map(|m| Some((None, l.to_local(&m.path)?))).collect()
    };
    let _ = app;
    Ok(f.missing
        .iter()
        .filter_map(|m| {
            let item = match m.episode {
                Some(episode) => json!({ "kind": "series", "series": title, "episode": episode }),
                None => json!({ "kind": "movies", "movie": title }),
            };
            Some(NewTask {
                subtitle: None,
                action: "search",
                video: videos.get(&m.episode)?.clone(),
                label: m.label.clone(),
                language: m.language.clone(),
                data: json!({ "item": item, "hi": m.hi, "forced": m.forced }),
            })
        })
        .collect())
}

// ---- settings ----

async fn settings(State(app): Shared) -> Answer {
    work(app, |app| {
        let size = |name: &str| -> u64 {
            std::fs::read_dir(app.folder(name)).into_iter().flatten().flatten().filter_map(|e| Some(e.metadata().ok()?.len())).sum()
        };
        let c = &app.config;
        let speech = c.speech.as_ref().map(|s| {
            let model = crate::engine::models::find(&s.name);
            json!({
                "model": s.name, "threads": s.threads, "beam": s.beam, "size": model.map(|m| m.size),
                "ready": crate::engine::models::file(&app.folder("models"), &s.name).exists(),
            })
        });
        Ok(Json(json!({
            "token": app.db.secret("webhook_token")?,
            "login": c.login.is_some(),
            "speech": speech,
            "workers": c.sync_workers,
            "catch_up": c.catch_up.map(|d| d.as_secs() / 60),
            "backup_days": c.backup_days,
            "storage": { "cache": size("cache"), "backups": size("backups"), "models": size("models"), "posters": size("posters") },
        })))
    })
    .await
}

async fn new_token(State(app): Shared) -> Answer {
    work(app, |app| {
        let token = crate::db::random_hex::<32>();
        app.db.set("webhook_token", &token)?;
        Ok(Json(json!({ "token": token })))
    })
    .await
}

// ---- webhook ----

const VIDEOS: [&str; 12] = ["mkv", "mp4", "avi", "m4v", "ts", "m2ts", "mov", "wmv", "mpg", "mpeg", "webm", "flv"];

/// Takes `video&subtitle`, which is what curl makes of two --data-raw options, or the same as JSON.
fn read_hook(body: &str) -> Option<(String, String)> {
    #[derive(Deserialize)]
    struct Hook {
        video: String,
        subtitle: String,
    }
    let body = body.trim();
    if let Ok(h) = serde_json::from_str::<Hook>(body) {
        return Some((h.video, h.subtitle));
    }
    body.match_indices("&/").find_map(|(at, _)| {
        let (video, subtitle) = (&body[..at], &body[at + 1..]);
        let ext = video.rsplit_once('.')?.1.to_lowercase();
        (video.starts_with('/') && VIDEOS.contains(&ext.as_str())).then(|| (video.to_owned(), subtitle.to_owned()))
    })
}

/// Bazarr calls this after every download. The answer ends up in Bazarr's log, so it is plain text.
async fn webhook(State(app): Shared, slug: Option<Path<String>>, headers: HeaderMap, body: Bytes) -> Response {
    let answer = work(app, move |app| {
        let bearer = headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()?.strip_prefix("Bearer "));
        let key = headers.get("x-api-key").and_then(|v| v.to_str().ok()).or(bearer).unwrap_or_default();
        if !auth::same(key, &app.db.secret("webhook_token")?) {
            return Err(Failure(
                StatusCode::UNAUTHORIZED,
                "wrong or missing key, copy the command from the dashboard's settings again".into(),
            ));
        }
        let l = match &slug {
            Some(Path(slug)) => library::by_slug(&app.db, slug)?,
            None => library::all(&app.db)?.into_iter().next(),
        };
        let l = l.ok_or_else(|| Failure(StatusCode::NOT_FOUND, "the dashboard has no such library".into()))?;
        let (video, subtitle) = read_hook(&String::from_utf8_lossy(&body))
            .ok_or_else(|| anyhow!("expected the paths of a video and its subtitle"))?;
        let local = |path: &str| {
            l.to_local(path).ok_or_else(|| {
                Failure(StatusCode::UNPROCESSABLE_ENTITY, format!("no folder of {} covers {path}", l.name))
            })
        };
        let (video, subtitle) = (local(&video)?, local(&subtitle)?);
        Ok(match worker::queue_download(&app, &l, &video, &subtitle, "bazarr")? {
            Some(job) => (StatusCode::ACCEPTED, format!("queued as job {job}")),
            None => (StatusCode::OK, "already queued".into()),
        })
    })
    .await;
    let (status, text) = answer.unwrap_or_else(|f| (f.0, f.1));
    if !status.is_success() {
        eprintln!("webhook: {text}");
    }
    (status, format!("alass-dashboard: {text}\n")).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_bazarrs_message() {
        let got = |s: &str| read_hook(s).map(|(a, b)| format!("{a}|{b}"));
        assert_eq!(got("/tv/A & B/x.mkv&/tv/A & B/x.en.srt\n").as_deref(), Some("/tv/A & B/x.mkv|/tv/A & B/x.en.srt"));
        assert_eq!(got("/tv/A&/B/x.mkv&/tv/A&/B/x.en.srt").as_deref(), Some("/tv/A&/B/x.mkv|/tv/A&/B/x.en.srt"));
        assert_eq!(got(r#"{"video":"/a.mkv","subtitle":"/a.srt"}"#).as_deref(), Some("/a.mkv|/a.srt"));
        assert_eq!(got("{{episode}}&{{subtitles}}"), None);
    }
}
