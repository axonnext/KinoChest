//! TMDB (The Movie Database, API v3) client for movies and TV shows.
//!
//! A scan finds each title once: a search by name (and year), then the title's details and, for a
//! show, each season its files are in. Everything is cached for the client's lifetime (one scan,
//! or one Fix Match), misses included, so a folder of 50 episodes of one show costs a search, the
//! show, and one request per season.
//!
//! Access needs the API Read Access Token from the user's TMDB account settings. It is sent only
//! in the `Authorization` header; it never appears in a URL, an error message, or a log line.
//! TMDB's shorter API Key works only as a URL parameter, so it is not used.

use crate::Core::{
    air_date::AirDate,
    omdb::{
        self, comparable_title, first_year_in, format_tv_series_years, has_every_word,
        normalize_imdb_id, possessive_first_word,
    },
    replies,
};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::{Duration, Instant};

const TMDB_ENDPOINT: &str = "https://api.themoviedb.org/3";
/// Posters are fetched 342 pixels wide: over four times a shelf cover's 80, so a cover stays
/// sharp on a high-density screen, at a fraction of the full image's size.
const POSTER_BASE: &str = "https://image.tmdb.org/t/p/w342";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(6);
static RATE_LIMIT: std::sync::LazyLock<replies::RateLimit> =
    std::sync::LazyLock::new(replies::RateLimit::default);
const MAX_ATTEMPTS: u32 = 3;
const FIRST_RETRY_DELAY: Duration = Duration::from_millis(400);
/// How often an in-flight request checks the cancel flag.
const CANCEL_POLL: Duration = Duration::from_millis(50);
/// Bound both the number of Fix Match choices and the requests to verify loose hits.
const MAX_CANDIDATES: usize = 10;
/// A movie lookup settles for a title of another name only when it runs at least this long: a
/// short is rarely what a file holds.
const SHORT_FILM_MINUTES: u32 = 40;

/// Why a TMDB lookup did not produce a result. Messages never contain the token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TmdbError {
    /// TMDB answered definitively that nothing matches.
    NotFound(String),
    /// TMDB answered, but what it says about this title does not fit together. That is no reason
    /// to stop asking about other titles.
    InvalidRecord(String),
    /// The token was refused, or none is set: every further request would fail the same way.
    Fatal(String),
    /// Network trouble, a timeout, HTTP 429/5xx, or an unreadable response. Worth retrying later.
    Transient(String),
    /// The caller cancelled while a request was waiting or in flight.
    Cancelled,
}

impl fmt::Display for TmdbError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TmdbError::NotFound(msg)
            | TmdbError::InvalidRecord(msg)
            | TmdbError::Fatal(msg)
            | TmdbError::Transient(msg) => {
                write!(f, "TMDB: {msg}")
            }
            TmdbError::Cancelled => write!(f, "Cancelled"),
        }
    }
}

/// TMDB's API Read Access Token. Deliberately not `Debug`: nothing should be able to print it.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct TmdbToken(String);

impl TmdbToken {
    pub fn new(token: &str) -> Self {
        Self(token.trim().to_string())
    }

    pub fn is_set(&self) -> bool {
        !self.0.is_empty()
    }
}

/// What was pasted into Settings for TMDB. Deliberately not `Debug`, as it can hold the token.
pub enum PastedToken {
    /// Nothing: TMDB is not used.
    Empty,
    /// TMDB's API Key (32 hexadecimal digits). It works only as a URL parameter, and the app never
    /// sends a secret in a URL, so it is not kept.
    ApiKey,
    MissingToken,
    /// The token, without spaces, line breaks, or a leading `Bearer`.
    Token(String),
}

/// Reads what was pasted into Settings for TMDB (see [`PastedToken`]).
pub fn read_pasted_token(text: &str) -> PastedToken {
    let text = text.trim();
    if text.eq_ignore_ascii_case("bearer") {
        return PastedToken::MissingToken;
    }
    let text = match text.split_once(char::is_whitespace) {
        Some((prefix, token)) if prefix.eq_ignore_ascii_case("bearer") => token,
        _ => text,
    };
    let compact: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    if compact.is_empty() {
        PastedToken::Empty
    } else if compact.len() == 32 && compact.chars().all(|c| c.is_ascii_hexdigit()) {
        PastedToken::ApiKey
    } else {
        PastedToken::Token(compact)
    }
}

/// TMDB's page for a movie (TMDB forwards it to the page's current address).
pub fn movie_url(id: u64) -> String {
    format!("https://www.themoviedb.org/movie/{id}")
}

/// TMDB's page for a show.
pub fn show_url(id: u64) -> String {
    format!("https://www.themoviedb.org/tv/{id}")
}

/// TMDB's page for an episode, by the show's numbers for it.
pub fn episode_url(show: u64, season: u32, episode: u32) -> String {
    format!("https://www.themoviedb.org/tv/{show}/season/{season}/episode/{episode}")
}

/// A movie as the catalogue uses it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TmdbMovie {
    pub id: u64,
    /// The English title when TMDB has one, else the original.
    pub title: String,
    /// The year of its first release (`1999`), empty when TMDB has no date.
    pub year: String,
    /// Empty when TMDB has no IMDb ID for it.
    pub imdb_id: String,
    pub poster_url: String,
    /// Genre names as IMDb (and so OMDb) spells them, where the two differ.
    pub genres: Vec<String>,
    pub overview: String,
    pub runtime_minutes: Option<u32>,
    /// The series TMDB puts it in, when it is in one.
    pub collection: Option<TmdbCollection>,
    /// Only an explicit null or a collection with a valid ID settles membership.
    pub collection_checked: bool,
}

/// A series of movies, as TMDB groups them: a collection ("Pines of the North
/// Collection").
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TmdbCollection {
    pub id: u64,
    pub name: String,
}

/// A show as the catalogue uses it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TmdbShow {
    pub id: u64,
    /// The English title when TMDB has one, else the original.
    pub name: String,
    /// `2008`, `2008 - 2013`, or `2019 - Present` (see [`format_tv_series_years`]).
    pub year_display: String,
    /// Empty when TMDB has no IMDb ID for it.
    pub imdb_id: String,
    pub poster_url: String,
    /// Genre names as IMDb (and so OMDb) spells them, where the two differ.
    pub genres: Vec<String>,
    pub overview: String,
    /// (season number, episodes in it), in order; season 0 holds the specials.
    pub seasons: Vec<(u32, u32)>,
    /// (season number, the day it began), for the seasons TMDB dates.
    pub(crate) premieres: Vec<(u32, AirDate)>,
}

impl TmdbShow {
    /// Where the numbers in a file's name point to, as (season, episode).
    pub(crate) fn place(&self, season: Option<u32>, number: u32) -> Option<(u32, u32)> {
        match season {
            Some(season) => Some((season, number)),
            None => self.nth_episode(number),
        }
    }

    /// The seasons an episode of a day can be in, the likeliest first: the one the file's folder
    /// names, the last two that had begun by then, and the specials.
    pub(crate) fn seasons_of(&self, day: AirDate, folder: Option<u32>) -> Vec<u32> {
        let mut begun: Vec<_> = self
            .premieres
            .iter()
            .filter(|(season, first)| *season > 0 && *first <= day)
            .map(|&(season, first)| (first, season))
            .collect();
        begun.sort_unstable_by(|a, b| b.cmp(a));
        let mut seasons: Vec<u32> = Vec::new();
        for season in folder
            .into_iter()
            .chain(begun.iter().take(2).map(|(_, season)| *season))
            .chain([0])
        {
            if !seasons.contains(&season) && self.seasons.iter().any(|(known, _)| *known == season)
            {
                seasons.push(season);
            }
        }
        seasons
    }

    /// Where the show's `number`th episode is, as (season, episode), for a file numbered without
    /// a season (`Episode 4`): its seasons counted through in order, specials aside. `None` when
    /// the show has fewer episodes.
    pub fn nth_episode(&self, number: u32) -> Option<(u32, u32)> {
        let mut remaining = number;
        if remaining == 0 {
            return None;
        }
        let regular = self.seasons.iter().filter(|(season, _)| *season > 0);
        for (expected, &(season, count)) in (1u32..).zip(regular) {
            if season != expected || count == 0 {
                return None;
            }
            if remaining <= count {
                return Some((season, remaining));
            }
            remaining -= count;
        }
        None
    }
}

/// An episode as the catalogue uses it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TmdbEpisode {
    pub id: u64,
    pub season: u32,
    pub number: u32,
    /// The English title when TMDB has one; empty when it has none.
    pub name: String,
    pub overview: String,
    pub aired: String,
    pub runtime_minutes: Option<u32>,
    pub directors: Vec<String>,
}

/// Movie or show: TMDB numbers the two apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TmdbKind {
    Movie,
    Show,
}

/// A title offered by Fix Match.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TmdbCandidate {
    pub kind: TmdbKind,
    pub id: u64,
    pub title: String,
    pub year: String,
}

impl TmdbCandidate {
    /// How Fix Match names the choice (`tmdb:movie/603`, `tmdb:tv/1396`); [`parse_tmdb_ref`]
    /// reads it back.
    pub fn reference(&self) -> String {
        match self.kind {
            TmdbKind::Movie => format!("tmdb:movie/{}", self.id),
            TmdbKind::Show => format!("tmdb:tv/{}", self.id),
        }
    }
}

/// A title named in Fix Match.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TmdbRef {
    Movie(u64),
    /// A show, and the episode when the address names one (its season and number on TMDB).
    Show {
        id: u64,
        episode: Option<(u32, u32)>,
    },
    /// `tmdb:603`: a movie or a show, as the file is one or the other.
    Either(u64),
}

impl fmt::Display for TmdbRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TmdbRef::Movie(id) => write!(f, "movie {id}"),
            TmdbRef::Show { id, .. } => write!(f, "show {id}"),
            TmdbRef::Either(id) => write!(f, "{id}"),
        }
    }
}

/// The TMDB title Fix Match was given, if any: `tmdb:movie/603`, `tmdb:tv/1396`, `tmdb:603` (the
/// file's kind), or a page address on themoviedb.org: a movie's
/// (`https://www.themoviedb.org/movie/603-the-matrix`), a show's, or any page under a show's, an
/// episode's naming that episode. `None` for anything else, such as an IMDb ID.
pub fn parse_tmdb_ref(input: &str) -> Option<TmdbRef> {
    let text = input.trim().to_ascii_lowercase();
    let digits = |text: &str| -> Option<u64> {
        if !text.bytes().all(|c| c.is_ascii_digit()) {
            return None;
        }
        text.parse().ok()
    };
    let id = |text: &str| digits(text).filter(|id| *id > 0);
    if let Some(rest) = text
        .strip_prefix("tmdb:")
        .or_else(|| text.strip_prefix("tmdb "))
    {
        let rest = rest.trim_start();
        let (kind, number) = if let Some(number) = rest.strip_prefix("movie") {
            (Some(TmdbKind::Movie), number)
        } else if let Some(number) = rest
            .strip_prefix("tv")
            .or_else(|| rest.strip_prefix("show"))
        {
            (Some(TmdbKind::Show), number)
        } else {
            (None, rest)
        };
        let number = id(number.trim_start_matches(['/', ':', ' ']))?;
        return Some(match kind {
            Some(TmdbKind::Movie) => TmdbRef::Movie(number),
            Some(TmdbKind::Show) => TmdbRef::Show {
                id: number,
                episode: None,
            },
            None => TmdbRef::Either(number),
        });
    }
    if !text.contains("themoviedb.org") && !text.contains("tmdb.org") {
        return None;
    }
    let address = if text.contains("://") {
        text.clone()
    } else {
        format!("https://{text}")
    };
    let url = reqwest::Url::parse(&address).ok()?;
    let host = url.host_str()?;
    let ours = ["themoviedb.org", "tmdb.org"]
        .iter()
        .any(|domain| host == *domain || host.ends_with(&format!(".{domain}")));
    if !ours {
        return None;
    }
    let segments: Vec<&str> = url
        .path_segments()
        .map(|parts| parts.filter(|part| !part.is_empty()).collect())
        .unwrap_or_default();
    // Public pages can add a hyphenated title after the ID, unlike the
    // compact form. Never silently truncate a mistyped ID to its numeric prefix.
    let page_id = |text: &str| id(text.split_once('-').map_or(text, |(num, _)| num));
    if let ["tv", _, "season", rest @ ..] = segments.as_slice() {
        u32::try_from(digits(rest.first()?)?).ok()?;
        if rest.contains(&"season") || rest.iter().filter(|part| **part == "episode").count() > 1 {
            return None;
        }
    }
    match segments.as_slice() {
        ["movie", number, ..] => page_id(number).map(TmdbRef::Movie),
        ["tv", number, "season", season, "episode", episode, ..] => Some(TmdbRef::Show {
            id: page_id(number)?,
            episode: Some((
                u32::try_from(digits(season)?).ok()?,
                u32::try_from(page_id(episode)?).ok()?,
            )),
        }),
        // A malformed episode address must never turn into a show selection
        // that silently uses the filename's possibly incorrect numbers.
        ["tv", _, rest @ ..] if rest.contains(&"episode") => None,
        ["tv", number, ..] => page_id(number).map(|id| TmdbRef::Show { id, episode: None }),
        _ => None,
    }
}

/// What TMDB knows an IMDb ID as.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TmdbFound {
    Movie {
        id: u64,
        poster_url: String,
    },
    Show {
        id: u64,
        poster_url: String,
    },
    /// An episode, by its own identity and the show's numbers for it.
    Episode {
        id: u64,
        show: u64,
        season: u32,
        number: u32,
    },
    Nothing,
}

#[derive(Debug, Deserialize)]
struct Page<T> {
    results: Vec<T>,
}

enum SearchMode {
    Automatic,
    FixMatch,
}

impl SearchMode {
    // A broken row could have been the best match for an automatic scan.
    // In Fix Match the user can still choose from the other results.
    fn checked<T>(
        self,
        mut hits: Vec<T>,
        usable: impl Fn(&T) -> bool,
    ) -> Result<Vec<T>, TmdbError> {
        let count = hits.len();
        hits.retain(usable);
        if count != hits.len() && (hits.is_empty() || matches!(self, Self::Automatic)) {
            return Err(TmdbError::InvalidRecord("incomplete search results".into()));
        }
        Ok(hits)
    }
}

fn search_id<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<u64, D::Error> {
    // Keep malformed IDs out of the choices without losing unrelated rows.
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum SearchId {
        Number(u64),
        Invalid(serde::de::IgnoredAny),
    }
    Ok(match SearchId::deserialize(deserializer)? {
        SearchId::Number(id) => id,
        SearchId::Invalid(_) => 0,
    })
}

#[derive(Debug, Clone, Deserialize)]
struct MovieHit {
    #[serde(default, deserialize_with = "search_id")]
    id: u64,
    title: Option<String>,
    original_title: Option<String>,
    release_date: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
struct ShowHit {
    #[serde(default, deserialize_with = "search_id")]
    id: u64,
    name: Option<String>,
    original_name: Option<String>,
    first_air_date: Option<String>,
    origin_country: Option<Vec<String>>,
}

#[derive(Debug, Deserialize)]
struct Genre {
    name: Option<String>,
}

#[derive(Debug, Deserialize)]
struct MovieRecord {
    id: u64,
    title: Option<String>,
    original_title: Option<String>,
    release_date: Option<String>,
    imdb_id: Option<String>,
    poster_path: Option<String>,
    genres: Option<Vec<Genre>>,
    overview: Option<String>,
    runtime: Option<u32>,
    #[serde(default, deserialize_with = "collection_field")]
    belongs_to_collection: Option<Option<CollectionRecord>>,
}

// An omitted field is not an answer. An explicit null is an answer of "none".
fn collection_field<'de, D: serde::Deserializer<'de>>(
    decoder: D,
) -> Result<Option<Option<CollectionRecord>>, D::Error> {
    Option::<CollectionRecord>::deserialize(decoder).map(Some)
}

#[derive(Debug, Deserialize)]
struct CollectionRecord {
    #[serde(default)]
    id: u64,
    name: Option<String>,
}

#[derive(Debug, Deserialize)]
struct SeasonSummary {
    season_number: Option<u32>,
    episode_count: Option<u32>,
    air_date: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ExternalIds {
    id: Option<u64>,
    #[serde(deserialize_with = "Option::deserialize")]
    imdb_id: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ShowRecord {
    id: u64,
    name: Option<String>,
    original_name: Option<String>,
    first_air_date: Option<String>,
    last_air_date: Option<String>,
    status: Option<String>,
    poster_path: Option<String>,
    genres: Option<Vec<Genre>>,
    overview: Option<String>,
    seasons: Option<Vec<SeasonSummary>>,
    number_of_seasons: Option<u32>,
    external_ids: Option<ExternalIds>,
}

#[derive(Debug, Deserialize)]
struct CrewMember {
    job: Option<String>,
    name: Option<String>,
}

#[derive(Debug, Deserialize)]
struct EpisodeRecord {
    id: u64,
    show_id: Option<u64>,
    season_number: Option<u32>,
    episode_number: u32,
    name: Option<String>,
    air_date: Option<String>,
    overview: Option<String>,
    runtime: Option<u32>,
    crew: Option<Vec<CrewMember>>,
}

#[derive(Debug, Deserialize)]
struct SeasonRecord {
    show_id: Option<u64>,
    season_number: Option<u32>,
    episodes: Vec<EpisodeRecord>,
}

#[derive(Debug, Deserialize)]
struct Credits {
    id: Option<u64>,
    crew: Vec<CrewMember>,
}

#[derive(Debug, Deserialize)]
struct FoundTitle {
    #[serde(default, deserialize_with = "search_id")]
    id: u64,
    poster_path: Option<String>,
}

#[derive(Debug, Deserialize)]
struct FoundEpisode {
    #[serde(default, deserialize_with = "search_id")]
    id: u64,
    #[serde(default, deserialize_with = "search_id")]
    show_id: u64,
    season_number: u32,
    episode_number: u32,
}

#[derive(Debug, Deserialize)]
struct FindRecord {
    movie_results: Vec<FoundTitle>,
    tv_results: Vec<FoundTitle>,
    tv_episode_results: Vec<FoundEpisode>,
}

fn clean(value: Option<&str>) -> String {
    value.map(str::trim).unwrap_or_default().to_string()
}

/// The first of two names that is not empty (a title, else the original title).
fn either(first: Option<&str>, second: Option<&str>) -> String {
    [first, second]
        .into_iter()
        .flatten()
        .map(str::trim)
        .find(|name| !crate::Core::scores::missing(name))
        .unwrap_or_default()
        .to_owned()
}

/// The year of a TMDB date (`1999-03-31` → `1999`); empty without one.
fn year_of(date: Option<&str>) -> String {
    hit_year(date)
        .map(|year| year.to_string())
        .unwrap_or_default()
}

/// A poster path (`/f89U3ADr1oiB1s9GkdPOEpXUk5H.jpg`) as the address it is fetched from.
fn poster_url(path: Option<&str>) -> String {
    match path.map(str::trim) {
        Some(path) if path.starts_with('/') && path.len() > 1 => format!("{POSTER_BASE}{path}"),
        _ => String::new(),
    }
}

/// TMDB's genre names, spelt the way IMDb spells them where the two differ, so a title sits on
/// the same genre shelf whichever service identified it. TMDB's TV genres that pair two genres
/// (`Action & Adventure`) give both, IMDb having no politics genre `War & Politics` gives War,
/// and `TV Movie`, a format rather than a genre, gives none.
fn imdb_genres(name: &str) -> Vec<String> {
    let name = name.trim();
    let mapped: &[&str] = match name.to_ascii_lowercase().as_str() {
        "" | "tv movie" => &[],
        "science fiction" => &["Sci-Fi"],
        "action & adventure" => &["Action", "Adventure"],
        "sci-fi & fantasy" => &["Sci-Fi", "Fantasy"],
        "war & politics" => &["War"],
        "kids" => &["Family"],
        "soap" => &["Drama"],
        "reality" => &["Reality-TV"],
        "talk" => &["Talk-Show"],
        _ => return vec![name.to_string()],
    };
    mapped.iter().map(|genre| genre.to_string()).collect()
}

fn genres_from(genres: Option<&Vec<Genre>>) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    for name in genres
        .into_iter()
        .flatten()
        .filter_map(|genre| genre.name.as_deref())
    {
        for genre in imdb_genres(name) {
            if !found.iter().any(|known| known.eq_ignore_ascii_case(&genre)) {
                found.push(genre);
            }
        }
    }
    found
}

/// The names credited with `Director`, once each, in TMDB's order.
fn directors(crew: Option<&Vec<CrewMember>>) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for member in crew.into_iter().flatten() {
        if member.job.as_deref() == Some("Director") {
            let name = clean(member.name.as_deref());
            if !name.is_empty() && !names.contains(&name) {
                names.push(name);
            }
        }
    }
    names
}

fn movie_from(record: MovieRecord) -> TmdbMovie {
    let collection_checked = record
        .belongs_to_collection
        .as_ref()
        .is_some_and(|entry| entry.as_ref().is_none_or(|series| series.id != 0));
    TmdbMovie {
        id: record.id,
        title: either(record.title.as_deref(), record.original_title.as_deref()),
        year: year_of(record.release_date.as_deref()),
        imdb_id: record
            .imdb_id
            .as_deref()
            .and_then(omdb::provider_imdb_id)
            .unwrap_or_default(),
        poster_url: poster_url(record.poster_path.as_deref()),
        genres: genres_from(record.genres.as_ref()),
        overview: clean(record.overview.as_deref()),
        runtime_minutes: record.runtime.filter(|minutes| *minutes > 0),
        collection: record
            .belongs_to_collection
            .flatten()
            .filter(|collection| collection.id != 0)
            .map(|collection| TmdbCollection {
                id: collection.id,
                name: clean(collection.name.as_deref()),
            }),
        collection_checked,
    }
}

/// "2008", "2008–2013", or "2019–" for [`format_tv_series_years`], from the first and last air
/// dates and the status (a show still being made is ongoing).
fn show_years(record: &ShowRecord) -> String {
    let first = year_of(record.first_air_date.as_deref());
    if first.is_empty() {
        return "Unknown".to_string();
    }
    let status = record
        .status
        .as_deref()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if matches!(
        status.as_str(),
        "returning series" | "in production" | "planned" | "pilot"
    ) {
        return format!("{first}\u{2013}");
    }
    let last = year_of(record.last_air_date.as_deref());
    if last <= first {
        first
    } else {
        format!("{first}\u{2013}{last}")
    }
}

fn show_from(record: ShowRecord) -> TmdbShow {
    let mut seasons: Vec<(u32, u32)> = record
        .seasons
        .iter()
        .flatten()
        .filter_map(|season| Some((season.season_number?, season.episode_count.unwrap_or(0))))
        .collect();
    seasons.sort_unstable();
    seasons.dedup_by_key(|(season, _)| *season);
    let premieres = record
        .seasons
        .iter()
        .flatten()
        .filter_map(|season| {
            Some((
                season.season_number?,
                AirDate::parse(season.air_date.as_deref()?)?,
            ))
        })
        .collect();
    let regular = seasons.iter().filter(|(season, _)| *season > 0).count();
    TmdbShow {
        id: record.id,
        name: either(record.name.as_deref(), record.original_name.as_deref()),
        year_display: format_tv_series_years(
            &show_years(&record),
            Some(u32::try_from(regular).unwrap_or(u32::MAX)),
        ),
        imdb_id: record
            .external_ids
            .as_ref()
            .and_then(|ids| ids.imdb_id.as_deref())
            .and_then(omdb::provider_imdb_id)
            .unwrap_or_default(),
        poster_url: poster_url(record.poster_path.as_deref()),
        genres: genres_from(record.genres.as_ref()),
        overview: clean(record.overview.as_deref()),
        seasons,
        premieres,
    }
}

fn episodes_from(
    record: SeasonRecord,
    show: u64,
    season: u32,
) -> Result<Vec<TmdbEpisode>, TmdbError> {
    if record.show_id.is_some_and(|id| id != show) {
        return Err(TmdbError::InvalidRecord(
            "season response belongs to a different show".into(),
        ));
    }
    if record.season_number.is_some_and(|n| n != season) {
        return Err(TmdbError::InvalidRecord(
            "season response has an unexpected number".into(),
        ));
    }
    let mut ids = HashSet::new();
    let mut numbers = HashSet::new();
    let mut episodes = Vec::with_capacity(record.episodes.len());
    // A long season may include a full crew list on every row. Workers
    // prepare independent rows while the caller checks identities across
    // all windows before this season can enter the cache.
    crate::Core::parallel::try_project(
        record.episodes.iter(),
        128,
        |episode| {
            (episode.id != 0
                && episode.show_id.is_none_or(|id| id == show)
                && episode.season_number.is_none_or(|n| n == season))
            .then(|| TmdbEpisode {
                id: episode.id,
                season,
                number: episode.episode_number,
                name: clean(episode.name.as_deref()),
                aired: clean(episode.air_date.as_deref()),
                overview: clean(episode.overview.as_deref()),
                runtime_minutes: episode.runtime.filter(|minutes| *minutes > 0),
                directors: directors(episode.crew.as_ref()),
            })
        },
        |row| {
            let Some(row) = row.filter(|row| ids.insert(row.id) && numbers.insert(row.number))
            else {
                return Err(TmdbError::InvalidRecord(
                    "inconsistent episode identity in the season".into(),
                ));
            };
            episodes.push(row);
            Ok(())
        },
    )?;
    crate::Core::parallel::sort_by(&mut episodes, |a, b| a.number.cmp(&b.number));
    Ok(episodes)
}

/// Whether a complete season counts on from the one before it: the episodes of a long-running
/// show can be numbered straight through its seasons (One Piece's second starts at 62).
fn counts_on(rows: &[TmdbEpisode], advertised: u32) -> bool {
    let (Some(first), Some(last)) = (rows.first(), rows.last()) else {
        return false;
    };
    first.number > 1
        && rows.len() >= advertised as usize
        && (last.number - first.number) as usize + 1 == rows.len()
}

/// Whether `name` is the title wanted (already comparable; see [`comparable_title`]).
fn same_title(name: Option<&str>, wanted: &str) -> bool {
    name.is_some_and(|name| !wanted.is_empty() && comparable_title(name) == wanted)
}

/// Prefer the actual spelling within equally ranked results. Dropping an article
/// or punctuation is useful for matching files but can also merge distinct titles.
fn literal_title(first: Option<&str>, original: Option<&str>, query: &str) -> bool {
    first
        .into_iter()
        .chain(original)
        .any(|name| name.trim().to_lowercase() == query)
}

fn hit_year(date: Option<&str>) -> Option<u32> {
    date.and_then(first_year_in).filter(|year| *year >= 1000)
}

/// The movie among search hits with the title wanted (or that original title): from the file's
/// year or a year either side (release names and TMDB often disagree by one), the nearest; for a
/// file with no year, the first.
fn same_title_movie(hits: &[MovieHit], wanted: &str, year: Option<u32>) -> Option<u64> {
    let same = |hit: &&MovieHit| {
        same_title(hit.title.as_deref(), wanted)
            || same_title(hit.original_title.as_deref(), wanted)
    };
    match year {
        Some(year) => hits
            .iter()
            .filter(same)
            .filter_map(|hit| Some((hit_year(hit.release_date.as_deref())?.abs_diff(year), hit)))
            .filter(|(off, _)| *off <= 1)
            .min_by_key(|(off, _)| *off)
            .map(|(_, hit)| hit.id),
        None => hits.iter().find(same).map(|hit| hit.id),
    }
}

/// TMDB's best match from the file's year (or a year either side) that carries every word of the
/// title wanted.
fn closest_movie(hits: &[MovieHit], wanted: &str, year: u32) -> Option<u64> {
    hits.iter()
        .filter_map(|hit| Some((hit_year(hit.release_date.as_deref())?.abs_diff(year), hit)))
        .filter(|(off, _)| *off <= 1)
        .filter(|(_, hit)| {
            has_every_word(hit.title.as_deref(), wanted)
                || has_every_word(hit.original_title.as_deref(), wanted)
        })
        .min_by_key(|(off, _)| *off)
        .map(|(_, hit)| hit.id)
}

fn exact_show(hit: &ShowHit, wanted: &str) -> bool {
    same_title(hit.name.as_deref(), wanted) || same_title(hit.original_name.as_deref(), wanted)
}

/// A suffix may also be a word of the actual title. Prefer literal titles at the same year.
fn regional_show(hit: &ShowHit, wanted: &str) -> bool {
    let Some((rest, code)) = wanted.rsplit_once(' ') else {
        return false;
    };
    // A country suffix describes this title only. The hit supplies its
    // own possible origins, independent of the viewer's locale.
    hit.origin_country
        .iter()
        .flatten()
        .any(|c| crate::Core::regions::matches(code, c))
        && exact_show(hit, rest)
}

fn same_show(hit: &ShowHit, wanted: &str) -> bool {
    exact_show(hit, wanted) || regional_show(hit, wanted)
}

/// Retry a base title only for an explicit bracketed code or an upper-case suffix.
fn region_base(title: &str) -> Option<&str> {
    let (base, code) = if let Some(prefix) = title.strip_suffix(')') {
        prefix.rsplit_once('(')?
    } else if let Some(prefix) = title.strip_suffix(']') {
        prefix.rsplit_once('[')?
    } else {
        let (base, code) = title.rsplit_once(char::is_whitespace)?;
        if !code.bytes().all(|c| c.is_ascii_uppercase()) {
            return None;
        }
        (base, code)
    };
    let base = base.trim_end();
    (!base.is_empty() && crate::Core::regions::canonical(code).is_some()).then_some(base)
}

/// The show among search hits that the file names: the same title from the file's year, else
/// the same title from any year, else TMDB's best match carrying every word of the title, from
/// that year and then from any.
fn best_show(hits: &[ShowHit], wanted: &str, year: Option<u32>) -> Option<u64> {
    let in_year =
        |hit: &&ShowHit| year.is_some() && hit_year(hit.first_air_date.as_deref()) == year;
    let exact = |hit: &&ShowHit| exact_show(hit, wanted);
    let regional = |hit: &&ShowHit| regional_show(hit, wanted);
    let close = |hit: &&ShowHit| {
        has_every_word(hit.name.as_deref(), wanted)
            || has_every_word(hit.original_name.as_deref(), wanted)
    };
    hits.iter()
        .filter(|hit| in_year(hit) && exact(hit))
        .chain(hits.iter().filter(|hit| in_year(hit) && regional(hit)))
        .chain(hits.iter().filter(exact))
        .chain(hits.iter().filter(regional))
        .chain(hits.iter().filter(|hit| in_year(hit) && close(hit)))
        .chain(hits.iter().filter(close))
        .map(|hit| hit.id)
        .next()
}

/// Describes a transport error without echoing anything from the request (shown after
/// "TMDB: ").
fn describe_transport_error(err: &reqwest::Error) -> String {
    if err.is_timeout() {
        "no answer in time".to_string()
    } else if err.is_connect() {
        "could not connect (check the internet connection)".to_string()
    } else {
        "network error".to_string()
    }
}

/// The token was not accepted.
fn refused() -> TmdbError {
    TmdbError::Fatal(
        "the API Read Access Token was refused; check it in Settings (the long token, not the \
         API Key)"
            .to_string(),
    )
}

/// Turns an HTTP status and body into a typed result. TMDB's own messages are not passed on.
fn interpret<T: DeserializeOwned>(status: u16, body: &str) -> Result<T, TmdbError> {
    match status {
        200..=299 => replies::read::<T>(body)
            .map_err(|_| TmdbError::Transient("unexpected response".to_string())),
        401 => Err(refused()),
        403 => Err(TmdbError::Fatal(
            "access was refused (HTTP 403); check the token in Settings".to_string(),
        )),
        404 => Err(TmdbError::NotFound("no such record".to_string())),
        400 | 422 => Err(TmdbError::Transient(
            "the request was refused as invalid".to_string(),
        )),
        429 => Err(TmdbError::Transient("too many requests".to_string())),
        _ => Err(TmdbError::Transient(format!("HTTP {status}"))),
    }
}

/// Resilient TMDB client: retries with backoff on transient failures, and requests that honour
/// a cancel flag while in flight.
pub struct TmdbClient {
    http: Option<reqwest::blocking::Client>,
    rate_limit: replies::RateLimit,
    token: TmdbToken,
    network_requests: AtomicU64,
    cancel: Option<Arc<AtomicBool>>,
    endpoint: String,
    /// Movies found by (literal query, year), misses included.
    movies_by_title: HashMap<(String, Option<String>), Option<Arc<TmdbMovie>>>,
    /// Movies by TMDB ID, misses included.
    movies: HashMap<u64, Option<Arc<TmdbMovie>>>,
    /// Directors by movie ID.
    directors: HashMap<u64, Vec<String>>,
    /// Shows by title, year and eligibility for a region retry. A lower-case
    /// word and an explicit suffix can otherwise share a cached miss.
    shows_by_title: HashMap<(String, Option<String>, bool), Option<Arc<TmdbShow>>>,
    /// Shows by TMDB ID, misses included.
    shows: HashMap<u64, Option<Arc<TmdbShow>>>,
    /// A show's season's episodes by (show ID, season), misses included.
    seasons: HashMap<(u64, u32), Option<Arc<Vec<TmdbEpisode>>>>,
    episode_imdb_ids: HashMap<(u64, u32, u32, u64), Option<String>>,
}

impl TmdbClient {
    pub fn new(token: TmdbToken, cancel: Option<Arc<AtomicBool>>) -> Self {
        Self::with_endpoint(token, cancel, TMDB_ENDPOINT.to_string(), false)
    }

    /// `direct` bypasses system proxies (used by tests talking to a local server).
    pub(crate) fn with_endpoint(
        token: TmdbToken,
        cancel: Option<Arc<AtomicBool>>,
        endpoint: String,
        direct: bool,
    ) -> Self {
        let http = replies::metadata_client(REQUEST_TIMEOUT, CONNECT_TIMEOUT, direct);
        let rate_limit = if endpoint.trim_end_matches('/') == TMDB_ENDPOINT.trim_end_matches('/') {
            RATE_LIMIT.clone()
        } else {
            replies::RateLimit::default()
        };
        Self {
            network_requests: AtomicU64::new(0),
            rate_limit,
            http,
            token,
            cancel,
            endpoint: endpoint.trim_end_matches('/').to_string(),
            movies_by_title: HashMap::new(),
            movies: HashMap::new(),
            directors: HashMap::new(),
            shows_by_title: HashMap::new(),
            shows: HashMap::new(),
            seasons: HashMap::new(),
            episode_imdb_ids: HashMap::new(),
        }
    }

    pub fn network_requests(&self) -> u64 {
        self.network_requests.load(Ordering::Relaxed)
    }

    pub fn has_token(&self) -> bool {
        self.token.is_set()
    }

    fn is_cancelled(&self) -> bool {
        self.cancel
            .as_ref()
            .is_some_and(|flag| flag.load(Ordering::Relaxed))
    }

    fn sleep_cancellable(&self, total: Duration) -> Result<(), TmdbError> {
        let deadline = Instant::now() + total;
        while Instant::now() < deadline {
            if self.is_cancelled() {
                return Err(TmdbError::Cancelled);
            }
            thread::sleep(CANCEL_POLL.min(deadline.saturating_duration_since(Instant::now())));
        }
        Ok(())
    }

    /// Sends one GET on a helper thread and waits for it while polling the cancel flag, so a
    /// cancelled scan returns within ~50 ms. An abandoned request finishes (or times out) in the
    /// background and is discarded.
    fn send_once(&self, path: &str, params: &[(&str, &str)]) -> Result<(u16, String), TmdbError> {
        if self.is_cancelled() {
            return Err(TmdbError::Cancelled);
        }
        let mut url = reqwest::Url::parse(&format!("{}{path}", self.endpoint))
            .map_err(|_| TmdbError::Transient("could not build the request".to_string()))?;
        if !params.is_empty() {
            url.query_pairs_mut().extend_pairs(params.iter());
        }
        let http = self.http.as_ref().ok_or_else(|| {
            TmdbError::Transient("could not initialise the protected HTTP client".to_string())
        })?;
        let rate_limit = self.rate_limit.clone();
        self.network_requests.fetch_add(1, Ordering::Relaxed);
        let request = http
            .get(url)
            .bearer_auth(&self.token.0)
            .header(reqwest::header::ACCEPT, "application/json");
        let (tx, rx) = mpsc::channel();
        thread::Builder::new()
            .spawn(move || {
                let result = request
                    .send()
                    .map_err(|err| describe_transport_error(&err))
                    .and_then(|response| replies::response_body(response, &rate_limit));
                let _ = tx.send(result);
            })
            .map_err(|_| TmdbError::Transient("Could not start the TMDB request".into()))?;
        loop {
            if self.is_cancelled() {
                return Err(TmdbError::Cancelled);
            }
            match rx.recv_timeout(CANCEL_POLL) {
                Ok(Ok(pair)) => return Ok(pair),
                Ok(Err(err)) => return Err(TmdbError::Transient(err)),
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(TmdbError::Transient(
                        "the request ended unexpectedly".to_string(),
                    ));
                }
            }
        }
    }

    /// GET with exponential backoff on transient failures.
    fn get<T: DeserializeOwned>(
        &self,
        path: &str,
        params: &[(&str, &str)],
    ) -> Result<T, TmdbError> {
        if !self.token.is_set() {
            return Err(TmdbError::Fatal(
                "no API Read Access Token; add one in Settings".to_string(),
            ));
        }
        let mut delay = FIRST_RETRY_DELAY;
        let mut attempt = 1;
        loop {
            self.rate_limit.wait(
                |delay| self.sleep_cancellable(delay),
                || TmdbError::Transient("TMDB requested a cooldown; retry later".into()),
            )?;
            let outcome = self
                .send_once(path, params)
                .and_then(|(status, body)| interpret::<T>(status, &body));
            match outcome {
                Err(TmdbError::Transient(_)) if attempt < MAX_ATTEMPTS => {
                    self.sleep_cancellable(delay)?;
                    delay *= 2;
                    attempt += 1;
                }
                other => return other,
            }
        }
    }

    fn search_movies(
        &self,
        query: &str,
        year: Option<&str>,
        mode: SearchMode,
    ) -> Result<Vec<MovieHit>, TmdbError> {
        let mut params = vec![("query", query), ("include_adult", "false")];
        if let Some(year) = year {
            params.push(("year", year));
        }
        match self.get::<Page<MovieHit>>("/search/movie", &params) {
            Ok(page) => mode.checked(page.results, |hit| {
                hit.id != 0
                    && !either(hit.title.as_deref(), hit.original_title.as_deref()).is_empty()
            }),
            Err(TmdbError::NotFound(_)) => Ok(Vec::new()),
            Err(err) => Err(err),
        }
    }

    fn search_shows(
        &self,
        query: &str,
        year: Option<&str>,
        mode: SearchMode,
    ) -> Result<Vec<ShowHit>, TmdbError> {
        let mut params = vec![("query", query), ("include_adult", "false")];
        if let Some(year) = year {
            params.push(("first_air_date_year", year));
        }
        match self.get::<Page<ShowHit>>("/search/tv", &params) {
            Ok(page) => mode.checked(page.results, |hit| {
                hit.id != 0 && !either(hit.name.as_deref(), hit.original_name.as_deref()).is_empty()
            }),
            Err(TmdbError::NotFound(_)) => Ok(Vec::new()),
            Err(err) => Err(err),
        }
    }

    /// The movie called `title` (from the year the file names, or a year either side), with its
    /// details. `Ok(None)` when TMDB has none it can stand behind. In order:
    /// 1. a search hit with the same title or original title (titles compare as in
    ///    [`comparable_title`]: `Cutters Way` is `Cutter's Way`), searched in the file's year and
    ///    then in any year;
    /// 2. the same, searched with the apostrophe that release names drop from a possessive
    ///    first word;
    /// 3. for a file with a year, TMDB's best match from that year that carries every word of the
    ///    file's title (`Borat` (2006)), unless it is a short.
    pub fn find_movie(
        &mut self,
        title: &str,
        year: Option<&str>,
    ) -> Result<Option<Arc<TmdbMovie>>, TmdbError> {
        let wanted = comparable_title(title);
        let year = year.map(str::trim).filter(|year| !year.is_empty());
        let cache_key = (title.trim().to_lowercase(), year.map(str::to_string));
        if let Some(cached) = self.movies_by_title.get(&cache_key) {
            return Ok(cached.clone());
        }
        if wanted.is_empty() {
            return Ok(None);
        }
        let found = match self.pick_movie(title.trim(), &wanted, year)? {
            Some(id) => Some(self.searched_movie(id)?),
            None => None,
        };
        let release = found.as_ref().and_then(|movie| first_year_in(&movie.year));
        if year
            .and_then(first_year_in)
            .zip(release)
            .is_some_and(|(wanted, actual)| wanted.abs_diff(actual) > 1)
        {
            // movie() cached the detail before we could compare it with the search.
            // Let a retry fetch corrected details for this same ID.
            if let Some(movie) = &found {
                self.movies.remove(&movie.id);
            }
            return Err(TmdbError::InvalidRecord(
                "conflicting movie release years".into(),
            ));
        }
        self.movies_by_title.insert(cache_key, found.clone());
        Ok(found)
    }

    fn pick_movie(
        &mut self,
        title: &str,
        wanted: &str,
        year: Option<&str>,
    ) -> Result<Option<u64>, TmdbError> {
        let file_year = year.and_then(first_year_in);
        let literal = title.to_lowercase();
        let nonliteral = |hit: &MovieHit| {
            !literal_title(
                hit.title.as_deref(),
                hit.original_title.as_deref(),
                &literal,
            )
        };
        let mut hits = Vec::new();
        let mut fallback = None;
        if let Some(year) = year {
            hits = self.search_movies(title, Some(year), SearchMode::Automatic)?;
            hits.sort_by_key(nonliteral);
            // An exact year can still hide a different film whose title
            // differs by an article or punctuation. Only a literal title
            // in the right year can settle the choice on this page.
            if let Some(hit) = hits.iter().find(|hit| {
                hit_year(hit.release_date.as_deref()) == file_year
                    && (same_title(hit.title.as_deref(), wanted)
                        || same_title(hit.original_title.as_deref(), wanted))
            }) {
                if !nonliteral(hit) {
                    return Ok(Some(hit.id));
                }
                fallback = Some(hit.id);
            }
        }
        match self.search_movies(title, None, SearchMode::Automatic) {
            Ok(more) => hits.extend(more),
            Err(TmdbError::Cancelled) => return Err(TmdbError::Cancelled),
            // A failed spelling check must not discard the previous exact-year match.
            Err(err) => return fallback.map(Some).ok_or(err),
        }
        hits.sort_by_key(nonliteral);
        if let Some(id) = same_title_movie(&hits, wanted, file_year) {
            return Ok(Some(id));
        }
        if let Some(query) = possessive_first_word(title) {
            let mut possessive = self.search_movies(&query, None, SearchMode::Automatic)?;
            possessive.sort_by_key(nonliteral);
            if let Some(id) = same_title_movie(&possessive, wanted, file_year) {
                return Ok(Some(id));
            }
        }
        let Some(year) = file_year else {
            return Ok(None);
        };
        // A short or an entry without a runtime cannot establish a feature
        // match. The same search page can contain the feature itself.
        for _ in 0..MAX_CANDIDATES {
            let Some(id) = closest_movie(&hits, wanted, year) else {
                break;
            };
            if self
                .searched_movie(id)?
                .runtime_minutes
                .is_some_and(|m| m >= SHORT_FILM_MINUTES)
            {
                return Ok(Some(id));
            }
            hits.retain(|hit| hit.id != id);
        }
        Ok(None)
    }

    /// A search result and a missing detail page contradict each other.
    /// Keep direct ID misses cacheable, but let a later scan row retry this hit.
    fn searched_movie(&mut self, id: u64) -> Result<Arc<TmdbMovie>, TmdbError> {
        self.movie(id)?.ok_or_else(|| {
            self.movies.remove(&id);
            TmdbError::InvalidRecord("movie search result is missing its details".into())
        })
    }

    /// The movie with TMDB ID `id`. `Ok(None)` when there is none.
    pub fn movie(&mut self, id: u64) -> Result<Option<Arc<TmdbMovie>>, TmdbError> {
        if let Some(cached) = self.movies.get(&id) {
            return Ok(cached.clone());
        }
        let found = match self.get::<MovieRecord>(&format!("/movie/{id}"), &[]) {
            Ok(record) if record.id == id && id != 0 => {
                let movie = movie_from(record);
                if movie.title.is_empty() {
                    return Err(TmdbError::InvalidRecord(
                        "movie response is missing its title".into(),
                    ));
                }
                Some(Arc::new(movie))
            }
            Ok(_) => {
                return Err(TmdbError::InvalidRecord(
                    "movie response has an unexpected ID".into(),
                ));
            }
            Err(TmdbError::NotFound(_)) => None,
            Err(err) => return Err(err),
        };
        self.movies.insert(id, found.clone());
        Ok(found)
    }

    /// A movie's directors (none when TMDB lists none).
    pub fn movie_directors(&mut self, id: u64) -> Result<Vec<String>, TmdbError> {
        if let Some(cached) = self.directors.get(&id) {
            return Ok(cached.clone());
        }
        let found = match self.get::<Credits>(&format!("/movie/{id}/credits"), &[]) {
            Ok(credits) if credits.id.is_some_and(|movie| movie != id) => {
                return Err(TmdbError::InvalidRecord(
                    "credits belong to a different movie".into(),
                ));
            }
            Ok(credits) => directors(Some(&credits.crew)),
            Err(TmdbError::NotFound(_)) => Vec::new(),
            Err(err) => return Err(err),
        };
        self.directors.insert(id, found.clone());
        Ok(found)
    }

    /// The show called `title` (from the year the file names, when it names one). `Ok(None)`
    /// when TMDB has no such show.
    pub fn find_show(
        &mut self,
        title: &str,
        year: Option<&str>,
    ) -> Result<Option<Arc<TmdbShow>>, TmdbError> {
        let wanted = comparable_title(title);
        let year = year.map(str::trim).filter(|year| !year.is_empty());
        let base = region_base(title.trim());
        let cache_key = (
            title.trim().to_lowercase(),
            year.map(str::to_string),
            base.is_some(),
        );
        if let Some(cached) = self.shows_by_title.get(&cache_key) {
            return Ok(cached.clone());
        }
        if wanted.is_empty() {
            return Ok(None);
        }
        let mut hits = match year {
            Some(year) => self.search_shows(title.trim(), Some(year), SearchMode::Automatic)?,
            None => Vec::new(),
        };
        let wanted_year = year.and_then(first_year_in);
        let matches_year = |hit: &ShowHit| {
            same_show(hit, &wanted)
                && wanted_year
                    .is_none_or(|year| hit_year(hit.first_air_date.as_deref()) == Some(year))
        };
        // The year in a folder name is not always the year the show began.
        if year.is_none() || !hits.iter().any(matches_year) {
            hits.extend(self.search_shows(title.trim(), None, SearchMode::Automatic)?);
        }
        // Some catalogues index the suffix only in origin_country. Keep the original
        // request for ranking and never take an unrelated hit from the broader query.
        if let Some(base) = base
            && !hits.iter().any(matches_year)
        {
            let matches = self.search_shows(base, None, SearchMode::Automatic)?;
            hits.extend(
                matches
                    .into_iter()
                    .filter(|hit| regional_show(hit, &wanted)),
            );
        }
        hits.sort_by_key(|hit| {
            !literal_title(
                hit.name.as_deref(),
                hit.original_name.as_deref(),
                &cache_key.0,
            )
        });
        let found = match best_show(&hits, &wanted, wanted_year) {
            Some(id) => Some(self.show(id)?.ok_or_else(|| {
                self.shows.remove(&id);
                TmdbError::InvalidRecord("show search result is missing its details".into())
            })?),
            None => None,
        };
        self.shows_by_title.insert(cache_key, found.clone());
        Ok(found)
    }

    /// The show with TMDB ID `id`. `Ok(None)` when there is none.
    pub fn show(&mut self, id: u64) -> Result<Option<Arc<TmdbShow>>, TmdbError> {
        if let Some(cached) = self.shows.get(&id) {
            return Ok(cached.clone());
        }
        let path = format!("/tv/{id}");
        let found = match self.get::<ShowRecord>(&path, &[("append_to_response", "external_ids")]) {
            Ok(record) if record.id == id && id != 0 => {
                if record
                    .external_ids
                    .as_ref()
                    .and_then(|ids| ids.id)
                    .is_some_and(|show| show != id)
                {
                    return Err(TmdbError::InvalidRecord(
                        "external IDs belong to a different show".into(),
                    ));
                }
                // A missing count would shift every later absolute episode into the wrong season.
                let mut seen = HashSet::new();
                for summary in record.seasons.iter().flatten() {
                    let Some(number) = summary.season_number else {
                        return Err(TmdbError::InvalidRecord("missing season number".into()));
                    };
                    if !seen.insert(number) || (number > 0 && summary.episode_count.is_none()) {
                        return Err(TmdbError::InvalidRecord(
                            "inconsistent season summary".into(),
                        ));
                    }
                }
                seen.remove(&0);
                if record
                    .number_of_seasons
                    .is_some_and(|count| count as usize != seen.len())
                {
                    return Err(TmdbError::InvalidRecord("incomplete season list".into()));
                }
                let show = show_from(record);
                if show.name.is_empty() {
                    return Err(TmdbError::InvalidRecord(
                        "show response is missing its title".into(),
                    ));
                }
                Some(Arc::new(show))
            }
            Ok(_) => {
                return Err(TmdbError::InvalidRecord(
                    "show response has an unexpected ID".into(),
                ));
            }
            Err(TmdbError::NotFound(_)) => None,
            Err(err) => return Err(err),
        };
        self.shows.insert(id, found.clone());
        Ok(found)
    }

    /// A season's episodes, in order. `Ok(None)` when the show has no such season.
    pub fn season(
        &mut self,
        show: u64,
        season: u32,
    ) -> Result<Option<Arc<Vec<TmdbEpisode>>>, TmdbError> {
        if let Some(cached) = self.seasons.get(&(show, season)) {
            return Ok(cached.clone());
        }
        let path = format!("/tv/{show}/season/{season}");
        let found = match self.get::<SeasonRecord>(&path, &[]) {
            Ok(record) => Some(Arc::new(episodes_from(record, show, season)?)),
            Err(TmdbError::NotFound(_)) => None,
            Err(err) => return Err(err),
        };
        self.seasons.insert((show, season), found.clone());
        Ok(found)
    }

    /// The episode a file names: its season's episode `number`, or for a file numbered without a
    /// season, the show's `number`th episode (see [`TmdbShow::nth_episode`]). `Ok(None)` when
    /// TMDB does not have it.
    pub fn episode(
        &mut self,
        show: &TmdbShow,
        season: Option<u32>,
        number: u32,
    ) -> Result<Option<TmdbEpisode>, TmdbError> {
        let overall = season.is_none().then_some(number);
        let Some((season, number)) = show.place(season, number) else {
            return Ok(None);
        };
        let episodes = self.season(show.id, season)?;
        let rows = episodes.as_ref().map_or(&[][..], |rows| rows.as_slice());
        let listed = |number: u32| {
            rows.binary_search_by_key(&number, |e| e.number)
                .ok()
                .map(|index| rows[index].clone())
        };
        if let Some(found) = listed(number) {
            return Ok(Some(found));
        }
        let advertised = show
            .seasons
            .iter()
            .find(|(n, _)| *n == season)
            .map_or(0, |&(_, count)| count);
        if number == 0 || number > advertised {
            return Ok(None);
        }
        // Only a file numbered through the whole show like the list itself names one of its
        // episodes for certain.
        if counts_on(rows, advertised) {
            return Ok(overall.and_then(listed));
        }
        // The row count can look complete even with a gap, for example
        // episodes 1 and 3 where the show advertised episodes 1 and 2.
        Err(TmdbError::InvalidRecord(
            "season is missing an advertised episode".into(),
        ))
    }

    /// Whether this client has read a season's list and could use it.
    pub(crate) fn has_season(&self, show: u64, season: u32) -> bool {
        self.seasons.contains_key(&(show, season))
    }

    /// External IMDb ID for the episode in TMDB's own season order.
    pub fn episode_imdb_id(
        &mut self,
        show: u64,
        season: u32,
        episode: u32,
        expected_episode_id: u64,
    ) -> Result<Option<String>, TmdbError> {
        let key = (show, season, episode, expected_episode_id);
        if let Some(cached) = self.episode_imdb_ids.get(&key) {
            return Ok(cached.clone());
        }
        let path = format!("/tv/{show}/season/{season}/episode/{episode}/external_ids");
        let id = match self.get::<ExternalIds>(&path, &[]) {
            Ok(ids) if expected_episode_id != 0 && ids.id == Some(expected_episode_id) => ids
                .imdb_id
                .as_deref()
                .filter(|value| !value.trim().is_empty())
                .map(|value| {
                    omdb::provider_imdb_id(value).ok_or_else(|| {
                        TmdbError::InvalidRecord("invalid episode IMDb cross-reference".into())
                    })
                })
                .transpose()?,
            Ok(_) => {
                return Err(TmdbError::InvalidRecord(
                    "external IDs belong to a different or unspecified episode".into(),
                ));
            }
            Err(TmdbError::NotFound(_)) => None,
            Err(err) => return Err(err),
        };
        self.episode_imdb_ids.insert(key, id.clone());
        Ok(id)
    }

    /// What TMDB knows an IMDb ID (or a pasted IMDb URL) as.
    pub fn find_imdb(&self, imdb_id: &str) -> Result<TmdbFound, TmdbError> {
        let Some(imdb_id) = normalize_imdb_id(imdb_id) else {
            return Ok(TmdbFound::Nothing);
        };
        let path = format!("/find/{imdb_id}");
        let found = match self.get::<FindRecord>(&path, &[("external_source", "imdb_id")]) {
            Ok(found) => found,
            Err(TmdbError::NotFound(_)) => return Ok(TmdbFound::Nothing),
            Err(err) => return Err(err),
        };
        let matches =
            found.movie_results.len() + found.tv_results.len() + found.tv_episode_results.len();
        let invalid_id = found
            .movie_results
            .iter()
            .chain(&found.tv_results)
            .any(|hit| hit.id == 0)
            || found
                .tv_episode_results
                .iter()
                .any(|episode| episode.id == 0 || episode.show_id == 0);
        if matches > 1 || invalid_id {
            return Err(TmdbError::InvalidRecord(
                "ambiguous or invalid IMDb ID lookup".into(),
            ));
        }
        if let Some(movie) = found.movie_results.into_iter().next() {
            return Ok(TmdbFound::Movie {
                id: movie.id,
                poster_url: poster_url(movie.poster_path.as_deref()),
            });
        }
        if let Some(show) = found.tv_results.into_iter().next() {
            return Ok(TmdbFound::Show {
                id: show.id,
                poster_url: poster_url(show.poster_path.as_deref()),
            });
        }
        Ok(found
            .tv_episode_results
            .into_iter()
            .next()
            .map(|episode| TmdbFound::Episode {
                id: episode.id,
                show: episode.show_id,
                season: episode.season_number,
                number: episode.episode_number,
            })
            .unwrap_or(TmdbFound::Nothing))
    }

    /// The poster TMDB has for a movie's or a show's IMDb ID. `Ok(None)` when it has none, or
    /// does not know the ID.
    pub fn poster_for_imdb(&self, imdb_id: &str) -> Result<Option<String>, TmdbError> {
        Ok(match self.find_imdb(imdb_id)? {
            TmdbFound::Movie { poster_url, .. } | TmdbFound::Show { poster_url, .. } => {
                Some(poster_url).filter(|url| !url.is_empty())
            }
            TmdbFound::Episode { .. } | TmdbFound::Nothing => None,
        })
    }

    /// Movies matching `query` for Fix Match, best first.
    pub fn search_movie_candidates(
        &self,
        query: &str,
        year: Option<&str>,
    ) -> Result<Vec<TmdbCandidate>, TmdbError> {
        let query = query.trim();
        if query.is_empty() {
            return Ok(Vec::new());
        }
        let year = year.map(str::trim).filter(|year| !year.is_empty());
        let mut seen = HashSet::new();
        Ok(self
            .search_movies(query, year, SearchMode::FixMatch)?
            .into_iter()
            .filter(|hit| seen.insert(hit.id))
            .take(MAX_CANDIDATES)
            .map(|hit| TmdbCandidate {
                kind: TmdbKind::Movie,
                id: hit.id,
                title: either(hit.title.as_deref(), hit.original_title.as_deref()),
                year: year_of(hit.release_date.as_deref()),
            })
            .collect())
    }

    /// Shows matching `query` for Fix Match, best first.
    pub fn search_show_candidates(
        &self,
        query: &str,
        year: Option<&str>,
    ) -> Result<Vec<TmdbCandidate>, TmdbError> {
        let query = query.trim();
        if query.is_empty() {
            return Ok(Vec::new());
        }
        let year = year.map(str::trim).filter(|year| !year.is_empty());
        let mut seen = HashSet::new();
        Ok(self
            .search_shows(query, year, SearchMode::FixMatch)?
            .into_iter()
            .filter(|hit| seen.insert(hit.id))
            .take(MAX_CANDIDATES)
            .map(|hit| TmdbCandidate {
                kind: TmdbKind::Show,
                id: hit.id,
                title: either(hit.name.as_deref(), hit.original_name.as_deref()),
                year: year_of(hit.first_air_date.as_deref()),
            })
            .collect())
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn missing_local_title_uses_the_original_name() {
        assert_eq!(either(Some(" N/A "), Some("Original")), "Original");
        assert_eq!(either(None, Some("n/a")), "");
    }

    #[test]
    fn fix_match_does_not_repeat_movies_or_shows() {
        let (base, _seen) = serve(vec![
            route(
                "/3/search/movie",
                r#"{"results":[{"id":1,"title":"One"},{"id":1,"title":"One"},{"id":2,"title":"Two"}]}"#,
            ),
            route(
                "/3/search/tv",
                r#"{"results":[{"id":1,"name":"One"},{"id":1,"name":"One"},{"id":2,"name":"Two"}]}"#,
            ),
        ]);
        let c = client(&base);
        assert_eq!(c.search_movie_candidates("One", None).unwrap().len(), 2);
        assert_eq!(c.search_show_candidates("One", None).unwrap().len(), 2);
    }

    #[test]
    fn wrapped_bearer_prefix_is_not_token_data() {
        for sep in ["\t", "\r\n", "  "] {
            assert!(
                matches!(read_pasted_token(&format!("BEARER{sep}abc.xyz")),PastedToken::Token(t) if t=="abc.xyz")
            );
        }
        assert!(matches!(
            read_pasted_token("Bearer"),
            PastedToken::MissingToken
        ));
    }

    #[test]
    fn invalid_season_links_do_not_select_a_show() {
        for path in [
            "season/no",
            "season/",
            "season/4294967296",
            "season/2/episode/3/season/4/episode/5",
        ] {
            assert_eq!(
                parse_tmdb_ref(&format!("https://www.themoviedb.org/tv/1396/{path}")),
                None
            );
        }
    }

    use super::*;
    use crate::Core::test_server::serve;
    use std::net::TcpListener;

    const TOKEN: &str = "eyJhbGciOiJIUzI1NiJ9.test-token.signature";

    fn client(base: &str) -> TmdbClient {
        TmdbClient::with_endpoint(TmdbToken::new(TOKEN), None, format!("{base}/3"), true)
    }

    fn route(path: &'static str, body: &str) -> (&'static str, &'static str, u16, String) {
        ("GET", path, 200, body.to_string())
    }

    const MATRIX: &str = r#"{"id":603,"title":"The Matrix","original_title":"The Matrix",
        "release_date":"1999-03-30","imdb_id":"tt0133093","poster_path":"/f89U3ADr1oiB1s9GkdPOEpXUk5H.jpg",
        "genres":[{"id":28,"name":"Action"},{"id":878,"name":"Science Fiction"}],
        "overview":"Set in the 22nd century...","runtime":136,
        "belongs_to_collection":{"id":2344,"name":"The Matrix Collection",
        "poster_path":"/bV9qTVHTVf0gkW0j7p7M0ILD4pG.jpg","backdrop_path":null}}"#;

    #[test]
    fn the_token_goes_only_in_the_authorization_header() {
        let (base, seen) = serve(vec![route(
            "/3/search/movie",
            r#"{"page":1,"results":[{"id":603,"title":"The Matrix","release_date":"1999-03-30"}]}"#,
        )]);
        let found = client(&base)
            .search_movie_candidates("The Matrix", Some("1999"))
            .unwrap();
        assert_eq!(
            found,
            vec![TmdbCandidate {
                kind: TmdbKind::Movie,
                id: 603,
                title: "The Matrix".into(),
                year: "1999".into(),
            }]
        );
        assert_eq!(found[0].reference(), "tmdb:movie/603");
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].authorization, format!("Bearer {TOKEN}"));
        assert_eq!(
            seen[0].target,
            "/3/search/movie?query=The+Matrix&include_adult=false&year=1999"
        );
        assert!(!seen[0].target.contains("test-token"));
    }

    #[test]
    fn a_refused_token_is_fatal_asked_once_and_never_repeated() {
        let (base, seen) = serve(vec![(
            "GET",
            "/3/search/movie",
            401,
            r#"{"status_code":7,"status_message":"Invalid API key: You must be granted a valid key.","success":false}"#
                .to_string(),
        )]);
        let err = client(&base).find_movie("The Matrix", None).unwrap_err();
        assert!(matches!(err, TmdbError::Fatal(_)), "{err:?}");
        let message = err.to_string();
        assert!(message.starts_with("TMDB: the API Read Access Token was refused"));
        assert!(!message.contains("test-token") && !message.contains(TOKEN));
        assert_eq!(seen.lock().unwrap().len(), 1, "a refusal is not retried");
    }

    #[test]
    fn no_token_is_fatal_and_needs_no_network() {
        let mut client = TmdbClient::with_endpoint(
            TmdbToken::new("  "),
            None,
            "http://127.0.0.1:9/3".into(),
            true,
        );
        assert!(!client.has_token());
        let err = client.find_movie("The Matrix", Some("1999")).unwrap_err();
        assert!(matches!(err, TmdbError::Fatal(_)));
        assert!(client.find_imdb("tt0133093").is_err());
    }

    #[test]
    fn pasted_text_is_read_as_the_token_and_the_api_key_is_told_apart() {
        assert!(matches!(read_pasted_token("   "), PastedToken::Empty));
        assert!(matches!(
            read_pasted_token(" 0123456789abcdef0123456789ABCDEF "),
            PastedToken::ApiKey
        ));
        match read_pasted_token("Bearer eyJhbGciOi\n JIUzI1NiJ9.abc.def ") {
            PastedToken::Token(token) => assert_eq!(token, "eyJhbGciOiJIUzI1NiJ9.abc.def"),
            _ => panic!("expected the token"),
        }
        match read_pasted_token("eyJ.payload.sig") {
            PastedToken::Token(token) => assert_eq!(token, "eyJ.payload.sig"),
            _ => panic!("expected the token"),
        }
    }

    #[test]
    fn a_movie_is_found_by_its_title_in_the_files_year_with_its_details() {
        let (base, seen) = serve(vec![
            route(
                "/3/search/movie?query=The+Matrix&include_adult=false&year=1999",
                r#"{"results":[{"id":604,"title":"The Matrix Reloaded","release_date":"2003-05-15"},
                               {"id":603,"title":"The Matrix","release_date":"1999-03-30"}]}"#,
            ),
            route("/3/movie/603", MATRIX),
        ]);
        let mut client = client(&base);
        let movie = client
            .find_movie("The Matrix", Some("1999"))
            .unwrap()
            .unwrap();
        assert_eq!(movie.id, 603);
        assert_eq!(movie.title, "The Matrix");
        assert_eq!(movie.year, "1999");
        assert_eq!(movie.imdb_id, "tt0133093");
        assert_eq!(movie.genres, vec!["Action", "Sci-Fi"]);
        assert_eq!(movie.runtime_minutes, Some(136));
        assert_eq!(
            movie.poster_url,
            "https://image.tmdb.org/t/p/w342/f89U3ADr1oiB1s9GkdPOEpXUk5H.jpg"
        );
        // The series it is in.
        assert_eq!(
            movie.collection,
            Some(TmdbCollection {
                id: 2344,
                name: "The Matrix Collection".into()
            })
        );
        // Asked again (another episode or a second file of it): from the cache.
        assert!(
            client
                .find_movie("the matrix", Some("1999"))
                .unwrap()
                .is_some()
        );
        assert_eq!(seen.lock().unwrap().len(), 2);
    }

    #[test]
    fn equal_year_movies_keep_their_literal_titles_and_separate_cache_entries() {
        let hits = r#"{"results":[{"id":1,"title":"Gift","release_date":"2015-01-23"},
            {"id":2,"title":"The Gift","release_date":"2015-08-07"}]}"#;
        let (base, seen) = serve(vec![
            route("/3/search/movie?", hits),
            route(
                "/3/movie/1",
                r#"{"id":1,"title":"Gift","release_date":"2015-01-23"}"#,
            ),
            route("/3/search/movie?", hits),
            route(
                "/3/movie/2",
                r#"{"id":2,"title":"The Gift","release_date":"2015-08-07"}"#,
            ),
        ]);
        let mut client = client(&base);
        for (query, id) in [("Gift", 1), ("The Gift", 2), ("the gift", 2), ("Gift", 1)] {
            assert_eq!(
                client.find_movie(query, Some("2015")).unwrap().unwrap().id,
                id
            );
        }
        assert_eq!(seen.lock().unwrap().len(), 4);
    }

    #[test]
    fn literal_show_titles_distinguish_series_with_the_same_comparison_key() {
        let hits = r#"{"results":[{"id":1,"name":"The Crossing"},
            {"id":2,"name":"Crossing"}]}"#;
        let (base, seen) = serve(vec![
            route("/3/search/tv?", hits),
            route("/3/tv/1?", r#"{"id":1,"name":"The Crossing"}"#),
            route("/3/search/tv?", hits),
            route("/3/tv/2?", r#"{"id":2,"name":"Crossing"}"#),
        ]);
        let mut client = client(&base);
        for (query, id) in [("The Crossing", 1), ("Crossing", 2), ("the crossing", 1)] {
            assert_eq!(client.find_show(query, None).unwrap().unwrap().id, id);
        }
        assert_eq!(seen.lock().unwrap().len(), 4);
    }

    #[test]
    fn a_short_or_unknown_runtime_cannot_hide_the_feature_in_a_loose_match() {
        let hits = r#"{"results":[
            {"id":1,"title":"Storm: The Making Of","release_date":"2012-07-01"},
            {"id":2,"title":"Storm: Preview","release_date":"2012-03-01"},
            {"id":3,"title":"Storm: First Light","release_date":"2012-04-01"}]}"#;
        let (base, seen) = serve(vec![
            route("/3/search/movie?", hits),
            route("/3/search/movie?", hits),
            route(
                "/3/movie/1",
                r#"{"id":1,"title":"Storm: The Making Of","runtime":12}"#,
            ),
            route(
                "/3/movie/2",
                r#"{"id":2,"title":"Storm: Preview","runtime":null}"#,
            ),
            route(
                "/3/movie/3",
                r#"{"id":3,"title":"Storm: First Light","runtime":97}"#,
            ),
        ]);
        let mut client = client(&base);
        assert_eq!(
            client
                .find_movie("Storm", Some("2012"))
                .unwrap()
                .unwrap()
                .id,
            3
        );
        assert_eq!(seen.lock().unwrap().len(), 5);
    }

    #[test]
    fn an_exact_year_still_checks_for_the_literal_movie_title() {
        let (base, seen) = serve(vec![
            route(
                "year=2016",
                r#"{"results":[{"id":1,"title":"Orchard Light","release_date":"2016-04-01"}]}"#,
            ),
            route(
                "/3/search/movie?",
                r#"{"results":[{"id":2,"original_title":"The Orchard Light","release_date":"2016-11-09"}]}"#,
            ),
            route(
                "/3/movie/2",
                r#"{"id":2,"original_title":"The Orchard Light","release_date":"2016-11-09"}"#,
            ),
        ]);
        let mut client = client(&base);
        for _ in 0..2 {
            let film = client
                .find_movie("The Orchard Light", Some("2016"))
                .unwrap()
                .unwrap();
            assert_eq!(film.id, 2);
        }
        let requests = seen.lock().unwrap();
        assert_eq!(requests.len(), 3);
        assert!(!requests[1].target.contains("year="));
    }

    #[test]
    fn a_failed_spelling_check_keeps_only_an_exact_year_fallback() {
        for (year, eligible) in [("2016", true), ("2015", false)] {
            let (base, seen) = serve(vec![
                route(
                    "year=",
                    r#"{"results":[{"id":1,"title":"Orchard Light","release_date":"2016-04-01"}]}"#,
                ),
                route(
                    "/3/search/movie?",
                    r#"{"results":[{"id":0,"title":"Incomplete"}]}"#,
                ),
                route(
                    "/3/movie/1",
                    r#"{"id":1,"title":"Orchard Light","release_date":"2016-04-01"}"#,
                ),
            ]);
            let result = client(&base).find_movie("The Orchard Light", Some(year));
            if eligible {
                assert_eq!(result.unwrap().unwrap().id, 1);
                assert_eq!(seen.lock().unwrap().len(), 3);
            } else {
                assert!(matches!(result, Err(TmdbError::InvalidRecord(_))));
                assert_eq!(seen.lock().unwrap().len(), 2);
            }
        }
    }

    #[test]
    fn an_adjacent_year_on_the_filtered_page_cannot_hide_the_exact_release() {
        let (base, seen) = serve(vec![
            route(
                "year=2000",
                r#"{"results":[{"id":1,"title":"Ghost","release_date":"1999-12-31"}]}"#,
            ),
            route(
                "/3/search/movie?",
                r#"{"results":[{"id":2,"title":"Ghost","release_date":"2000-05-05"}]}"#,
            ),
            route(
                "/3/movie/1",
                r#"{"id":1,"title":"Ghost","release_date":"1999-12-31"}"#,
            ),
            route(
                "/3/movie/2",
                r#"{"id":2,"title":"Ghost","release_date":"2000-05-05"}"#,
            ),
        ]);
        let mut client = client(&base);
        let movie = client.find_movie("Ghost", Some("2000")).unwrap().unwrap();
        assert_eq!(movie.id, 2);
        assert_eq!(seen.lock().unwrap().len(), 3);
        let hits = replies::read::<Vec<MovieHit>>(
            r#"[
            {"id":1,"title":"Ghost I","release_date":"1999-12-31"},
            {"id":2,"title":"Ghost II","release_date":"2000-05-05"}]"#,
        )
        .unwrap();
        assert_eq!(closest_movie(&hits, "ghost", 2000), Some(2));
    }

    #[test]
    fn the_same_title_a_year_off_is_taken_and_the_nearest_wins() {
        let (base, _server) = serve(vec![
            route(
                "/3/search/movie?query=Ghost&include_adult=false&year=2000",
                r#"{"results":[{"id":1,"title":"Ghost Story","release_date":"2000-01-01"}]}"#,
            ),
            route(
                "/3/search/movie?query=Ghost&include_adult=false",
                r#"{"results":[{"id":2,"title":"Ghost","release_date":"1990-07-12"},
                               {"id":3,"title":"Ghost","release_date":"2003-01-01"},
                               {"id":4,"original_title":"Ghost","title":"Spirit","release_date":"2001-02-02"},
                               {"id":5,"title":"Ghost","release_date":"2000-05-05"}]}"#,
            ),
            route(
                "/3/movie/5",
                r#"{"id":5,"title":"Ghost","release_date":"2000-05-05"}"#,
            ),
        ]);
        let movie = client(&base).find_movie("Ghost", Some("2000")).unwrap();
        assert_eq!(
            movie.map(|m| m.id),
            Some(5),
            "the file's own year before a year off"
        );

        // A year off, by the original title; three years off is another film.
        let hits: Vec<MovieHit> = replies::read(
            r#"[{"id":2,"title":"Ghost","release_date":"1990-07-12"},
                {"id":3,"title":"Ghost","release_date":"2003-01-01"},
                {"id":4,"original_title":"Ghost","title":"Spirit","release_date":"2001-02-02"}]"#,
        )
        .unwrap();
        assert_eq!(same_title_movie(&hits, "ghost", Some(2000)), Some(4));
        assert_eq!(same_title_movie(&hits, "ghost", Some(1985)), None);
        assert_eq!(
            same_title_movie(&hits, "ghost", None),
            Some(2),
            "no year: the first"
        );
    }

    #[test]
    fn a_film_released_again_and_one_with_a_tag_in_brackets_are_found_by_title() {
        // `Avengers.Endgame.Encore.2026...` reads as `Avengers Endgame` with no year (the 2026 is
        // the Encore's), and `The Devil's Rain (CG)` as `The Devil's Rain`: both are searched in
        // any year, and the film with the title is taken.
        let (base, seen) = serve(vec![
            route(
                "/3/search/movie?query=Avengers+Endgame&include_adult=false",
                r#"{"results":[{"id":299534,"title":"Avengers: Endgame","release_date":"2019-04-24"},
                               {"id":299536,"title":"Avengers: Infinity War","release_date":"2018-04-25"}]}"#,
            ),
            route(
                "/3/movie/299534",
                r#"{"id":299534,"title":"Avengers: Endgame","release_date":"2019-04-24",
                    "imdb_id":"tt4154796","runtime":181}"#,
            ),
            route(
                "/3/search/movie?query=The+Devil%27s+Rain&include_adult=false",
                r#"{"results":[{"id":9001,"title":"The Devil's Rain","release_date":"1975-08-07"}]}"#,
            ),
            route(
                "/3/movie/9001",
                r#"{"id":9001,"title":"The Devil's Rain","release_date":"1975-08-07",
                    "runtime":86}"#,
            ),
        ]);
        let mut client = client(&base);
        let endgame = client
            .find_movie("Avengers Endgame", None)
            .unwrap()
            .unwrap();
        assert_eq!((endgame.id, endgame.year.as_str()), (299534, "2019"));
        let rain = client
            .find_movie("The Devil's Rain", None)
            .unwrap()
            .unwrap();
        assert_eq!((rain.id, rain.year.as_str()), (9001, "1975"));
        assert_eq!(seen.lock().unwrap().len(), 4);
    }

    #[test]
    fn a_possessive_title_is_searched_with_its_apostrophe() {
        let (base, seen) = serve(vec![
            route(
                "/3/search/movie?query=Cutters+Way&include_adult=false&year=1981",
                r#"{"results":[]}"#,
            ),
            route(
                "/3/search/movie?query=Cutters+Way&include_adult=false",
                r#"{"results":[]}"#,
            ),
            route(
                "/3/search/movie?query=Cutter%27s+Way",
                r#"{"results":[{"id":42,"title":"Cutter's Way","release_date":"1981-03-20"}]}"#,
            ),
            route(
                "/3/movie/42",
                r#"{"id":42,"title":"Cutter's Way","release_date":"1981-03-20","runtime":109}"#,
            ),
        ]);
        let movie = client(&base)
            .find_movie("Cutters Way", Some("1981"))
            .unwrap();
        assert_eq!(
            movie.map(|m| m.title.clone()).as_deref(),
            Some("Cutter's Way")
        );
        assert_eq!(seen.lock().unwrap().len(), 4);
    }

    #[test]
    fn tmdbs_best_match_from_the_year_needs_every_word_and_is_never_a_short() {
        // `Borat` (2006) is the film with the long title.
        let (base, _server) = serve(vec![
            route(
                "/3/search/movie?query=Borat&include_adult=false&year=2006",
                r#"{"results":[{"id":496,"title":"Borat: Cultural Learnings of America for Make Benefit Glorious Nation of Kazakhstan","release_date":"2006-11-01"}]}"#,
            ),
            route(
                "/3/search/movie?query=Borat&include_adult=false",
                r#"{"results":[{"id":740985,"title":"Borat Subsequent Moviefilm","release_date":"2020-10-23"}]}"#,
            ),
            route(
                "/3/movie/496",
                r#"{"id":496,"title":"Borat: Cultural Learnings","release_date":"2006-11-01","runtime":84}"#,
            ),
        ]);
        let movie = client(&base).find_movie("Borat", Some("2006")).unwrap();
        assert_eq!(movie.map(|m| m.id), Some(496));

        // A home video named after a word and a year is not the film of that word.
        let (base, seen) = serve(vec![
            route(
                "/3/search/movie?query=Vacation+Footage&include_adult=false&year=2015",
                r#"{"results":[{"id":254470,"title":"Vacation","release_date":"2015-07-28"}]}"#,
            ),
            route(
                "/3/search/movie?query=Vacation+Footage&include_adult=false",
                r#"{"results":[]}"#,
            ),
        ]);
        assert!(
            client(&base)
                .find_movie("Vacation Footage", Some("2015"))
                .unwrap()
                .is_none()
        );
        assert_eq!(seen.lock().unwrap().len(), 2);

        // Nor is a short.
        let (base, _server) = serve(vec![
            route(
                "/3/search/movie?query=Night+Swim&include_adult=false&year=2014",
                r#"{"results":[{"id":7,"title":"Night Swim Short","release_date":"2014-01-01"}]}"#,
            ),
            route(
                "/3/search/movie?query=Night+Swim&include_adult=false",
                r#"{"results":[]}"#,
            ),
            route(
                "/3/movie/7",
                r#"{"id":7,"title":"Night Swim Short","release_date":"2014-01-01","runtime":12}"#,
            ),
        ]);
        assert!(
            client(&base)
                .find_movie("Night Swim", Some("2014"))
                .unwrap()
                .is_none()
        );
    }

    const BREAKING_BAD: &str = r#"{"id":1396,"name":"Breaking Bad","original_name":"Breaking Bad",
        "first_air_date":"2008-01-20","last_air_date":"2013-09-29","status":"Ended",
        "poster_path":"/ggFHVNu6YYI5L9pCfOacjizRGt.jpg","overview":"A chemistry teacher...",
        "genres":[{"id":18,"name":"Drama"},{"id":80,"name":"Crime"}],
        "seasons":[{"season_number":0,"episode_count":9},{"season_number":1,"episode_count":7},
                   {"season_number":2,"episode_count":13}],
        "external_ids":{"imdb_id":"tt0903747","tvdb_id":81189}}"#;

    const SEASON_ONE: &str = r#"{"season_number":1,"episodes":[
        {"id":62085,"season_number":1,"episode_number":1,"name":"Pilot","overview":"Walter White...","runtime":58,
         "crew":[{"job":"Director","name":"Vince Gilligan"},{"job":"Writer","name":"Vince Gilligan"}]},
        {"id":62086,"season_number":1,"episode_number":2,"name":"Cat's in the Bag...","runtime":48,"crew":null}]}"#;

    #[test]
    fn a_show_and_its_episode_are_found_with_imdb_id_years_and_director() {
        let (base, seen) = serve(vec![
            route(
                "/3/search/tv?query=Breaking+Bad",
                r#"{"results":[{"id":9,"name":"Breaking Bad: Original Minisodes","first_air_date":"2009-02-17"},
                               {"id":1396,"name":"Breaking Bad","first_air_date":"2008-01-20","origin_country":["US"]}]}"#,
            ),
            route("/3/tv/1396?append_to_response=external_ids", BREAKING_BAD),
            route("/3/tv/1396/season/1", SEASON_ONE),
        ]);
        let mut client = client(&base);
        let show = client.find_show("Breaking Bad", None).unwrap().unwrap();
        assert_eq!(show.id, 1396);
        assert_eq!(show.name, "Breaking Bad");
        assert_eq!(show.year_display, "2008 - 2013");
        assert_eq!(show.imdb_id, "tt0903747");
        assert_eq!(show.genres, vec!["Drama", "Crime"]);
        assert_eq!(show.seasons, vec![(0, 9), (1, 7), (2, 13)]);
        let pilot = client.episode(&show, Some(1), 1).unwrap().unwrap();
        assert_eq!(pilot.name, "Pilot");
        assert_eq!(pilot.runtime_minutes, Some(58));
        assert_eq!(pilot.directors, vec!["Vince Gilligan"]);
        // The second episode comes from the season already fetched; one with no crew has no
        // director.
        let second = client.episode(&show, Some(1), 2).unwrap().unwrap();
        assert!(second.directors.is_empty());
        assert!(client.episode(&show, Some(1), 9).unwrap().is_none());
        assert_eq!(seen.lock().unwrap().len(), 3);
    }

    #[test]
    fn an_episode_without_a_season_is_counted_through_the_seasons() {
        let show = TmdbShow {
            id: 1,
            name: "Show".into(),
            year_display: "2008".into(),
            imdb_id: String::new(),
            poster_url: String::new(),
            genres: Vec::new(),
            overview: String::new(),
            seasons: vec![(0, 9), (1, 7), (2, 13)],
            premieres: Vec::new(),
        };
        assert_eq!(show.nth_episode(1), Some((1, 1)));
        assert_eq!(show.nth_episode(7), Some((1, 7)));
        assert_eq!(show.nth_episode(8), Some((2, 1)));
        assert_eq!(show.nth_episode(20), Some((2, 13)));
        assert_eq!(show.nth_episode(21), None);
        assert_eq!(show.nth_episode(0), None);
    }

    fn show_hit(id: u64, name: &str, year: &str, country: &str) -> ShowHit {
        ShowHit {
            id,
            name: Some(name.into()),
            original_name: None,
            first_air_date: Some(format!("{year}-01-01")),
            origin_country: Some(vec![country.into()]),
        }
    }

    #[test]
    fn repeated_title_words_each_need_a_match() {
        assert!(!has_every_word(Some("Moon Rising"), "moon moon"));
        assert!(has_every_word(Some("Moon Rising Moon"), "moon moon"));
        let hit = show_hit(1, "Moon Rising", "2020", "XY");
        assert_eq!(best_show(&[hit], "moon moon", Some(2020)), None);
        let movie = MovieHit {
            id: 2,
            title: Some("Moon Rising".into()),
            original_title: None,
            release_date: Some("2020-01-01".into()),
        };
        assert_eq!(closest_movie(&[movie], "moon moon", 2020), None);
    }

    #[test]
    fn full_show_titles_outrank_inferred_origin_suffixes() {
        let mut hits = [
            show_hit(1, "Story", "2020", "XY"),
            show_hit(2, "Story XY", "2020", "ZZ"),
        ];
        assert_eq!(best_show(&hits, "story xy", None), Some(2));
        hits[1].original_name = hits[1].name.take();
        assert_eq!(best_show(&hits, "story xy", Some(2020)), Some(2));
        hits[1].first_air_date = Some("2022-01-01".into());
        assert_eq!(best_show(&hits, "story xy", Some(2020)), Some(1));
    }

    #[test]
    fn wrong_year_show_hit_does_not_hide_a_same_title_remake() {
        let (base, seen) = serve(vec![
            route(
                "first_air_date_year=2020",
                r#"{"results":[{"id":10,"name":"Story","first_air_date":"1990-01-01"}]}"#,
            ),
            route(
                "/3/search/tv?query=Story&",
                r#"{"results":[{"id":20,"name":"Story","first_air_date":"2020-01-01"}]}"#,
            ),
            route(
                "/3/tv/20?",
                r#"{"id":20,"name":"Story","first_air_date":"2020-01-01"}"#,
            ),
        ]);
        let mut client = client(&base);
        assert_eq!(
            client.find_show("Story", Some("2020")).unwrap().unwrap().id,
            20
        );
        assert_eq!(seen.lock().unwrap().len(), 3);
    }

    #[test]
    fn show_lookup_retries_an_explicit_suffix_against_provider_origins() {
        let (alias, origin) = crate::Core::regions::aliases()
            .filter(|(alias, code)| alias.len() == 3 && code.len() == 2)
            .min()
            .unwrap();
        let title = format!("Story ({alias})");
        let (base, seen) = serve(vec![
            route("/3/search/tv?query=Story+", r#"{"results":[]}"#),
            route(
                "/3/search/tv?query=Story&",
                &format!(
                    r#"{{"results":[{{"id":1,"name":"Story","origin_country":["ZZ"]}},{{"id":2,"name":"Story","origin_country":["{origin}"]}}]}}"#
                ),
            ),
            route("/3/tv/2?", r#"{"id":2,"name":"Story"}"#),
        ]);
        let mut client = client(&base);
        for _ in 0..2 {
            assert_eq!(client.find_show(&title, None).unwrap().unwrap().id, 2);
        }
        assert_eq!(seen.lock().unwrap().len(), 3);
        assert_eq!(region_base(&format!("Story {alias}")), Some("Story"));
        assert_eq!(
            region_base(&format!("Story {}", alias.to_lowercase())),
            None
        );
        assert_eq!(region_base("Story (XXXX)"), None);
    }

    #[test]
    fn series_matching_uses_the_providers_codes_and_unambiguous_aliases() {
        let mut hit = show_hit(21, "Series", "2023", "BR");
        hit.origin_country.as_mut().unwrap().push("JP".into());
        let other = show_hit(12, "Series", "2023", "DE");
        let hits = [other, hit];
        for suffix in ["BR", "br", "BRA", "JP", "JPN"] {
            assert_eq!(
                best_show(&hits, &comparable_title(&format!("Series {suffix}")), None),
                Some(21)
            );
        }
        assert_eq!(
            best_show(&hits, &comparable_title("Series DE"), None),
            Some(12)
        );
        assert_eq!(best_show(&hits, &comparable_title("Series FR"), None), None);
        assert_eq!(
            best_show(&hits, &comparable_title("Series"), None),
            Some(12)
        );
    }

    #[test]
    fn a_show_is_chosen_by_title_year_and_the_country_a_release_name_gives() {
        let hits = vec![
            show_hit(2996, "The Office", "2001", "GB"),
            show_hit(2316, "The Office", "2005", "US"),
            show_hit(5, "Office Space Stories", "2005", "US"),
        ];
        assert_eq!(
            best_show(&hits, &comparable_title("The Office US"), None),
            Some(2316)
        );
        assert_eq!(
            best_show(&hits, &comparable_title("The Office (UK)"), None),
            Some(2996)
        );
        assert_eq!(
            best_show(&hits, &comparable_title("The Office"), Some(2005)),
            Some(2316)
        );
        assert_eq!(
            best_show(&hits, &comparable_title("The Office"), None),
            Some(2996)
        );
        // TMDB's best match only when it carries every word.
        assert_eq!(
            best_show(&hits, &comparable_title("Office Space"), None),
            Some(5)
        );
        assert_eq!(
            best_show(&hits, &comparable_title("Office Party"), None),
            None
        );
    }

    fn show_record(reply: &str) -> TmdbShow {
        show_from(replies::read::<ShowRecord>(reply).unwrap())
    }

    #[test]
    fn placeholder_tmdb_dates_cannot_create_a_zero_or_reversed_year_range() {
        assert_eq!(year_of(Some("0000-00-00")), "");
        let show = show_record(
            r#"{"id":2,"name":"Test","first_air_date":"2019-02-10",
            "last_air_date":"2017-01-05","status":"Ended","seasons":[
                {"season_number":1,"episode_count":6},{"season_number":2,"episode_count":6}]}"#,
        );
        assert_eq!(show.year_display, "2019");
    }

    #[test]
    fn a_shows_years_follow_its_status_and_seasons() {
        let ongoing = show_record(
            r#"{"id":1,"name":"A","first_air_date":"2019-11-12","last_air_date":"2023-04-01",
                "status":"Returning Series","seasons":[{"season_number":1,"episode_count":8},{"season_number":2,"episode_count":8}]}"#,
        );
        assert_eq!(ongoing.year_display, "2019 - Present");
        let one_season = show_record(
            r#"{"id":2,"name":"B","first_air_date":"2010-01-01","last_air_date":"2011-03-01",
                "status":"Ended","seasons":[{"season_number":0,"episode_count":2},{"season_number":1,"episode_count":10}]}"#,
        );
        assert_eq!(one_season.year_display, "2010");
        let canceled = show_record(
            r#"{"id":3,"original_name":"Dark","first_air_date":"2017-12-01","last_air_date":"2020-06-27",
                "status":"Canceled","seasons":[{"season_number":1,"episode_count":10},{"season_number":2,"episode_count":8},{"season_number":3,"episode_count":8}]}"#,
        );
        assert_eq!(canceled.year_display, "2017 - 2020");
        assert_eq!(
            canceled.name, "Dark",
            "the original name when there is no other"
        );
        let undated =
            show_record(r#"{"id":4,"name":"D","seasons":null,"genres":null,"external_ids":null}"#);
        assert_eq!(undated.year_display, "Unknown");
        assert!(undated.seasons.is_empty() && undated.genres.is_empty());
        assert!(undated.imdb_id.is_empty() && undated.poster_url.is_empty());
    }

    #[test]
    fn genres_are_spelt_as_imdb_spells_them() {
        let genres: Vec<Genre> = replies::read(
            r#"[{"name":"Action & Adventure"},{"name":"Science Fiction"},{"name":"Sci-Fi & Fantasy"},
                {"name":"TV Movie"},{"name":"Kids"},{"name":"Drama"},{"name":"Adventure"},
                {"name":"War & Politics"},{"name":"Soap"},{"name":"Reality"},{"name":"Talk"},{"name":null}]"#,
        )
        .unwrap();
        assert_eq!(
            genres_from(Some(&genres)),
            vec![
                "Action",
                "Adventure",
                "Sci-Fi",
                "Fantasy",
                "Family",
                "Drama",
                "War",
                "Reality-TV",
                "Talk-Show"
            ]
        );
    }

    #[test]
    fn incomplete_episode_links_never_become_show_selections() {
        for page in [
            "tmdb.org/tv/41/episode/2",
            "tmdb.org/tv/41/season//episode/2",
            "tmdb.org/tv/41/season/3/episode/",
        ] {
            assert_eq!(parse_tmdb_ref(page), None, "{page}");
        }
    }

    #[test]
    fn a_tmdb_show_hit_with_missing_details_is_retryable_by_title_and_id() {
        let hit = r#"{"results":[{"id":1396,"name":"Breaking Bad"}]}"#;
        let (base, seen) = serve(vec![
            route("/3/search/tv", hit),
            ("GET", "/3/tv/1396?", 404, "{}".into()),
            route("/3/search/tv", hit),
            route("/3/tv/1396?", BREAKING_BAD),
        ]);
        let mut client = client(&base);
        assert!(matches!(
            client.find_show("Breaking Bad", None),
            Err(TmdbError::InvalidRecord(_))
        ));
        assert_eq!(
            client.find_show("Breaking Bad", None).unwrap().unwrap().id,
            1396
        );
        assert_eq!(seen.lock().unwrap().len(), 4);
    }

    #[test]
    fn large_season_keeps_credits_and_rejects_duplicate_rows_across_windows() {
        let count = crate::Core::parallel::ROW_BATCH as u32 + 35;
        let season = || SeasonRecord {
            show_id: Some(41),
            season_number: Some(1),
            episodes: (1..=count)
                .rev()
                .map(|n| EpisodeRecord {
                    id: u64::from(n),
                    show_id: Some(41),
                    season_number: Some(1),
                    episode_number: n,
                    name: Some(format!(" Épisode {n} ")),
                    air_date: None,
                    overview: Some(" Résumé ".into()),
                    runtime: Some(0),
                    crew: (n == 1).then(|| {
                        [" Zoe ", "Ari", "Zoe"]
                            .into_iter()
                            .map(|name| CrewMember {
                                job: Some("Director".into()),
                                name: Some(name.into()),
                            })
                            .collect()
                    }),
                })
                .collect(),
        };
        let rows = episodes_from(season(), 41, 1).unwrap();
        assert_eq!(rows.len(), count as usize);
        assert_eq!(rows[0].directors, ["Zoe", "Ari"]);
        let show = show_record(
            r#"{"id":41,"name":"Test","seasons":[{"season_number":1,"episode_count":1}]}"#,
        );
        let mut client = client("http://127.0.0.1:1");
        client.seasons.insert((41, 1), Some(Arc::new(rows)));
        for n in [1, 2, count / 2, count - 1, count] {
            let episode = client.episode(&show, Some(1), n).unwrap().unwrap();
            assert_eq!(episode.name, format!("Épisode {n}"));
            assert_eq!(episode.overview, "Résumé");
            assert_eq!(episode.runtime_minutes, None);
        }
        assert!(client.episode(&show, Some(1), count + 1).unwrap().is_none());
        assert_eq!(client.network_requests(), 0);
        for duplicate_id in [true, false] {
            let mut bad = season();
            let last = bad.episodes.last_mut().unwrap();
            if duplicate_id {
                last.id = u64::from(count);
            } else {
                last.episode_number = count;
            }
            assert!(matches!(
                episodes_from(bad, 41, 1),
                Err(TmdbError::InvalidRecord(_))
            ));
        }
    }

    #[test]
    fn a_full_row_count_cannot_hide_an_advertised_episode_gap() {
        let show = show_record(
            r#"{"id":41,"name":"Test","seasons":[{"season_number":1,"episode_count":2}]}"#,
        );
        let (base, seen) = serve(vec![
            route(
                "/3/tv/41/season/1",
                r#"{"episodes":[{"id":7,"episode_number":1},{"id":9,"episode_number":3}]}"#,
            ),
            route(
                "/3/tv/41/season/1",
                r#"{"episodes":[{"id":7,"episode_number":1},{"id":8,"episode_number":2}]}"#,
            ),
        ]);
        let mut scan = client(&base);
        assert!(matches!(
            scan.episode(&show, None, 2),
            Err(TmdbError::InvalidRecord(_))
        ));
        // The list stands for the rest of this scan, for the episodes it does have.
        assert_eq!(scan.episode(&show, Some(1), 3).unwrap().unwrap().id, 9);
        assert!(matches!(
            scan.episode(&show, Some(1), 2),
            Err(TmdbError::InvalidRecord(_))
        ));
        assert!(scan.has_season(41, 1));
        assert_eq!(seen.lock().unwrap().len(), 1);
        let mut next = client(&base);
        assert_eq!(next.episode(&show, Some(1), 2).unwrap().unwrap().id, 8);
        assert!(next.episode(&show, Some(1), 3).unwrap().is_none());
        assert_eq!(seen.lock().unwrap().len(), 2);
    }

    #[test]
    fn a_season_that_counts_on_from_the_one_before_is_complete() {
        let show = show_record(
            r#"{"id":41,"name":"Test","seasons":[{"season_number":1,"episode_count":61},
                {"season_number":2,"episode_count":3}]}"#,
        );
        let row = |n: u32| TmdbEpisode {
            id: u64::from(n),
            season: 2,
            number: n,
            name: format!("Episode {n}"),
            overview: String::new(),
            aired: String::new(),
            runtime_minutes: None,
            directors: Vec::new(),
        };
        for (numbers, complete) in [
            (vec![62, 63, 64], true),
            (vec![62, 63, 64, 65], true),
            (vec![62, 63], false),
            (vec![62, 64, 65], false),
            (vec![], false),
        ] {
            let mut client = client("http://127.0.0.1:1");
            let rows: Vec<_> = numbers.iter().map(|&n| row(n)).collect();
            client.seasons.insert((41, 2), Some(Arc::new(rows)));
            let by_season = client.episode(&show, Some(2), 1);
            let through_the_show = client.episode(&show, None, 62);
            if complete {
                assert_eq!(by_season.unwrap(), None, "{numbers:?}");
                assert_eq!(through_the_show.unwrap().unwrap().id, 62, "{numbers:?}");
            } else {
                assert!(matches!(by_season, Err(TmdbError::InvalidRecord(_))));
                assert!(matches!(through_the_show, Err(TmdbError::InvalidRecord(_))));
            }
        }
    }

    #[test]
    fn a_season_from_another_show_is_rejected_before_caching() {
        let (base, seen) = serve(vec![
            route(
                "/3/tv/41/season/1",
                r#"{"show_id":42,"season_number":1,"episodes":[{"id":7,"episode_number":2}]}"#,
            ),
            route(
                "/3/tv/41/season/1",
                r#"{"show_id":41,"season_number":1,"episodes":[{"id":8,"episode_number":2}]}"#,
            ),
        ]);
        let mut client = client(&base);
        assert!(matches!(
            client.season(41, 1),
            Err(TmdbError::InvalidRecord(_))
        ));
        assert_eq!(client.season(41, 1).unwrap().unwrap()[0].id, 8);
        assert_eq!(seen.lock().unwrap().len(), 2);
    }

    #[test]
    fn fix_match_ids_and_addresses_are_read() {
        assert_eq!(parse_tmdb_ref("tmdb:movie/603"), Some(TmdbRef::Movie(603)));
        assert_eq!(
            parse_tmdb_ref(" TMDB:tv/1396 "),
            Some(TmdbRef::Show {
                id: 1396,
                episode: None
            })
        );
        assert_eq!(
            parse_tmdb_ref("tmdb: show 1396"),
            Some(TmdbRef::Show {
                id: 1396,
                episode: None
            })
        );
        assert_eq!(parse_tmdb_ref("tmdb:603"), Some(TmdbRef::Either(603)));
        assert_eq!(
            parse_tmdb_ref("https://www.themoviedb.org/movie/603-the-matrix?language=en-US"),
            Some(TmdbRef::Movie(603))
        );
        assert_eq!(
            parse_tmdb_ref("themoviedb.org/tv/1396-breaking-bad/season/2"),
            Some(TmdbRef::Show {
                id: 1396,
                episode: None
            })
        );
        assert_eq!(
            parse_tmdb_ref("https://www.themoviedb.org/tv/1396-breaking-bad/season/0/episode/3"),
            Some(TmdbRef::Show {
                id: 1396,
                episode: Some((0, 3))
            })
        );
        assert_eq!(
            parse_tmdb_ref("https://www.tmdb.org/movie/11"),
            Some(TmdbRef::Movie(11))
        );
        for other in [
            "tt0133093",
            "603",
            "tvdb:81189",
            "tmdb:movie/x",
            "tmdb:0",
            "https://www.themoviedb.org/person/287-brad-pitt",
            "https://notthemoviedb.org.example.com/movie/603",
            "https://www.imdb.com/title/tt0133093/",
        ] {
            assert_eq!(parse_tmdb_ref(other), None, "{other}");
        }
        assert_eq!(
            TmdbRef::Show {
                id: 1396,
                episode: None
            }
            .to_string(),
            "show 1396"
        );
    }

    #[test]
    fn an_imdb_id_is_found_as_a_movie_a_show_or_an_episode() {
        let (base, seen) = serve(vec![
            route(
                "/3/find/tt0133093",
                r#"{"movie_results":[{"id":603,"poster_path":"/m.jpg"}],"tv_results":[],"tv_episode_results":[]}"#,
            ),
            route(
                "/3/find/tt0903747",
                r#"{"movie_results":[],"tv_results":[{"id":1396,"poster_path":null}],"tv_episode_results":[]}"#,
            ),
            route(
                "/3/find/tt0959621",
                r#"{"movie_results":[],"tv_results":[],"tv_episode_results":[{"id":62085,"show_id":1396,"season_number":1,"episode_number":1}]}"#,
            ),
            route(
                "/3/find/tt9999999",
                r#"{"movie_results":[],"tv_results":[],"tv_episode_results":[]}"#,
            ),
        ]);
        let client = client(&base);
        assert_eq!(
            client
                .find_imdb("https://www.imdb.com/title/tt0133093/")
                .unwrap(),
            TmdbFound::Movie {
                id: 603,
                poster_url: "https://image.tmdb.org/t/p/w342/m.jpg".into()
            }
        );
        assert_eq!(
            client.poster_for_imdb("tt0903747").unwrap(),
            None,
            "no poster"
        );
        assert_eq!(
            client.find_imdb("tt0959621").unwrap(),
            TmdbFound::Episode {
                id: 62085,
                show: 1396,
                season: 1,
                number: 1
            }
        );
        assert_eq!(client.find_imdb("tt9999999").unwrap(), TmdbFound::Nothing);
        assert_eq!(client.find_imdb("nonsense").unwrap(), TmdbFound::Nothing);
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 4, "nonsense is not asked about");
        assert!(
            seen.iter()
                .all(|s| s.target.ends_with("?external_source=imdb_id"))
        );
    }

    #[test]
    fn fix_match_keeps_usable_rows_without_guessing_during_a_scan() {
        let movies = r#"{"results":[{"id":null,"title":"Missing"},{"id":"bad","title":"Broken"},
            {"id":603,"original_title":"The Matrix"},{"id":7,"title":" "}]}"#;
        let shows = r#"{"results":[{"name":"Missing"},{"id":12,"name":"The Show"},
            {"id":0,"name":"Zero"},{"id":15,"original_name":"Another Show"}]}"#;
        let (base, seen) = serve(vec![
            route("/3/search/movie", movies),
            route("/3/search/tv", shows),
            route("/3/search/movie", movies),
            route("/3/search/tv", shows),
            route(
                "/3/search/movie",
                r#"{"results":[{"id":0,"title":"Zero"}]}"#,
            ),
            route("/3/search/tv", r#"{"results":[]}"#),
        ]);
        let mut client = client(&base);
        let films = client.search_movie_candidates("Matrix", None).unwrap();
        assert_eq!(films.len(), 1);
        assert_eq!(films[0].id, 603);
        let series = client.search_show_candidates("Show", None).unwrap();
        assert_eq!(series.iter().map(|s| s.id).collect::<Vec<_>>(), [12, 15]);
        assert!(matches!(
            client.find_movie("Matrix", None),
            Err(TmdbError::InvalidRecord(_))
        ));
        assert!(matches!(
            client.find_show("Show", None),
            Err(TmdbError::InvalidRecord(_))
        ));
        assert!(matches!(
            client.search_movie_candidates("Zero", None),
            Err(TmdbError::InvalidRecord(_))
        ));
        assert!(
            client
                .search_show_candidates("Absent", None)
                .unwrap()
                .is_empty()
        );
        assert_eq!(seen.lock().unwrap().len(), 6);
    }

    #[test]
    fn conflicting_release_year_does_not_poison_a_repeat_lookup() {
        let hit = r#"{"results":[{"id":603,"title":"The Matrix","release_date":"1999-03-30"}]}"#;
        let (base, seen) = serve(vec![
            route("/3/search/movie", hit),
            route("/3/movie/603", &MATRIX.replace("1999", "2010")),
            route("/3/search/movie", hit),
            route("/3/movie/603", MATRIX),
        ]);
        let mut client = client(&base);
        assert!(matches!(
            client.find_movie("The Matrix", Some("1999")),
            Err(TmdbError::InvalidRecord(_))
        ));
        let found = client
            .find_movie("The Matrix", Some("1999"))
            .unwrap()
            .unwrap();
        assert_eq!(found.year, "1999");
        assert_eq!(client.movie(603).unwrap().unwrap().year, "1999");
        assert_eq!(seen.lock().unwrap().len(), 4);
    }

    #[test]
    fn a_missing_search_results_field_is_a_service_failure() {
        assert!(matches!(
            interpret::<Page<MovieHit>>(200, "{}"),
            Err(TmdbError::Transient(_))
        ));
        assert!(
            interpret::<Page<MovieHit>>(200, r#"{"results":[]}"#)
                .unwrap()
                .results
                .is_empty()
        );
    }

    #[test]
    fn too_many_requests_and_server_errors_are_retried() {
        let (base, seen) = serve(vec![
            (
                "GET",
                "/3/movie/603",
                429,
                r#"{"status_code":25}"#.to_string(),
            ),
            (
                "GET",
                "/3/movie/603",
                503,
                "Service Unavailable".to_string(),
            ),
            route("/3/movie/603", MATRIX),
        ]);
        let movie = client(&base).movie(603).unwrap().unwrap();
        assert_eq!(movie.title, "The Matrix");
        assert_eq!(seen.lock().unwrap().len(), 3);
    }

    #[test]
    fn a_missing_title_is_remembered_as_missing() {
        let (base, seen) = serve(vec![
            (
                "GET",
                "/3/movie/1",
                404,
                r#"{"status_code":34,"success":false}"#.to_string(),
            ),
            (
                "GET",
                "/3/tv/2",
                404,
                r#"{"status_code":34,"success":false}"#.to_string(),
            ),
            (
                "GET",
                "/3/tv/3/season/9",
                404,
                r#"{"status_code":34,"success":false}"#.to_string(),
            ),
        ]);
        let mut client = client(&base);
        assert!(client.movie(1).unwrap().is_none());
        assert!(client.movie(1).unwrap().is_none());
        assert!(client.show(2).unwrap().is_none());
        assert!(client.season(3, 9).unwrap().is_none());
        assert!(client.season(3, 9).unwrap().is_none());
        assert_eq!(seen.lock().unwrap().len(), 3);
    }

    #[test]
    fn cancel_interrupts_a_request_in_flight() {
        // A server that accepts the connection but never answers: without cancellation the
        // request would hang for the full request timeout.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        thread::spawn(move || {
            let held = listener.accept();
            thread::sleep(Duration::from_secs(5));
            drop(held);
        });
        let flag = Arc::new(AtomicBool::new(false));
        let mut client = TmdbClient::with_endpoint(
            TmdbToken::new(TOKEN),
            Some(flag.clone()),
            format!("http://{addr}/3"),
            true,
        );
        let canceller = {
            let flag = flag.clone();
            thread::spawn(move || {
                thread::sleep(Duration::from_millis(300));
                flag.store(true, Ordering::Relaxed);
            })
        };
        let started = Instant::now();
        let err = client.find_movie("The Matrix", None).unwrap_err();
        canceller.join().unwrap();
        assert_eq!(err, TmdbError::Cancelled);
        assert!(started.elapsed() < Duration::from_secs(1));
    }
}
