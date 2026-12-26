//! The parts of Bazarr's API this program uses.

use crate::library::{Library, Server};
use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Deserializer, de::DeserializeOwned};
use std::{sync::LazyLock, time::Duration};

const MAX_ANSWER: u64 = 256 << 20;

static HTTP: LazyLock<ureq::Agent> = LazyLock::new(|| {
    ureq::Agent::config_builder()
        .timeout_connect(Some(Duration::from_secs(10)))
        .timeout_global(Some(Duration::from_secs(300)))
        .http_status_as_error(false)
        .user_agent("alass-dashboard")
        // nothing is asked while nobody uses the dashboard, so don't hold connections open
        .max_idle_connections(2)
        .max_idle_age(Duration::from_secs(10))
        .build()
        .into()
});

pub struct Bazarr<'a> {
    url: &'a str,
    key: &'a str,
}

/// Older versions send null where newer ones send an empty value.
fn or_default<'de, D: Deserializer<'de>, T: Default + Deserialize<'de>>(d: D) -> Result<T, D::Error> {
    Ok(Option::deserialize(d)?.unwrap_or_default())
}

#[derive(Deserialize)]
struct Data<T> {
    data: T,
}

#[derive(Deserialize)]
pub struct Series {
    #[serde(rename = "sonarrSeriesId")]
    pub id: i64,
    #[serde(default, deserialize_with = "or_default")]
    pub title: String,
    #[serde(default, deserialize_with = "or_default")]
    pub year: String,
    #[serde(default, deserialize_with = "or_default")]
    pub path: String,
    pub poster: Option<String>,
    #[serde(rename = "episodeFileCount", default, deserialize_with = "or_default")]
    pub files: i64,
    #[serde(rename = "episodeMissingCount", default, deserialize_with = "or_default")]
    pub missing: i64,
}

#[derive(Deserialize)]
pub struct Movie {
    #[serde(rename = "radarrId")]
    pub id: i64,
    #[serde(default, deserialize_with = "or_default")]
    pub title: String,
    #[serde(default, deserialize_with = "or_default")]
    pub year: String,
    #[serde(default, deserialize_with = "or_default")]
    pub path: String,
    pub poster: Option<String>,
    #[serde(default, deserialize_with = "or_default")]
    pub subtitles: Vec<Subtitle>,
    #[serde(rename = "missing_subtitles", default, deserialize_with = "or_default")]
    pub missing: Vec<Language>,
}

#[derive(Deserialize)]
pub struct Episode {
    #[serde(rename = "sonarrEpisodeId")]
    pub id: i64,
    #[serde(rename = "sonarrSeriesId")]
    pub series: i64,
    pub season: i64,
    pub episode: i64,
    #[serde(default, deserialize_with = "or_default")]
    pub title: String,
    #[serde(default, deserialize_with = "or_default")]
    pub path: String,
    #[serde(default, deserialize_with = "or_default")]
    pub subtitles: Vec<Subtitle>,
    #[serde(rename = "missing_subtitles", default, deserialize_with = "or_default")]
    pub missing: Vec<Language>,
}

#[derive(Deserialize)]
pub struct Subtitle {
    #[serde(flatten)]
    pub language: Language,
    /// None for a track inside the video.
    pub path: Option<String>,
}

#[derive(Clone, Debug, Deserialize, serde::Serialize)]
pub struct Language {
    #[serde(default, deserialize_with = "or_default")]
    pub name: String,
    #[serde(default, deserialize_with = "or_default")]
    pub code2: String,
    #[serde(default, deserialize_with = "or_default")]
    pub hi: bool,
    #[serde(default, deserialize_with = "or_default")]
    pub forced: bool,
}

#[derive(Deserialize)]
pub struct Download {
    pub subtitles_path: Option<String>,
    #[serde(rename = "sonarrSeriesId")]
    pub series: Option<i64>,
    #[serde(rename = "sonarrEpisodeId")]
    pub episode: Option<i64>,
    #[serde(rename = "radarrId")]
    pub movie: Option<i64>,
    pub provider: Option<String>,
    pub subs_id: Option<String>,
    #[serde(default, deserialize_with = "or_default")]
    pub action: i64,
    #[serde(default, deserialize_with = "or_default")]
    pub blacklisted: bool,
}

/// A show's episode or a movie, as Bazarr identifies it.
#[derive(Clone, Copy, Debug, Deserialize, serde::Serialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Item {
    Series { series: i64, episode: i64 },
    Movies { movie: i64 },
}

impl Item {
    fn endpoint(&self) -> &'static str {
        match self {
            Item::Series { .. } => "episodes",
            Item::Movies { .. } => "movies",
        }
    }

    fn params(&self) -> Vec<(&'static str, String)> {
        match self {
            Item::Series { series, episode } => {
                vec![("seriesid", series.to_string()), ("episodeid", episode.to_string())]
            }
            Item::Movies { movie } => vec![("radarrid", movie.to_string())],
        }
    }
}

type Params<'p> = &'p [(&'p str, String)];

impl<'a> Bazarr<'a> {
    pub fn new(url: &'a str, key: &'a str) -> Self {
        Bazarr { url, key }
    }

    pub fn of(l: &'a Library) -> Self {
        Self::new(&l.url, &l.api_key)
    }

    fn send(&self, method: &str, path: &str, params: Params) -> Result<ureq::http::Response<ureq::Body>> {
        let url = format!("{}{path}", self.url);
        let pairs = params.iter().map(|(k, v)| (*k, v.as_str()));
        let sent = match method {
            "POST" => HTTP.post(&url).header("X-API-KEY", self.key).send_form(pairs),
            "PATCH" => HTTP.patch(&url).header("X-API-KEY", self.key).query_pairs(pairs).send_empty(),
            _ => HTTP.get(&url).header("X-API-KEY", self.key).query_pairs(pairs).call(),
        };
        let answer = sent.map_err(|e| anyhow!("Bazarr can't be reached at {}: {e}", self.url))?;
        match answer.status().as_u16() {
            200..=299 => Ok(answer),
            401 | 403 => bail!("Bazarr refused the API key"),
            code => {
                let said = answer.into_body().read_to_string().unwrap_or_default();
                let said = said.trim().trim_matches('"');
                let page = said.is_empty() || said.starts_with('<') || said.len() > 300;
                if page { bail!("Bazarr answered {code} for {path}") } else { bail!("Bazarr answered {code}: {said}") }
            }
        }
    }

    fn get<T: DeserializeOwned>(&self, path: &str, params: Params) -> Result<T> {
        let mut answer = self.send("GET", path, params)?;
        answer
            .body_mut()
            .with_config()
            .limit(MAX_ANSWER)
            .read_json()
            .with_context(|| format!("Bazarr gave an unexpected answer for {path}. Is {} really Bazarr?", self.url))
    }

    pub fn version(&self) -> Result<String> {
        #[derive(Deserialize)]
        struct Status {
            bazarr_version: String,
        }
        Ok(self.get::<Data<Status>>("/api/system/status", &[])?.data.bazarr_version)
    }

    pub fn series(&self) -> Result<Vec<Series>> {
        Ok(self.get::<Data<_>>("/api/series", &[])?.data)
    }

    pub fn movies(&self, only: Option<i64>) -> Result<Vec<Movie>> {
        let params: Vec<_> = only.iter().map(|id| ("radarrid[]", id.to_string())).collect();
        Ok(self.get::<Data<_>>("/api/movies", &params)?.data)
    }

    pub fn episodes(&self, series: &[i64]) -> Result<Vec<Episode>> {
        let params: Vec<_> = series.iter().map(|id| ("seriesid[]", id.to_string())).collect();
        Ok(self.get::<Data<_>>("/api/episodes", &params)?.data)
    }

    pub fn episode(&self, id: i64) -> Result<Vec<Episode>> {
        Ok(self.get::<Data<_>>("/api/episodes", &[("episodeid[]", id.to_string())])?.data)
    }

    pub fn history(&self, item: Item) -> Result<Vec<Download>> {
        let params: Vec<_> = item.params().into_iter().filter(|(k, _)| *k != "seriesid").collect();
        Ok(self.get::<Data<_>>(&format!("/api/{}/history", item.endpoint()), &params)?.data)
    }

    /// The latest downloads of all shows ("episodes") or movies ("movies").
    pub fn recent(&self, what: &str, count: usize) -> Result<Vec<Download>> {
        let params = [("start", "0".into()), ("length", count.to_string())];
        Ok(self.get::<Data<_>>(&format!("/api/{what}/history"), &params)?.data)
    }

    /// Asks for the best subtitle in a language. Bazarr replaces the file if it finds one, else leaves it alone.
    pub fn search(&self, item: Item, language: &str, hi: bool, forced: bool) -> Result<()> {
        let flag = |b: bool| if b { "True" } else { "False" }.to_owned();
        let mut params = item.params();
        params.extend([("language", language.to_owned()), ("hi", flag(hi)), ("forced", flag(forced))]);
        self.send("PATCH", &format!("/api/{}/subtitles", item.endpoint()), &params).map(drop)
    }

    /// Bans a subtitle: Bazarr deletes the file and looks for another one.
    pub fn blacklist(&self, item: Item, provider: &str, subs_id: &str, language: &str, path: &str) -> Result<()> {
        let mut params = item.params();
        params.extend([
            ("provider", provider.to_owned()),
            ("subs_id", subs_id.to_owned()),
            ("language", language.to_owned()),
            ("subtitles_path", path.to_owned()),
        ]);
        self.send("POST", &format!("/api/{}/blacklist", item.endpoint()), &params).map(drop)
    }

    /// Tells Bazarr to look at the files of a show or movie again.
    pub fn rescan(&self, item: Item) -> Result<()> {
        let (path, id) = match item {
            Item::Series { series, .. } => ("/api/series", ("seriesid", series.to_string())),
            Item::Movies { movie } => ("/api/movies", ("radarrid", movie.to_string())),
        };
        self.send("PATCH", path, &[id, ("action", "scan-disk".into())]).map(drop)
    }

    /// Whether anything waits or runs in Bazarr's own queue. Versions without a queue do the work before answering.
    pub fn busy(&self) -> Result<bool> {
        #[derive(Deserialize)]
        struct Job {
            status: Option<String>,
        }
        match self.get::<Data<Vec<Job>>>("/api/system/jobs", &[]) {
            Ok(jobs) => Ok(jobs.data.iter().any(|j| matches!(j.status.as_deref(), Some("pending" | "running")))),
            Err(e) if e.to_string().contains("404") => Ok(false),
            Err(e) => Err(e),
        }
    }

    pub fn poster(&self, path: &str) -> Result<Option<Vec<u8>>> {
        picture(self.send("GET", path, &[])?)
    }
}

/// A poster straight from Sonarr or Radarr, for a Bazarr whose pictures are behind a login.
pub fn arr_poster(server: &Server, id: i64) -> Result<Option<Vec<u8>>> {
    let url = format!("{}/api/v3/mediacover/{id}/poster-250.jpg", server.url);
    picture(HTTP.get(&url).header("X-Api-Key", &server.api_key).call()?)
}

fn picture(answer: ureq::http::Response<ureq::Body>) -> Result<Option<Vec<u8>>> {
    let ok = answer.status().is_success()
        && answer.headers().get("content-type").is_some_and(|t| t.as_bytes().starts_with(b"image/"));
    Ok(if ok { Some(answer.into_body().into_with_config().limit(4 << 20).read_to_vec()?) } else { None })
}
