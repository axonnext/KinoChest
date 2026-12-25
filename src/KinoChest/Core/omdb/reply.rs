//! OMDb's replies as they arrive, and what a failed one means.
use super::*;

/// Why an OMDb lookup did not produce a result. Messages never contain the request URL, which
/// carries the API key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OmdbError {
    /// OMDb answered definitively that nothing matches (`Movie not found!`, `Incorrect IMDb ID.`).
    NotFound(String),
    /// OMDb answered, but what it says about this title does not fit together or belongs to
    /// another title. That is no reason to stop asking about other titles.
    InvalidRecord(String),
    /// The API key is missing or invalid, or the daily request limit is used up. Every further
    /// request in this session would fail the same way.
    Fatal(String),
    /// Network trouble, a timeout, HTTP 429/5xx, or an unreadable response. Worth retrying later.
    Transient(String),
    /// The caller cancelled while a request was waiting or in flight.
    Cancelled,
}

impl fmt::Display for OmdbError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            OmdbError::NotFound(msg) => write!(f, "OMDb: {msg}"),
            OmdbError::Fatal(msg) => write!(f, "OMDb: {msg}"),
            OmdbError::InvalidRecord(msg) | OmdbError::Transient(msg) => write!(f, "{msg}"),
            OmdbError::Cancelled => write!(f, "Cancelled"),
        }
    }
}

/// An outage leaves the saved ID eligible for independent data sources.
/// A returned title that contradicts that ID must block automatic recovery.
pub(crate) enum IdLookupError {
    Request(OmdbError),
    Conflict(OmdbError),
}

impl IdLookupError {
    pub(super) fn into_error(self) -> OmdbError {
        match self {
            Self::Request(error) | Self::Conflict(error) => error,
        }
    }
}

/// OMDb title/episode payload. Episode responses (`&i=tt...&Season=&Episode=`, or `&i=` with an
/// episode ID) use the same field names plus `Season`, `Episode` and `seriesID`.
#[derive(Debug, Clone, Default, Deserialize)]
pub(super) struct OmdbTitleResponse {
    #[serde(rename = "Title")]
    pub(super) title: Option<String>,
    #[serde(rename = "Year")]
    pub(super) year: Option<String>,
    #[serde(rename = "Released")]
    pub(super) released: Option<String>,
    #[serde(rename = "Type")]
    pub(super) media_type: Option<String>,
    #[serde(rename = "imdbID")]
    pub(super) imdb_id: Option<String>,
    #[serde(rename = "totalSeasons")]
    pub(super) total_seasons: Option<String>,
    #[serde(rename = "imdbRating")]
    pub(super) imdb_rating: Option<String>,
    #[serde(rename = "Runtime")]
    pub(super) runtime: Option<String>,
    #[serde(rename = "Genre")]
    pub(super) genre: Option<String>,
    #[serde(rename = "Director")]
    pub(super) director: Option<String>,
    #[serde(rename = "Plot")]
    pub(super) plot: Option<String>,
    #[serde(rename = "Poster")]
    pub(super) poster: Option<String>,
    #[serde(rename = "Season")]
    pub(super) season: Option<String>,
    #[serde(rename = "Episode")]
    pub(super) episode: Option<String>,
    #[serde(rename = "seriesID")]
    pub(super) series_id: Option<String>,
    /// Each site's rating: IMDb's ("8.7/10"), Rotten Tomatoes' ("83%"), Metacritic's
    /// ("73/100"), as OMDb has them.
    #[serde(rename = "Ratings", default)]
    pub(super) ratings: Vec<OmdbRating>,
    /// Metacritic's score out of 100 ("73"), or "N/A".
    #[serde(rename = "Metascore")]
    pub(super) metascore: Option<String>,
}

/// One site's rating in OMDb's `Ratings`.
#[derive(Debug, Clone, Default, Deserialize)]
pub(super) struct OmdbRating {
    #[serde(rename = "Source", default)]
    pub(super) source: String,
    #[serde(rename = "Value", default)]
    pub(super) value: String,
}

impl OmdbTitleResponse {
    pub(super) fn has_type(&self, expected: &str) -> bool {
        self.media_type
            .as_deref()
            .is_some_and(|kind| kind.trim().eq_ignore_ascii_case(expected))
    }

    /// Check a successful title response before caching it or associating it with a file.
    pub(super) fn checked(
        mut self,
        expected_id: Option<&str>,
        kind: Option<&str>,
    ) -> Result<Self, OmdbError> {
        let id = self
            .imdb_id
            .as_deref()
            .and_then(provider_imdb_id)
            .ok_or_else(|| {
                OmdbError::InvalidRecord("OMDb returned an invalid or missing title ID".into())
            })?;
        if expected_id.is_some_and(|expected| expected != id.as_str())
            || self
                .title
                .as_deref()
                .is_none_or(|title| matches!(title.trim(), "" | "N/A"))
            || self
                .media_type
                .as_deref()
                .is_none_or(|value| value.trim().is_empty())
            || kind.is_some_and(|kind| !self.has_type(kind))
        {
            return Err(OmdbError::InvalidRecord(
                "OMDb returned an incomplete or inconsistent title".into(),
            ));
        }
        self.imdb_id = Some(id);
        Ok(self)
    }

    /// A placeholder or malformed entry may precede the usable value.
    fn rating_values<'a>(&'a self, source: &'a str) -> impl Iterator<Item = &'a str> {
        self.ratings
            .iter()
            .filter(move |rating| rating.source.trim() == source)
            .map(|rating| rating.value.trim())
    }

    /// Prefer the dedicated IMDb field, then the equivalent entry in Ratings.
    pub(super) fn imdb_score(&self) -> String {
        self.imdb_rating
            .as_deref()
            .into_iter()
            .chain(
                self.rating_values("Internet Movie Database")
                    .filter_map(|rating| rating.strip_suffix("/10")),
            )
            .map(str::trim)
            .find(|rating| imdb_data::tenths_of(rating.as_bytes()).is_some())
            .unwrap_or_default()
            .to_owned()
    }

    /// Rotten Tomatoes' score ("83%"); empty when OMDb has none.
    pub(super) fn rotten_tomatoes(&self) -> String {
        self.rating_values("Rotten Tomatoes")
            .find_map(tomatoes_score)
            .map(|score| format!("{score}%"))
            .unwrap_or_default()
    }

    /// Metacritic's score out of 100 ("73"): from `Ratings` ("73/100"), else `Metascore`; empty
    /// when OMDb has neither.
    pub(super) fn metacritic(&self) -> String {
        self.rating_values("Metacritic")
            .find_map(|value| score_out_of_100(value.strip_suffix("/100").unwrap_or(value)))
            .or_else(|| self.metascore.as_deref().and_then(score_out_of_100))
            .map(|score| score.to_string())
            .unwrap_or_default()
    }
}

pub(crate) fn tomatoes_score(value: &str) -> Option<u8> {
    score_out_of_100(value.trim().strip_suffix('%')?)
}

pub(crate) fn score_out_of_100(value: &str) -> Option<u8> {
    let digits = value.trim();
    if !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    digits.parse::<u8>().ok().filter(|score| *score <= 100)
}

/// One season of a series (`?i=<series>&Season=<n>`): how many episodes it numbers.
#[derive(Debug, Default, Deserialize)]
pub(super) struct OmdbSeasonResponse {
    #[serde(rename = "Season")]
    pub(super) season: Option<String>,
    #[serde(rename = "seriesID")]
    pub(super) series_id: Option<String>,
    #[serde(rename = "totalSeasons")]
    pub(super) total_seasons: Option<String>,
    #[serde(rename = "Episodes")]
    pub(super) episodes: Vec<OmdbSeasonEpisode>,
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct OmdbSeasonEpisode {
    #[serde(rename = "Title")]
    pub(super) title: Option<String>,
    #[serde(rename = "Released")]
    pub(super) released: Option<String>,
    #[serde(rename = "imdbRating")]
    pub(super) rating: Option<String>,
    #[serde(rename = "Episode")]
    pub(super) episode: Option<String>,
    #[serde(rename = "imdbID")]
    pub(super) imdb_id: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(super) struct OmdbSearchResponse {
    #[serde(rename = "Search")]
    pub(super) search: Vec<OmdbSearchHit>,
}

#[derive(Debug, Deserialize)]
pub(super) struct OmdbSearchHit {
    #[serde(rename = "Title", default)]
    pub(super) title: String,
    #[serde(rename = "Year", default)]
    pub(super) year: String,
    #[serde(rename = "imdbID", default)]
    pub(super) imdb_id: String,
    #[serde(rename = "Type", default)]
    pub(super) media_type: String,
}

/// OMDb reports logical failures in-band: `{"Response":"False","Error":"..."}`, with HTTP 200 for
/// "not found" and HTTP 401 for key and quota problems.
#[derive(Debug, Deserialize)]
struct OmdbEnvelope {
    #[serde(rename = "Response")]
    response: Option<String>,
    #[serde(rename = "Error")]
    error: Option<String>,
}

pub(super) fn clean_omdb_field(opt: Option<String>) -> String {
    omdb_value(opt.as_deref()).unwrap_or_default().to_owned()
}

pub(super) fn omdb_value(value: Option<&str>) -> Option<&str> {
    value
        .map(str::trim)
        .filter(|text| !crate::Core::scores::missing(text))
}

/// Maps OMDb's `Error` text onto [`OmdbError`]. Unknown messages count as transient, so a file is
/// retried on the next scan instead of being marked "looked up, nothing found".
pub(super) fn classify_omdb_error(message: &str) -> OmdbError {
    let lower = message.to_ascii_lowercase();
    if lower.contains("api key") {
        OmdbError::Fatal("the API key was refused; check it in Settings".to_string())
    } else if lower.contains("request limit") || lower.contains("daily limit") {
        OmdbError::Fatal("Request limit reached for the day".to_string())
    } else if lower.contains("not found") || lower.contains("incorrect imdb id") {
        OmdbError::NotFound("no matching title".to_string())
    } else if lower.contains("too many results") {
        OmdbError::NotFound("the search was too broad".to_string())
    } else {
        OmdbError::Transient("OMDb could not answer the request".to_string())
    }
}

/// Turns an HTTP status and body into a typed result.
pub(super) fn interpret_response<T: DeserializeOwned>(
    status: u16,
    body: &str,
) -> Result<T, OmdbError> {
    let envelope = replies::read::<OmdbEnvelope>(body);
    let failure = envelope.as_ref().ok().and_then(|reply| {
        (reply.response.as_deref() == Some("False"))
            .then(|| classify_omdb_error(reply.error.as_deref().unwrap_or_default()))
    });
    if matches!(status, 401 | 403) {
        return Err(match failure {
            Some(err @ OmdbError::Fatal(_)) => err,
            _ => OmdbError::Fatal("the request was refused; check the API key in Settings".into()),
        });
    }
    if !(200..300).contains(&status) {
        return Err(OmdbError::Transient(format!("OMDb returned HTTP {status}")));
    }
    if let Some(err) = failure {
        return Err(err);
    }
    if !matches!(envelope, Ok(reply) if reply.response.as_deref() == Some("True")) {
        return Err(OmdbError::Transient("Unexpected OMDb response".into()));
    }
    replies::read::<T>(body)
        .map_err(|e| OmdbError::Transient(format!("Unexpected OMDb response: {e}")))
}

/// Describes a transport error without echoing the URL (which contains the API key).
pub(super) fn describe_transport_error(err: &reqwest::Error) -> String {
    if err.is_timeout() {
        "OMDb did not respond in time".to_string()
    } else if err.is_connect() {
        "Could not connect to OMDb (check the internet connection)".to_string()
    } else {
        "Network error while contacting OMDb".to_string()
    }
}
