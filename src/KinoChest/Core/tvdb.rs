//! TVDb (API v4) client for TV series and episodes.
//!
//! A scan finds each show once: a search by name (and year), the series record, and its whole
//! episode list in aired order (the numbering release files follow), with English titles and
//! plots where TVDb has them. Everything is cached for the client's lifetime (one scan, or one
//! Fix Match), misses included, so a folder of 50 episodes of one show costs a handful of
//! requests.
//!
//! Access needs a project API key and, for a subscriber-supported key, the user's PIN. Both are
//! sent only in the body of the login request; the bearer token it returns goes in a header. None
//! of the three ever appears in a URL, an error message, or a log line.

use crate::Core::{air_date::AirDate, lookup::of_the_day, omdb::format_tv_series_years, replies};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock, mpsc};
use std::thread;
use std::time::{Duration, Instant};

const TVDB_ENDPOINT: &str = "https://api4.thetvdb.com/v4";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(6);
static RATE_LIMIT: std::sync::LazyLock<replies::RateLimit> =
    std::sync::LazyLock::new(replies::RateLimit::default);
const MAX_ATTEMPTS: u32 = 3;
const FIRST_RETRY_DELAY: Duration = Duration::from_millis(400);
/// How often an in-flight request checks the cancel flag.
const CANCEL_POLL: Duration = Duration::from_millis(50);
/// Search results considered when picking a show.
const SEARCH_LIMIT: &str = "10";
/// TVDb returns up to 500 episodes per page. Bound the work in one operation, and retain
/// the next page within this client so a retry need not download completed pages again.
const MAX_EPISODE_PAGES: u32 = 40;
const MAX_SERIES_EPISODES: usize = 100_000;

/// Why a TVDb lookup did not produce a result. Messages never contain the key, the PIN, or
/// the token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TvdbError {
    /// TVDb answered definitively that nothing matches.
    NotFound(String),
    /// TVDb answered, but what it says about this show does not fit together. That is no reason
    /// to stop asking about other shows.
    InvalidRecord(String),
    /// The key or PIN was refused, or no key is set: every further request would fail the same
    /// way.
    Fatal(String),
    /// Network trouble, a timeout, HTTP 429/5xx, or an unreadable response. Worth retrying later.
    Transient(String),
    /// The caller cancelled while a request was waiting or in flight.
    Cancelled,
}

impl fmt::Display for TvdbError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TvdbError::NotFound(msg)
            | TvdbError::InvalidRecord(msg)
            | TvdbError::Fatal(msg)
            | TvdbError::Transient(msg) => {
                write!(f, "TVDb: {msg}")
            }
            TvdbError::Cancelled => write!(f, "Cancelled"),
        }
    }
}

/// The project API key and, for a subscriber-supported key, the user's PIN. Deliberately not
/// `Debug`: nothing should be able to print them.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct TvdbCredentials {
    pub api_key: String,
    pub pin: String,
}

impl TvdbCredentials {
    pub fn new(api_key: &str, pin: &str) -> Self {
        Self {
            api_key: api_key.trim().to_string(),
            pin: pin.trim().to_string(),
        }
    }

    pub fn is_set(&self) -> bool {
        !self.api_key.is_empty()
    }
}

/// A show as the catalogue uses it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TvdbSeries {
    pub id: u64,
    /// The English title when TVDb has one, else the original.
    pub name: String,
    /// `2008`, `2008 - 2013`, or `2019 - Present` (see [`format_tv_series_years`]).
    pub year_display: String,
    /// From TVDb's links to other sites; empty when it has none.
    pub imdb_id: String,
    pub poster_url: String,
    /// Genre names as IMDb (and so OMDb) spells them, where the two differ.
    pub genres: Vec<String>,
    pub overview: String,
    /// Every episode, in aired order (or the show's default order when it has no aired order).
    pub(crate) episodes: AiredEpisodes,
}

// Keep the ordered rows immutable so the cached positions cannot go stale.
// Shows requested only by season never need the overall numbering index.
#[derive(Debug, Clone, Default, Eq)]
pub(crate) struct AiredEpisodes {
    rows: Vec<TvdbEpisode>,
    overall: OnceLock<HashMap<u32, usize>>,
}

impl PartialEq for AiredEpisodes {
    fn eq(&self, other: &Self) -> bool {
        self.rows == other.rows
    }
}

impl AiredEpisodes {
    fn overall_positions(&self) -> HashMap<u32, usize> {
        let first = self.rows.partition_point(|e| e.season == 0);
        let regular = &self.rows[first..];
        let mut positions = HashMap::new();
        // Explicit positions anywhere in the listing outrank inferred ones.
        // As in the original ordered lookup, the first explicit match wins.
        for (i, row) in regular.iter().enumerate() {
            if let Some(n) = row.absolute {
                positions.entry(n).or_insert(first + i);
            }
        }
        // Only infer positions up to the first gap or conflicting number.
        // The provider response has a much smaller limit than u32::MAX.
        let (mut season, mut episode) = (1u32, 0u32);
        for (i, row) in regular.iter().enumerate() {
            if row.season != season {
                if episode == 0 || season.checked_add(1) != Some(row.season) {
                    break;
                }
                season = row.season;
                episode = 0;
            }
            episode += 1;
            let position = (i + 1) as u32;
            if row.number != episode || row.absolute.is_some_and(|n| n != position) {
                break;
            }
            positions.entry(position).or_insert(first + i);
        }
        positions
    }
}

impl TvdbSeries {
    /// The episode numbered `episode` in season `season` (season 0 holds the specials).
    pub fn episode(&self, season: u32, episode: u32) -> Option<&TvdbEpisode> {
        // The complete list is already in aired order. Reuse that order
        // for every file in the scan, including specials and sparse seasons.
        self.episodes
            .rows
            .binary_search_by_key(&(season, episode), |e| (e.season, e.number))
            .ok()
            .map(|index| &self.episodes.rows[index])
    }

    /// The show's `number`th episode, for a file numbered without a season (`Episode 4`): the
    /// episode TVDb numbers so overall, else the `number`th of the show's episodes in order,
    /// specials aside. No season is assumed.
    pub fn nth_episode(&self, number: u32) -> Option<&TvdbEpisode> {
        if number == 0 {
            return None;
        }
        let list = &self.episodes;
        let positions = list.overall.get_or_init(|| list.overall_positions());
        positions.get(&number).and_then(|&i| list.rows.get(i))
    }

    /// The episode that aired on a day, for a daily show's file (see [`of_the_day`]).
    pub(crate) fn aired_on(&self, day: AirDate, title: Option<&str>) -> Option<&TvdbEpisode> {
        let day = day.to_string();
        of_the_day(
            self.episodes.rows.iter().filter(|row| row.aired == day),
            |row| (row.season, &row.name),
            title,
        )
    }
}

/// TVDb's page for a series (by its ID; TVDb forwards it to the page's current address).
pub fn series_url(id: u64) -> String {
    format!("https://thetvdb.com/dereferrer/series/{id}")
}

/// TVDb's page for an episode.
pub fn episode_url(id: u64) -> String {
    format!("https://thetvdb.com/dereferrer/episode/{id}")
}

/// A show named in Fix Match: by its TVDb ID, or by the name in its page's address.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TvdbShowRef {
    Id(u64),
    /// The name in a show page's address (`breaking-bad` in
    /// `https://thetvdb.com/series/breaking-bad`), looked up on TVDb. It can be all digits
    /// (`/series/1923`), so it is never read as an ID.
    Slug(String),
}

impl fmt::Display for TvdbShowRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TvdbShowRef::Id(id) => write!(f, "{id}"),
            TvdbShowRef::Slug(slug) => write!(f, "{slug}"),
        }
    }
}

/// The TVDb show Fix Match was given, if any: `tvdb:81189`, `tvdb 81189`, the bare number, a
/// show's page address (`https://thetvdb.com/series/breaking-bad`, or any page under it, such as
/// a season's or an episode's), or an address that carries the number
/// (`https://thetvdb.com/dereferrer/series/81189`, `https://thetvdb.com/?tab=series&id=81189`).
/// `None` for anything else, such as an IMDb ID or a TVDb page that is not a show's.
pub fn parse_tvdb_show(input: &str) -> Option<TvdbShowRef> {
    let text = input.trim().to_ascii_lowercase();
    let number = |text: &str| -> Option<u64> {
        if !text.bytes().all(|c| c.is_ascii_digit()) {
            return None;
        }
        text.parse::<u64>().ok().filter(|id| *id > 0)
    };
    if let Some(rest) = text
        .strip_prefix("tvdb:")
        .or_else(|| text.strip_prefix("tvdb "))
    {
        return number(rest.trim_start()).map(TvdbShowRef::Id);
    }
    if !text.is_empty() && text.chars().all(|c| c.is_ascii_digit()) {
        return number(&text).map(TvdbShowRef::Id);
    }
    if !text.contains("thetvdb.com") {
        return None;
    }
    let address = if text.contains("://") {
        text.clone()
    } else {
        format!("https://{text}")
    };
    let url = reqwest::Url::parse(&address).ok()?;
    let host = url.host_str()?;
    if host != "thetvdb.com" && !host.ends_with(".thetvdb.com") {
        return None;
    }
    let segments: Vec<&str> = url
        .path_segments()
        .map(|parts| parts.filter(|part| !part.is_empty()).collect())
        .unwrap_or_default();
    match segments.as_slice() {
        ["dereferrer", "series", id, ..] => number(id).map(TvdbShowRef::Id),
        ["series", slug, ..] => {
            let valid = slug
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
            (valid && slug.bytes().any(|c| c.is_ascii_alphanumeric()))
                .then(|| TvdbShowRef::Slug(slug.to_string()))
        }
        [] | ["index.php"] => {
            // The old addresses: `?tab=series&id=81189`, or an episode's, which names its
            // series as `seriesid`. An id on a movie or person page is not a show.
            let param = |name: &str| -> Option<Option<String>> {
                let mut values = url
                    .query_pairs()
                    .filter(|(key, _)| key == name)
                    .map(|(_, value)| value.into_owned());
                let value = values.next();
                values
                    .all(|other| Some(&other) == value.as_ref())
                    .then_some(value)
            };
            let tab = param("tab")?;
            let series = param("seriesid")?;
            let id = param("id")?;
            let selected = match tab.as_deref() {
                Some("episode" | "season") => number(series.as_deref()?)?,
                None | Some("series") => {
                    let selected = number(series.as_deref().or(id.as_deref())?)?;
                    if id
                        .as_deref()
                        .is_some_and(|value| number(value) != Some(selected))
                    {
                        return None;
                    }
                    selected
                }
                _ => return None,
            };
            Some(TvdbShowRef::Id(selected))
        }
        _ => None,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TvdbEpisode {
    pub id: u64,
    pub season: u32,
    pub number: u32,
    /// The episode's number counted through the whole show, when TVDb gives one.
    pub absolute: Option<u32>,
    /// The English title when TVDb has one; empty when it has none.
    pub name: String,
    pub overview: String,
    /// `yyyy-mm-dd`, or empty.
    pub aired: String,
    pub runtime_minutes: Option<u32>,
}

/// A show offered by Fix Match.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TvdbCandidate {
    pub id: u64,
    pub name: String,
    pub year: String,
}

/// TVDb's envelope: `{"status": "success" | "failure", "data": …, "message": …, "links": …}`
/// (the message is not read; see [`interpret`]).
#[derive(Debug, Deserialize)]
struct Envelope<T> {
    status: Option<String>,
    data: Option<T>,
    links: Option<Links>,
}

#[derive(Debug, Default, Deserialize)]
struct Links {
    next: Option<String>,
    total_items: Option<usize>,
}

#[derive(Deserialize)]
struct LoginData {
    token: String,
}

/// The part of `/series/slug/{slug}` that is read.
#[derive(Debug, Deserialize)]
struct SlugRecord {
    id: u64,
    slug: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct SearchHit {
    tvdb_id: Option<String>,
    /// `series-81189`: the same number with its kind, read when `tvdb_id` is missing.
    id: Option<String>,
    name: Option<String>,
    year: Option<String>,
    #[serde(default, deserialize_with = "null_as_default")]
    aliases: Vec<String>,
    /// Titles by three-letter language code.
    #[serde(default, deserialize_with = "null_as_default")]
    translations: HashMap<String, String>,
}

impl SearchHit {
    fn names(&self) -> impl Iterator<Item = &str> {
        self.name
            .iter()
            .chain(self.translations.values())
            .chain(self.aliases.iter())
            .map(String::as_str)
            .filter(|name| !name.trim().is_empty())
    }

    /// Use either ID, requiring agreement when both are present.
    fn series_id(&self) -> Option<u64> {
        let parse = crate::Core::models::native_id;
        let numeric = match self.tvdb_id.as_deref().map(str::trim) {
            None | Some("") => None,
            Some(text) => Some(parse(text)?),
        };
        let typed = match self.id.as_deref().map(str::trim) {
            None | Some("") => return numeric,
            Some(text) if numeric.is_some() => parse(text.strip_prefix("series-").unwrap_or(text))?,
            Some(text) => parse(text.strip_prefix("series-")?)?,
        };
        numeric.is_none_or(|id| id == typed).then_some(typed)
    }
}

#[derive(Debug, Clone, Deserialize)]
struct RemoteId {
    id: Option<String>,
    #[serde(rename = "sourceName")]
    source_name: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
struct NamedRecord {
    name: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
struct Translation {
    language: Option<String>,
    name: Option<String>,
    overview: Option<String>,
    /// Another title the show is known by in that language, not its own.
    #[serde(rename = "isAlias")]
    is_alias: Option<bool>,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct Translations {
    #[serde(
        rename = "nameTranslations",
        default,
        deserialize_with = "null_as_default"
    )]
    names: Vec<Translation>,
    #[serde(
        rename = "overviewTranslations",
        default,
        deserialize_with = "null_as_default"
    )]
    overviews: Vec<Translation>,
}

#[derive(Debug, Clone, Deserialize)]
struct SeriesRecord {
    id: u64,
    name: Option<String>,
    year: Option<String>,
    #[serde(rename = "firstAired")]
    first_aired: Option<String>,
    #[serde(rename = "lastAired")]
    last_aired: Option<String>,
    status: Option<NamedRecord>,
    image: Option<String>,
    overview: Option<String>,
    #[serde(default, deserialize_with = "null_as_default")]
    genres: Vec<NamedRecord>,
    #[serde(rename = "remoteIds", default, deserialize_with = "null_as_default")]
    remote_ids: Vec<RemoteId>,
    #[serde(default)]
    translations: Option<Translations>,
}

#[derive(Debug, Clone, Deserialize)]
struct EpisodeRecord {
    id: u64,
    #[serde(rename = "seriesId")]
    series_id: Option<u64>,
    #[serde(rename = "seasonNumber")]
    season_number: Option<u32>,
    number: Option<u32>,
    #[serde(rename = "absoluteNumber", default)]
    absolute_number: Option<u32>,
    name: Option<String>,
    overview: Option<String>,
    aired: Option<String>,
    runtime: Option<u32>,
}

#[derive(Deserialize)]
struct EpisodeExternalIds {
    id: u64,
    #[serde(rename = "seriesId")]
    series_id: Option<u64>,
    #[serde(rename = "remoteIds", deserialize_with = "null_as_default")]
    remote_ids: Vec<RemoteId>,
}

/// A page of `/series/{id}/episodes/{order}/eng`. The specification puts the episodes inside
/// `series`; the episode-list endpoints answer with them next to it, so both are read.
#[derive(Debug, Default, Deserialize)]
struct EpisodesPage {
    #[serde(default)]
    series: Option<SeriesEpisodes>,
    #[serde(default)]
    episodes: Option<Vec<EpisodeRecord>>,
}

#[derive(Debug, Default, Deserialize)]
struct SeriesEpisodes {
    id: Option<u64>,
    #[serde(default)]
    episodes: Option<Vec<EpisodeRecord>>,
}

/// Reads `null` as the type's default (an empty list or map): TVDb sends `null` for some
/// empty lists, and one would otherwise make the whole record unreadable.
fn null_as_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Default + Deserialize<'de>,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

fn clean(value: Option<String>) -> String {
    value.map(|v| v.trim().to_string()).unwrap_or_default()
}

/// Lower-case letters and digits only, so "Marvel's Agents of S.H.I.E.L.D." matches
/// "Marvels Agents of SHIELD" and "The Office (US)" matches "The Office US".
fn normalized(title: &str) -> String {
    title
        .chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

/// TVDb's genre names, spelt the way IMDb spells them where the two differ, so a show sits
/// on the same genre shelf whichever service identified it. Names that are formats rather than
/// genres are dropped.
fn imdb_genre(name: &str) -> Option<String> {
    let name = name.trim();
    let mapped = match name.to_ascii_lowercase().as_str() {
        "" | "mini-series" | "miniseries" | "indie" | "podcast" => return None,
        "science fiction" | "science-fiction" | "sci-fi" => "Sci-Fi",
        "reality" | "reality-tv" | "reality tv" => "Reality-TV",
        "game show" | "game-show" => "Game-Show",
        "talk show" | "talk-show" => "Talk-Show",
        "suspense" => "Thriller",
        "children" | "kids" => "Family",
        "martial arts" => "Action",
        "anime" => "Animation",
        "sports" => "Sport",
        _ => name,
    };
    Some(mapped.to_string())
}

/// "2008", "2008–2013", or "2019–" for [`format_tv_series_years`], from the first and last air
/// dates and the status ("Continuing", "Ended", "Upcoming").
fn year_range(series: &SeriesRecord) -> String {
    // A date can be missing or a placeholder even when the year is given.
    // Keep an undated finale from creating a range such as "2018 - 0000".
    let year = |raw: &str| {
        raw.trim()
            .get(..4)?
            .parse::<u32>()
            .ok()
            .filter(|year| *year >= 1000)
    };
    let Some(first) = series
        .first_aired
        .as_deref()
        .and_then(year)
        .or_else(|| series.year.as_deref().and_then(year))
    else {
        return "Unknown".to_string();
    };
    let status = series
        .status
        .as_ref()
        .and_then(|s| s.name.as_deref())
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if status == "continuing" || status == "upcoming" {
        return format!("{first}\u{2013}");
    }
    match series
        .last_aired
        .as_deref()
        .and_then(year)
        .filter(|last| *last > first)
    {
        Some(last) => format!("{first}\u{2013}{last}"),
        None => first.to_string(),
    }
}

/// The English text among TVDb's translations, if any (an alias is not the show's title).
fn english(translations: &[Translation], text: impl Fn(&Translation) -> Option<&String>) -> String {
    translations
        .iter()
        .filter(|t| t.language.as_deref() == Some("eng") && t.is_alias != Some(true))
        .find_map(|t| text(t).map(|s| s.trim()).filter(|s| !s.is_empty()))
        .unwrap_or_default()
        .to_string()
}

/// Resolve TVDb artwork links. The provider may supply a full URL or
/// a path on its artwork host (`/banners/posters/81189-1.jpg`).
fn artwork_url(image: &str) -> String {
    if image.starts_with('/') {
        format!("https://artworks.thetvdb.com{image}")
    } else {
        image.to_string()
    }
}

fn imdb_id_of(remote_ids: &[RemoteId]) -> Result<Option<String>, TvdbError> {
    let mut found: Option<String> = None;
    for remote in remote_ids.iter().filter(|remote| {
        remote
            .source_name
            .as_deref()
            .is_some_and(|s| s.trim().eq_ignore_ascii_case("imdb"))
    }) {
        let id = remote
            .id
            .as_deref()
            .and_then(crate::Core::omdb::provider_imdb_id)
            .ok_or_else(|| TvdbError::InvalidRecord("invalid IMDb cross-reference".into()))?;
        if found.as_ref().is_some_and(|known| known != &id) {
            return Err(TvdbError::InvalidRecord(
                "conflicting IMDb cross-references".into(),
            ));
        }
        found = Some(id);
    }
    Ok(found)
}

fn series_from(record: SeriesRecord, episodes: Vec<EpisodeRecord>) -> TvdbSeries {
    let translations = record.translations.clone().unwrap_or_default();
    let english_name = english(&translations.names, |t| t.name.as_ref());
    let english_overview = english(&translations.overviews, |t| t.overview.as_ref());
    let mut episodes: Vec<TvdbEpisode> = episodes
        .into_iter()
        .filter_map(|e| {
            Some(TvdbEpisode {
                id: e.id,
                season: e.season_number?,
                number: e.number?,
                absolute: e.absolute_number.filter(|n| *n > 0),
                name: e.name.unwrap_or_default(),
                overview: e.overview.unwrap_or_default(),
                aired: e.aired.unwrap_or_default(),
                runtime_minutes: e.runtime.filter(|m| *m > 0),
            })
        })
        .collect();
    // Reuse the downloaded strings when possible. Only padded fields need
    // a replacement, and no second copy of the full series is required.
    crate::Core::parallel::for_each_mut(&mut episodes, 256, |episode| {
        for field in [&mut episode.name, &mut episode.overview, &mut episode.aired] {
            let trimmed = field.trim();
            if trimmed.len() != field.len() {
                *field = trimmed.to_owned();
            }
        }
    });
    crate::Core::parallel::sort_by(&mut episodes, |a, b| {
        (a.season, a.number).cmp(&(b.season, b.number))
    });
    let seasons = episodes
        .chunk_by(|a, b| a.season == b.season)
        .filter(|season| season[0].season > 0)
        .count();
    let year_display = format_tv_series_years(&year_range(&record), Some(seasons as u32));
    let mut genres: Vec<String> = Vec::new();
    for genre in record.genres.iter().filter_map(|g| g.name.as_deref()) {
        if let Some(name) = imdb_genre(genre)
            && !genres.iter().any(|g| g.eq_ignore_ascii_case(&name))
        {
            genres.push(name);
        }
    }
    TvdbSeries {
        id: record.id,
        name: if english_name.is_empty() {
            clean(record.name)
        } else {
            english_name
        },
        year_display,
        // A conflicting optional link cannot establish the identity of a different provider.
        imdb_id: imdb_id_of(&record.remote_ids)
            .ok()
            .flatten()
            .unwrap_or_default(),
        poster_url: artwork_url(&clean(record.image)),
        genres,
        overview: if english_overview.is_empty() {
            clean(record.overview)
        } else {
            english_overview
        },
        episodes: AiredEpisodes {
            rows: episodes,
            overall: OnceLock::new(),
        },
    }
}

/// The show among search hits that the file names: an exact title (its English title, any
/// translation, or an alias), preferring the requested year.
fn best_hit(hits: &[SearchHit], title: &str, year: Option<&str>) -> Option<u64> {
    let wanted = normalized(title);
    if wanted.is_empty() {
        return None;
    }
    // A punctuation-insensitive match is useful for initials, but it can also
    // merge distinct titles like "Now Here" and "Nowhere". Keep word boundaries
    // as a tie-breaker within a year, preserving result order on equal matches.
    let literal = title.trim().to_lowercase();
    hits.iter()
        .filter_map(|hit| {
            let id = hit.series_id()?;
            let literal_match = hit
                .names()
                .any(|name| name.trim().to_lowercase() == literal);
            if !literal_match && !hit.names().any(|name| normalized(name) == wanted) {
                return None;
            }
            let in_year =
                year.is_some_and(|y| hit.year.as_deref().map(str::trim) == Some(y.trim()));
            Some(((!in_year, !literal_match), id))
        })
        .min_by_key(|(rank, _)| *rank)
        .map(|(_, id)| id)
}

/// Describes a transport error without echoing anything from the request (shown after
/// "TVDb: ").
fn describe_transport_error(err: &reqwest::Error) -> String {
    if err.is_timeout() {
        "no answer in time".to_string()
    } else if err.is_connect() {
        "could not connect (check the internet connection)".to_string()
    } else {
        "network error".to_string()
    }
}

/// The key or PIN was not accepted.
fn refused() -> TvdbError {
    TvdbError::Fatal("the API key or PIN was refused; check them in Settings".to_string())
}

/// The body of the login request. TVDb reads it only as JSON (an AXON body is refused as
/// unreadable), so its two fields are written out here, quoted and escaped as JSON strings: the
/// one thing the app writes that is not AXON, written without a JSON library.
fn login_body(credentials: &TvdbCredentials) -> String {
    let mut body = format!("{{\"apikey\":{}", json_string(&credentials.api_key));
    if !credentials.pin.is_empty() {
        body.push_str(",\"pin\":");
        body.push_str(&json_string(&credentials.pin));
    }
    body.push('}');
    body
}

/// `text` as a JSON string: in quotes, with quotes, backslashes and control characters escaped.
fn json_string(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if u32::from(c) < 0x20 => out.push_str(&format!("\\u{:04x}", u32::from(c))),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Turns an HTTP status and body into a typed result. 401 is handled by the caller (a fresh
/// token is tried first).
fn interpret<T: DeserializeOwned>(status: u16, body: &str) -> Result<(T, Links), TvdbError> {
    match status {
        200..=299 => {}
        404 => return Err(TvdbError::NotFound("no such record".to_string())),
        400 => {
            return Err(TvdbError::Transient(
                "the request was refused as invalid".to_string(),
            ));
        }
        401 | 403 => return Err(refused()),
        429 => return Err(TvdbError::Transient("too many requests".to_string())),
        _ => return Err(TvdbError::Transient(format!("HTTP {status}"))),
    }
    let envelope = replies::read::<Envelope<T>>(body)
        .map_err(|_| TvdbError::Transient("unexpected response".to_string()))?;
    if envelope.status.as_deref() != Some("success") {
        // TVDb's own message is not passed on: it could repeat what was sent.
        return Err(TvdbError::Transient("the request failed".to_string()));
    }
    let links = envelope.links.unwrap_or_default();
    match envelope.data {
        Some(data) => Ok((data, links)),
        None => Err(TvdbError::Transient(
            "response is missing its data".to_string(),
        )),
    }
}

#[derive(Default)]
struct EpisodeProgress {
    next: u32,
    total: Option<usize>,
    episodes: Vec<EpisodeRecord>,
    ids: HashSet<u64>,
    positions: HashSet<(u32, u32)>,
}

/// Resilient TVDb client: one login per client, retries with backoff on transient failures,
/// and requests that honour a cancel flag while in flight.
pub struct TvdbClient {
    http: Option<reqwest::blocking::Client>,
    rate_limit: replies::RateLimit,
    credentials: TvdbCredentials,
    cancel: Option<Arc<AtomicBool>>,
    endpoint: String,
    token: Option<String>,
    pending_episodes: HashMap<(u64, &'static str), EpisodeProgress>,
    episode_imdb_ids: HashMap<(Option<u64>, u64), Option<String>>,
    /// One pasted series address must resolve to the same show throughout Fix Match.
    by_slug: HashMap<String, u64>,
    /// Shows found by (normalised title, year), misses included.
    by_title: HashMap<(String, Option<String>), Option<Arc<TvdbSeries>>>,
    /// Shows by TVDb ID, misses included.
    by_id: HashMap<u64, Option<Arc<TvdbSeries>>>,
}

enum Method<'a> {
    Get(&'a [(&'a str, &'a str)]),
    Login,
}

impl TvdbClient {
    pub fn new(credentials: TvdbCredentials, cancel: Option<Arc<AtomicBool>>) -> Self {
        Self::with_endpoint(credentials, cancel, TVDB_ENDPOINT.to_string(), false)
    }

    /// `direct` bypasses system proxies (used by tests talking to a local server).
    pub(crate) fn with_endpoint(
        credentials: TvdbCredentials,
        cancel: Option<Arc<AtomicBool>>,
        endpoint: String,
        direct: bool,
    ) -> Self {
        let http = replies::metadata_client(REQUEST_TIMEOUT, CONNECT_TIMEOUT, direct);
        let rate_limit = if endpoint.trim_end_matches('/') == TVDB_ENDPOINT.trim_end_matches('/') {
            RATE_LIMIT.clone()
        } else {
            replies::RateLimit::default()
        };
        Self {
            rate_limit,
            http,
            credentials,
            cancel,
            endpoint: endpoint.trim_end_matches('/').to_string(),
            token: None,
            pending_episodes: HashMap::new(),
            episode_imdb_ids: HashMap::new(),
            by_slug: HashMap::new(),
            by_title: HashMap::new(),
            by_id: HashMap::new(),
        }
    }

    pub fn has_credentials(&self) -> bool {
        self.credentials.is_set()
    }

    fn is_cancelled(&self) -> bool {
        self.cancel
            .as_ref()
            .is_some_and(|flag| flag.load(Ordering::Relaxed))
    }

    fn sleep_cancellable(&self, total: Duration) -> Result<(), TvdbError> {
        let deadline = Instant::now() + total;
        while Instant::now() < deadline {
            if self.is_cancelled() {
                return Err(TvdbError::Cancelled);
            }
            thread::sleep(CANCEL_POLL.min(deadline.saturating_duration_since(Instant::now())));
        }
        Ok(())
    }

    /// Sends one request on a helper thread and waits for it while polling the cancel flag, so
    /// a cancelled scan returns within ~50 ms. An abandoned request finishes (or times out) in
    /// the background and is discarded.
    fn send_once(&self, path: &str, method: &Method) -> Result<(u16, String), TvdbError> {
        if self.is_cancelled() {
            return Err(TvdbError::Cancelled);
        }
        let mut url = reqwest::Url::parse(&format!("{}{path}", self.endpoint))
            .map_err(|_| TvdbError::Transient("could not build the request".to_string()))?;
        let http = self.http.as_ref().ok_or_else(|| {
            TvdbError::Transient("could not initialise the protected HTTP client".to_string())
        })?;
        let rate_limit = self.rate_limit.clone();
        let request = match method {
            Method::Get(params) => {
                if !params.is_empty() {
                    url.query_pairs_mut().extend_pairs(params.iter());
                }
                let mut request = http.get(url);
                if let Some(token) = &self.token {
                    request = request.bearer_auth(token);
                }
                request
            }
            Method::Login => http
                .post(url)
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .body(login_body(&self.credentials)),
        };
        let (tx, rx) = mpsc::channel();
        thread::Builder::new()
            .spawn(move || {
                let result = request
                    .header(reqwest::header::ACCEPT, "application/json")
                    .send()
                    .map_err(|err| describe_transport_error(&err))
                    .and_then(|response| replies::response_body(response, &rate_limit));
                let _ = tx.send(result);
            })
            .map_err(|_| TvdbError::Transient("Could not start the TVDb request".into()))?;
        loop {
            if self.is_cancelled() {
                return Err(TvdbError::Cancelled);
            }
            match rx.recv_timeout(CANCEL_POLL) {
                Ok(Ok(pair)) => return Ok(pair),
                Ok(Err(err)) => return Err(TvdbError::Transient(err)),
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(TvdbError::Transient(
                        "the request ended unexpectedly".to_string(),
                    ));
                }
            }
        }
    }

    /// Sends with exponential backoff on transient failures.
    fn send<T: DeserializeOwned>(
        &self,
        path: &str,
        method: &Method,
    ) -> Result<(T, Links), TvdbError> {
        let mut delay = FIRST_RETRY_DELAY;
        let mut attempt = 1;
        loop {
            self.rate_limit.wait(
                |delay| self.sleep_cancellable(delay),
                || TvdbError::Transient("TVDb requested a cooldown; retry later".into()),
            )?;
            let outcome = self.send_once(path, method).and_then(|(status, body)| {
                if matches!(method, Method::Login) && status == 400 {
                    return Err(refused());
                }
                interpret::<T>(status, &body)
            });
            match outcome {
                Err(TvdbError::Transient(_)) if attempt < MAX_ATTEMPTS => {
                    self.sleep_cancellable(delay)?;
                    delay *= 2;
                    attempt += 1;
                }
                other => return other,
            }
        }
    }

    fn login(&mut self) -> Result<(), TvdbError> {
        if !self.credentials.is_set() {
            return Err(TvdbError::Fatal(
                "no API key; add one in Settings".to_string(),
            ));
        }
        let data = match self.send::<LoginData>("/login", &Method::Login) {
            Ok((data, _)) => data,
            // The login address exists, so "invalid" or "not found" from it is a refusal too;
            // read as "no such show", it would mark every episode unmatched.
            Err(TvdbError::NotFound(_)) => return Err(refused()),
            Err(err) => return Err(err),
        };
        if data.token.trim().is_empty() {
            return Err(TvdbError::Transient("the login gave no token".to_string()));
        }
        self.token = Some(data.token);
        Ok(())
    }

    /// GET with the bearer token, logging in first if needed. A refused token (expired, or
    /// revoked) is replaced once before the key or PIN is blamed.
    fn get<T: DeserializeOwned>(
        &mut self,
        path: &str,
        params: &[(&str, &str)],
    ) -> Result<(T, Links), TvdbError> {
        if self.token.is_none() {
            self.login()?;
        }
        match self.send::<T>(path, &Method::Get(params)) {
            Err(TvdbError::Fatal(_)) => {
                self.token = None;
                self.login()?;
                self.send::<T>(path, &Method::Get(params))
            }
            other => other,
        }
    }

    fn search_page(
        &mut self,
        query: &str,
        year: Option<&str>,
    ) -> Result<Vec<SearchHit>, TvdbError> {
        let mut params = vec![
            ("query", query),
            ("type", "series"),
            ("limit", SEARCH_LIMIT),
        ];
        if let Some(year) = year {
            params.push(("year", year));
        }
        match self.get::<Vec<SearchHit>>("/search", &params) {
            Ok((hits, _)) => Ok(hits),
            Err(TvdbError::NotFound(_)) => Ok(Vec::new()),
            Err(err) => Err(err),
        }
    }

    // An invalid result could be the best match. Automatic scans must retry
    // instead of choosing another show or caching a miss from a partial page.
    fn search(&mut self, query: &str, year: Option<&str>) -> Result<Vec<SearchHit>, TvdbError> {
        let hits = self.search_page(query, year)?;
        if hits
            .iter()
            .any(|hit| hit.series_id().is_none() || hit.names().next().is_none())
        {
            return Err(TvdbError::InvalidRecord(
                "invalid series identity in search results".into(),
            ));
        }
        Ok(hits)
    }

    /// The show called `title` (from the year asked for, when the file names one), with all of
    /// its episodes. `Ok(None)` when TVDb has no such show.
    pub fn find_series(
        &mut self,
        title: &str,
        year: Option<&str>,
    ) -> Result<Option<Arc<TvdbSeries>>, TvdbError> {
        let cache_key = (title.trim().to_lowercase(), year.map(str::to_string));
        if let Some(cached) = self.by_title.get(&cache_key) {
            return Ok(cached.clone());
        }
        if title.trim().is_empty() {
            return Ok(None);
        }
        let mut hits = self.search(title.trim(), year)?;
        if let Some(year) = year {
            let exact_year = hits.iter().any(|hit| {
                hit.year.as_deref() == Some(year)
                    && best_hit(std::slice::from_ref(hit), title, Some(year)).is_some()
            });
            if !exact_year {
                hits.extend(self.search(title.trim(), None)?);
            }
        }
        let found = match best_hit(&hits, title, year) {
            Some(id) => Some(self.series(id)?.ok_or_else(|| {
                // A search hit contradicts a missing detail page. Retry the
                // ID as well as the title on the next matching file.
                self.by_id.remove(&id);
                TvdbError::InvalidRecord("series search result is missing its details".into())
            })?),
            None => None,
        };
        self.by_title.insert(cache_key, found.clone());
        Ok(found)
    }

    /// The show with TVDb ID `id`, with all of its episodes. `Ok(None)` when there is none.
    pub fn series(&mut self, id: u64) -> Result<Option<Arc<TvdbSeries>>, TvdbError> {
        if let Some(cached) = self.by_id.get(&id) {
            return Ok(cached.clone());
        }
        let path = format!("/series/{id}/extended");
        let record =
            match self.get::<SeriesRecord>(&path, &[("meta", "translations"), ("short", "true")]) {
                Ok((record, _)) if record.id == id && id != 0 => record,
                Ok(_) => {
                    return Err(TvdbError::InvalidRecord(
                        "series response has an unexpected ID".into(),
                    ));
                }
                Err(TvdbError::NotFound(_)) => {
                    self.by_id.insert(id, None);
                    return Ok(None);
                }
                Err(err) => return Err(err),
            };
        let episodes = self.episodes(id)?;
        let series = Arc::new(series_from(record, episodes));
        if series.name.is_empty() {
            return Err(TvdbError::InvalidRecord(
                "series response is missing its title".into(),
            ));
        }
        self.by_id.insert(id, Some(series.clone()));
        Ok(Some(series))
    }

    /// What the show with TVDb ID `id` is about: its overview, in English when TVDb has one (as
    /// [`TvdbSeries::overview`]), asked for alone, without its episodes. `Ok(None)` when TVDb has
    /// no such show; empty when it has no overview.
    pub fn overview(&mut self, id: u64) -> Result<Option<String>, TvdbError> {
        if let Some(cached) = self.by_id.get(&id) {
            return Ok(cached.as_ref().map(|series| series.overview.clone()));
        }
        let path = format!("/series/{id}/extended");
        match self.get::<SeriesRecord>(&path, &[("meta", "translations"), ("short", "true")]) {
            Ok((record, _)) if record.id == id && id != 0 => {
                Ok(Some(series_from(record, Vec::new()).overview))
            }
            Ok(_) => Err(TvdbError::InvalidRecord(
                "series response has an unexpected ID".into(),
            )),
            Err(TvdbError::NotFound(_)) => Ok(None),
            Err(err) => Err(err),
        }
    }

    /// The show whose page address ends in `slug` (`breaking-bad`), with all of its episodes.
    /// `Ok(None)` when there is none.
    pub fn series_by_slug(&mut self, slug: &str) -> Result<Option<Arc<TvdbSeries>>, TvdbError> {
        if slug.is_empty()
            || !slug
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        {
            return Ok(None);
        }
        if let Some(&id) = self.by_slug.get(slug) {
            return self.series(id);
        }
        match self.get::<SlugRecord>(&format!("/series/slug/{slug}"), &[]) {
            Ok((record, _)) => {
                if record.id == 0
                    || record
                        .slug
                        .as_deref()
                        .is_some_and(|value| !value.trim().eq_ignore_ascii_case(slug))
                {
                    return Err(TvdbError::InvalidRecord(
                        "TVDb returned a different series address".into(),
                    ));
                }
                self.by_slug.insert(slug.to_owned(), record.id);
                self.series(record.id)
            }
            Err(TvdbError::NotFound(_)) => Ok(None),
            Err(err) => Err(err),
        }
    }

    /// The IMDb ID attached to this exact TVDb episode, independent of season numbering.
    pub fn episode_imdb_id(
        &mut self,
        series: Option<u64>,
        episode: u64,
    ) -> Result<Option<String>, TvdbError> {
        let key = (series, episode);
        if let Some(cached) = self.episode_imdb_ids.get(&key) {
            return Ok(cached.clone());
        }
        let path = format!("/episodes/{episode}/extended");
        let id = match self.get::<EpisodeExternalIds>(&path, &[]) {
            Ok((record, _))
                if record.id == episode
                    && episode != 0
                    && record
                        .series_id
                        .is_none_or(|id| id != 0 && series.is_none_or(|show| show == id)) =>
            {
                imdb_id_of(&record.remote_ids)?
            }
            Ok(_) => {
                return Err(TvdbError::InvalidRecord(
                    "TVDb returned a different episode".into(),
                ));
            }
            Err(TvdbError::NotFound(_)) => None,
            Err(err) => return Err(err),
        };
        self.episode_imdb_ids.insert(key, id.clone());
        Ok(id)
    }

    /// Every episode of a show, with English titles where there are any: in aired order, which is
    /// how release files are numbered, or in the show's default order when TVDb has no aired
    /// order for it.
    fn episodes(&mut self, id: u64) -> Result<Vec<EpisodeRecord>, TvdbError> {
        let aired = self.episodes_in(id, "official")?;
        if !aired.is_empty() {
            return Ok(aired);
        }
        self.episodes_in(id, "default")
    }

    /// Every episode of a show in one of TVDb's orders (`official` is the aired order).
    fn episodes_in(
        &mut self,
        id: u64,
        order: &'static str,
    ) -> Result<Vec<EpisodeRecord>, TvdbError> {
        let path = format!("/series/{id}/episodes/{order}/eng");
        let key = (id, order);
        let mut progress = self.pending_episodes.remove(&key).unwrap_or_default();
        for _ in 0..MAX_EPISODE_PAGES {
            let page_text = progress.next.to_string();
            let result = self.get::<EpisodesPage>(&path, &[("page", &page_text)]);
            let (data, links) = match result {
                Ok(found) => found,
                Err(TvdbError::NotFound(_)) if progress.next == 0 => return Ok(Vec::new()),
                Err(err) => {
                    if progress.next > 0 {
                        self.pending_episodes.insert(key, progress);
                    }
                    return Err(match err {
                        TvdbError::NotFound(_) => {
                            TvdbError::InvalidRecord("a later episode page is missing".into())
                        }
                        other => other,
                    });
                }
            };
            if data
                .series
                .as_ref()
                .and_then(|series| series.id)
                .is_some_and(|parent| parent != id)
            {
                return Err(TvdbError::InvalidRecord(
                    "episode page belongs to a different series".into(),
                ));
            }
            if let Some(total) = links.total_items {
                if progress.total.is_some_and(|previous| previous != total) {
                    return Err(TvdbError::InvalidRecord(
                        "episode total changed during pagination".into(),
                    ));
                }
                progress.total = Some(total);
            }
            let batch = data
                .episodes
                .or_else(|| data.series.and_then(|s| s.episodes));
            let has_next = links
                .next
                .as_deref()
                .is_some_and(|next| !next.trim().is_empty());
            let Some(batch) = batch.filter(|batch| !batch.is_empty() || !has_next) else {
                self.pending_episodes.insert(key, progress);
                return Err(TvdbError::InvalidRecord("incomplete episode page".into()));
            };
            if batch.len() > MAX_SERIES_EPISODES.saturating_sub(progress.episodes.len()) {
                return Err(TvdbError::InvalidRecord(
                    "episode list exceeds the size limit".into(),
                ));
            }
            // Check across page boundaries too. Duplicates would shift absolute numbering
            // or leave two different episodes competing for one season/episode position.
            for episode in &batch {
                if episode.id == 0
                    || episode.series_id.is_some_and(|parent| parent != id)
                    || !progress.ids.insert(episode.id)
                    || episode
                        .season_number
                        .zip(episode.number)
                        .is_some_and(|position| !progress.positions.insert(position))
                {
                    return Err(TvdbError::InvalidRecord("inconsistent episode list".into()));
                }
            }
            progress.episodes.extend(batch);
            if !has_next {
                if progress
                    .total
                    .is_some_and(|total| progress.episodes.len() != total)
                {
                    return Err(TvdbError::InvalidRecord(
                        "episode count disagrees with the listing".into(),
                    ));
                }
                return Ok(progress.episodes);
            }
            progress.next += 1;
        }
        self.pending_episodes.insert(key, progress);
        Err(TvdbError::Transient(
            "more episode pages remain; retry to continue".into(),
        ))
    }

    /// Shows matching `query` for Fix Match, best first.
    pub fn search_candidates(
        &mut self,
        query: &str,
        year: Option<&str>,
    ) -> Result<Vec<TvdbCandidate>, TvdbError> {
        let query = query.trim();
        if query.is_empty() {
            return Ok(Vec::new());
        }
        let year = year.map(str::trim).filter(|y| !y.is_empty());
        // Fix Match lets the user choose. Retain each valid option in provider
        // order, but distinguish an unusable page from a genuine empty result.
        let hits = self.search_page(query, year)?;
        let had_hits = !hits.is_empty();
        let mut seen = HashSet::new();
        let candidates: Vec<_> = hits
            .into_iter()
            .filter_map(|hit| {
                let id = hit.series_id()?;
                let name = hit
                    .translations
                    .get("eng")
                    .into_iter()
                    .chain(hit.name.as_ref())
                    .find(|name| !crate::Core::scores::missing(name))?;
                seen.insert(id).then(|| TvdbCandidate {
                    id,
                    name: name.trim().to_string(),
                    year: clean(hit.year),
                })
            })
            .collect();
        if had_hits && candidates.is_empty() {
            return Err(TvdbError::InvalidRecord(
                "no usable series in search results".into(),
            ));
        }
        Ok(candidates)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn signed_search_ids_cannot_select_a_show() {
        for id in ["+123", "series-+123"] {
            let hit = SearchHit {
                tvdb_id: Some("+123".into()),
                id: Some(id.into()),
                ..Default::default()
            };
            assert_eq!(hit.series_id(), None);
        }
    }

    #[test]
    fn padded_years_distinguish_remakes() {
        let hits = ["1980", " 2010 "].map(|year| SearchHit {
            tvdb_id: Some(year.trim().to_string()),
            name: Some("Meadow".into()),
            year: Some(year.into()),
            ..Default::default()
        });
        assert_eq!(best_hit(&hits, "Meadow", Some("2010")), Some(2010));
    }

    #[test]
    fn fix_match_keeps_distinct_series_in_provider_order() {
        let (endpoint,_server)=serve(vec![("POST","/v4/login",200,LOGIN.to_string()),("GET","/v4/search",200,r#"{"status":"success","data":[{"tvdb_id":"2","name":"Meadow"},{"id":"series-2","name":"Meadow"},{"tvdb_id":"1","name":"Meadow"}]}"#.to_string())]);
        let found = client(endpoint).search_candidates("Meadow", None).unwrap();
        assert_eq!(found.iter().map(|f| f.id).collect::<Vec<_>>(), [2, 1]);
    }

    #[test]
    fn missing_translation_keeps_series_name() {
        let (endpoint,_server)=serve(vec![("POST","/v4/login",200,LOGIN.to_string()),("GET","/v4/search",200,r#"{"status":"success","data":[{"tvdb_id":"2","name":"Meadow","translations":{"eng":"N/A"}}]}"#.to_string())]);
        let found = client(endpoint).search_candidates("Meadow", None).unwrap();
        assert_eq!(found[0].name, "Meadow");
    }

    #[test]
    fn invalid_series_slugs_do_not_reach_lookup() {
        for slug in ["---", "-", "--"] {
            assert!(parse_tvdb_show(&format!("https://thetvdb.com/series/{slug}")).is_none());
        }
    }

    use super::*;
    use crate::Core::test_server::serve;
    use std::net::TcpListener;

    fn client(base: String) -> TvdbClient {
        TvdbClient::with_endpoint(
            TvdbCredentials::new("project-key", "1234"),
            None,
            format!("{base}/v4"),
            true,
        )
    }

    const LOGIN: &str = r#"{"status":"success","data":{"token":"tok-1"}}"#;

    fn search_body() -> String {
        r#"{"status":"success","data":[
            {"tvdb_id":"999","name":"Breaking Bad: Behind the Scenes","year":"2009","translations":{}},
            {"tvdb_id":"81189","name":"Breaking Bad","year":"2008","aliases":["BB"],
             "translations":{"eng":"Breaking Bad","deu":"Breaking Bad"}}
        ],"links":{"next":null}}"#
            .to_string()
    }

    fn series_body() -> String {
        r#"{"status":"success","data":{
            "id":81189,"name":"Breaking Bad","year":"2008","firstAired":"2008-01-20",
            "lastAired":"2013-09-29","status":{"id":2,"name":"Ended"},
            "image":"https://artworks.thetvdb.com/banners/posters/81189-10.jpg",
            "overview":"A chemistry teacher...","originalLanguage":"eng",
            "genres":[{"id":1,"name":"Drama"},{"id":2,"name":"Crime"},{"id":3,"name":"Suspense"},{"id":4,"name":"Mini-Series"}],
            "remoteIds":[{"id":"81189","type":0,"sourceName":"TheTVDB"},{"id":"tt0903747","type":2,"sourceName":"IMDB"}],
            "translations":{"nameTranslations":[{"language":"eng","name":"BB","isAlias":true},
                                                {"language":"eng","name":"Breaking Bad","isPrimary":true}],
                            "overviewTranslations":[{"language":"eng","overview":"A high school chemistry teacher..."}]}
        }}"#
            .to_string()
    }

    fn episodes_body(page_episodes: &str, next: &str) -> String {
        format!(
            r#"{{"status":"success","data":{{"series":{{"id":81189,"name":"Breaking Bad"}},"episodes":[{page_episodes}]}},"links":{{"next":{next}}}}}"#
        )
    }

    const SEASON_ONE: &str = r#"
        {"id":349232,"seasonNumber":1,"number":1,"name":"Pilot","overview":"Walter White...","aired":"2008-01-20","runtime":58},
        {"id":349235,"seasonNumber":1,"number":2,"name":"Cat's in the Bag...","aired":"2008-01-27","runtime":48}"#;
    const LATER: &str = r#"
        {"id":438913,"seasonNumber":2,"number":1,"name":"Seven Thirty-Seven","aired":"2009-03-08","runtime":47},
        {"id":1000,"seasonNumber":0,"number":1,"name":"Good Cop / Bad Cop","aired":"2009-02-17","runtime":null},
        {"id":1001,"seasonNumber":null,"number":3,"name":"Unplaced"}"#;

    #[test]
    fn a_show_is_found_with_all_of_its_episodes() {
        let (endpoint, seen) = serve(vec![
            ("POST", "/v4/login", 200, LOGIN.to_string()),
            ("GET", "/v4/search", 200, search_body()),
            ("GET", "/v4/series/81189/extended", 200, series_body()),
            (
                "GET",
                "/v4/series/81189/episodes/official/eng?page=0",
                200,
                episodes_body(
                    SEASON_ONE,
                    r#""https://api4.thetvdb.com/v4/series/81189/episodes/official/eng?page=1""#,
                ),
            ),
            (
                "GET",
                "/v4/series/81189/episodes/official/eng?page=1",
                200,
                episodes_body(LATER, "null"),
            ),
        ]);
        let mut tvdb = client(endpoint);
        let series = tvdb
            .find_series("Breaking Bad", None)
            .unwrap()
            .expect("found");
        assert_eq!(series.id, 81189);
        assert_eq!(series.name, "Breaking Bad");
        assert_eq!(series.year_display, "2008 - 2013");
        assert_eq!(series.imdb_id, "tt0903747");
        assert_eq!(
            series.poster_url,
            "https://artworks.thetvdb.com/banners/posters/81189-10.jpg"
        );
        // Suspense is IMDb's Thriller; Mini-Series is a format, not a genre.
        assert_eq!(series.genres, ["Drama", "Crime", "Thriller"]);
        assert_eq!(series.overview, "A high school chemistry teacher...");
        // Both pages, in order, specials (season 0) first; the episode without a season is left out.
        let order: Vec<(u32, u32)> = series
            .episodes
            .rows
            .iter()
            .map(|e| (e.season, e.number))
            .collect();
        assert_eq!(order, [(0, 1), (1, 1), (1, 2), (2, 1)]);
        let pilot = series.episode(1, 1).expect("pilot");
        assert_eq!(pilot.name, "Pilot");
        assert_eq!(pilot.runtime_minutes, Some(58));
        assert_eq!(series.episode(0, 1).unwrap().runtime_minutes, None);
        assert!(series.episode(3, 1).is_none());

        // A second episode of the same show costs nothing.
        let again = tvdb.find_series("breaking bad", None).unwrap().unwrap();
        assert!(Arc::ptr_eq(&series, &again));

        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 5);
        let login = &seen[0];
        assert_eq!(login.method, "POST");
        assert_eq!(login.body, r#"{"apikey":"project-key","pin":"1234"}"#);
        for request in &seen[1..] {
            assert_eq!(request.authorization, "Bearer tok-1");
            // Neither the key nor the PIN ever goes into a URL.
            assert!(!request.target.contains("project-key") && !request.target.contains("1234"));
        }
        assert!(
            seen[1].target.contains("query=Breaking+Bad") && seen[1].target.contains("type=series")
        );
        assert!(seen[2].target.contains("meta=translations"));
    }

    #[test]
    fn missing_success_data_is_a_service_failure() {
        let missing = r#"{"status":"success"}"#;
        assert!(matches!(
            interpret::<Vec<SearchHit>>(200, missing),
            Err(TvdbError::Transient(_))
        ));
        let empty = r#"{"status":"success","data":[]}"#;
        assert!(
            interpret::<Vec<SearchHit>>(200, empty)
                .unwrap()
                .0
                .is_empty()
        );
    }

    #[test]
    fn a_show_without_an_aired_order_uses_its_default_order() {
        let (endpoint, seen) = serve(vec![
            ("POST", "/v4/login", 200, LOGIN.to_string()),
            ("GET", "/v4/series/81189/extended", 200, series_body()),
            (
                "GET",
                "/v4/series/81189/episodes/official/eng",
                200,
                episodes_body("", "null"),
            ),
            (
                "GET",
                "/v4/series/81189/episodes/default/eng",
                200,
                episodes_body(SEASON_ONE, "null"),
            ),
        ]);
        let mut tvdb = client(endpoint);
        let series = tvdb.series(81189).unwrap().expect("found");
        assert_eq!(series.episodes.rows.len(), 2);
        assert_eq!(series.episode(1, 2).unwrap().name, "Cat's in the Bag...");
        assert_eq!(seen.lock().unwrap().len(), 4);
    }

    #[test]
    fn a_tvdb_hit_with_missing_details_is_retryable_by_title_and_id() {
        let (base, seen) = serve(vec![
            ("POST", "/v4/login", 200, LOGIN.into()),
            ("GET", "/v4/search", 200, search_body()),
            ("GET", "/v4/series/81189/extended", 404, "{}".into()),
            ("GET", "/v4/search", 200, search_body()),
            ("GET", "/v4/series/81189/extended", 200, series_body()),
            (
                "GET",
                "/v4/series/81189/episodes/official/eng",
                200,
                episodes_body(SEASON_ONE, "null"),
            ),
        ]);
        let mut tvdb = client(base);
        assert!(matches!(
            tvdb.find_series("Breaking Bad", None),
            Err(TvdbError::InvalidRecord(_))
        ));
        let series = tvdb.find_series("Breaking Bad", None).unwrap().unwrap();
        assert_eq!(series.episode(1, 1).unwrap().name, "Pilot");
        assert_eq!(seen.lock().unwrap().len(), 6);
    }

    #[test]
    fn a_year_that_finds_nothing_is_dropped_and_a_missing_show_is_remembered() {
        let empty = r#"{"status":"success","data":[]}"#.to_string();
        let (endpoint, seen) = serve(vec![
            ("POST", "/v4/login", 200, LOGIN.to_string()),
            ("GET", "/v4/search", 200, empty.clone()),
            ("GET", "/v4/search", 200, empty),
        ]);
        let mut tvdb = client(endpoint);
        assert_eq!(
            tvdb.find_series("No Such Show", Some("2001")).unwrap(),
            None
        );
        assert_eq!(
            tvdb.find_series("no such show", Some("2001")).unwrap(),
            None
        );
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 3, "the miss is cached: {seen:?}");
        assert!(seen[1].target.contains("year=2001"));
        assert!(!seen[2].target.contains("year="));
    }

    #[test]
    fn a_refused_key_is_fatal_and_never_echoed() {
        let (endpoint, _server) = serve(vec![(
            "POST",
            "/v4/login",
            401,
            r#"{"status":"failure","message":"InvalidAPIKey project-key","data":null}"#.to_string(),
        )]);
        let mut tvdb = client(endpoint);
        let err = tvdb.find_series("Breaking Bad", None).unwrap_err();
        assert!(matches!(err, TvdbError::Fatal(_)), "{err:?}");
        let text = err.to_string();
        assert!(
            !text.contains("project-key") && !text.contains("1234"),
            "{text}"
        );

        let mut keyless = TvdbClient::new(TvdbCredentials::default(), None);
        assert!(matches!(
            keyless.find_series("Breaking Bad", None),
            Err(TvdbError::Fatal(_))
        ));

        // A login answered "invalid" is a refusal too, not a show TVDb lacks.
        for status in [400, 404] {
            let (endpoint, seen) = serve(vec![(
                "POST",
                "/v4/login",
                status,
                r#"{"status":"failure","message":"project-key","data":null}"#.to_string(),
            )]);
            let mut tvdb = client(endpoint);
            let err = tvdb.find_series("Breaking Bad", None).unwrap_err();
            assert!(matches!(err, TvdbError::Fatal(_)), "{status}: {err:?}");
            assert!(matches!(tvdb.series(81189), Err(TvdbError::Fatal(_))));
            assert_eq!(seen.lock().unwrap().len(), 2, "no search was made");
        }

        // TVDb's own failure messages are not repeated: they could echo what was sent.
        let failure = r#"{"status":"failure","message":"bad key project-key, PIN 1234"}"#;
        let (endpoint, _server) = serve(vec![
            ("POST", "/v4/login", 200, LOGIN.to_string()),
            ("GET", "/v4/search", 200, failure.to_string()),
            ("GET", "/v4/search", 200, failure.to_string()),
            ("GET", "/v4/search", 200, failure.to_string()),
        ]);
        let text = client(endpoint)
            .find_series("Show", None)
            .unwrap_err()
            .to_string();
        assert!(
            !text.contains("project-key") && !text.contains("1234"),
            "{text}"
        );
    }

    #[test]
    fn lists_sent_as_null_are_read_as_empty() {
        let (endpoint, _server) = serve(vec![
            ("POST", "/v4/login", 200, LOGIN.to_string()),
            (
                "GET",
                "/v4/search",
                200,
                r#"{"status":"success","data":[
                    {"tvdb_id":"81189","name":"Breaking Bad","year":"2008","aliases":null,"translations":null}
                ]}"#
                .to_string(),
            ),
            (
                "GET",
                "/v4/series/81189/extended",
                200,
                r#"{"status":"success","data":{
                    "id":81189,"name":"Breaking Bad","year":"2008","firstAired":"2008-01-20",
                    "lastAired":null,"status":null,"image":null,"overview":null,
                    "genres":null,"remoteIds":null,
                    "translations":{"nameTranslations":null,"overviewTranslations":null}
                }}"#
                .to_string(),
            ),
            (
                "GET",
                "/v4/series/81189/episodes/official/eng",
                200,
                episodes_body(SEASON_ONE, "null"),
            ),
        ]);
        let mut tvdb = client(endpoint);
        let series = tvdb
            .find_series("Breaking Bad", Some("2008"))
            .unwrap()
            .expect("found");
        assert_eq!(series.name, "Breaking Bad");
        assert_eq!(series.year_display, "2008");
        assert!(series.genres.is_empty() && series.imdb_id.is_empty());
        assert!(series.poster_url.is_empty() && series.overview.is_empty());
        assert_eq!(series.episode(1, 1).unwrap().name, "Pilot");
    }

    #[test]
    fn an_expired_token_is_replaced_once() {
        let (endpoint, seen) = serve(vec![
            ("POST", "/v4/login", 200, LOGIN.to_string()),
            (
                "GET",
                "/v4/search",
                401,
                r#"{"status":"failure","message":"Unauthorized"}"#.to_string(),
            ),
            (
                "POST",
                "/v4/login",
                200,
                r#"{"status":"success","data":{"token":"tok-2"}}"#.to_string(),
            ),
            (
                "GET",
                "/v4/search",
                200,
                r#"{"status":"success","data":[]}"#.to_string(),
            ),
        ]);
        let mut tvdb = client(endpoint);
        assert_eq!(tvdb.find_series("Show", None).unwrap(), None);
        let seen = seen.lock().unwrap();
        assert_eq!(seen[3].authorization, "Bearer tok-2");
    }

    #[test]
    fn server_trouble_is_retried_then_reported_as_transient() {
        let busy = r#"{"status":"failure","message":"busy"}"#.to_string();
        let (endpoint, seen) = serve(vec![
            ("POST", "/v4/login", 200, LOGIN.to_string()),
            ("GET", "/v4/search", 503, busy.clone()),
            ("GET", "/v4/search", 503, busy.clone()),
            ("GET", "/v4/search", 503, busy),
        ]);
        let mut tvdb = client(endpoint);
        let err = tvdb.find_series("Show", None).unwrap_err();
        assert!(matches!(err, TvdbError::Transient(_)), "{err:?}");
        assert_eq!(seen.lock().unwrap().len(), 4);
    }

    #[test]
    fn similar_show_names_keep_distinct_search_results_in_the_same_scan() {
        let hits = r#"{"status":"success","data":[
            {"tvdb_id":"21","name":"Nowhere","year":"2020"},
            {"tvdb_id":"22","name":"Now Here","year":"2020"}]}"#;
        let mut routes = vec![("POST", "/v4/login", 200, LOGIN.to_string())];
        for (id, name) in [(21, "Nowhere"), (22, "Now Here")] {
            routes.push(("GET", "/v4/search", 200, hits.into()));
            routes.push((
                "GET",
                "/extended",
                200,
                format!(r#"{{"status":"success","data":{{"id":{id},"name":"{name}"}}}}"#),
            ));
            routes.push(("GET", "/episodes/official/", 200,
                r#"{"status":"success","data":{"episodes":[{"id":100,"seasonNumber":1,"number":1}]}}"#.into()));
        }
        let (endpoint, seen) = serve(routes);
        let mut tvdb = client(endpoint);
        for (name, expected) in [("Nowhere", 21), ("Now Here", 22), ("NOW HERE", 22)] {
            assert_eq!(
                tvdb.find_series(name, Some("2020")).unwrap().unwrap().id,
                expected
            );
        }
        assert_eq!(seen.lock().unwrap().len(), 7);
    }

    #[test]
    fn the_show_the_file_names_wins_over_the_first_hit() {
        let hit = |id: &str, name: &str, year: &str| SearchHit {
            tvdb_id: Some(id.into()),
            name: Some(name.into()),
            year: Some(year.into()),
            ..SearchHit::default()
        };
        let hits = vec![
            hit("1", "The Office: Superfan Episodes", "2020"),
            hit("2", "The Office", "2001"),
            hit("3", "The Office", "2005"),
        ];
        assert_eq!(best_hit(&hits, "The Office", None), Some(2));
        assert_eq!(best_hit(&hits, "The Office", Some("2005")), Some(3));
        assert_eq!(best_hit(&hits, "Office Superfan", Some("2020")), None);
        assert_eq!(best_hit(&hits, "Something Else", None), None);
        let mut translated = hit("4", "La casa de papel", "2017");
        translated
            .translations
            .insert("eng".into(), "Money Heist".into());
        assert_eq!(
            best_hit(
                &[hit("5", "Heist", "2015"), translated],
                "Money Heist",
                None
            ),
            Some(4)
        );
        assert_eq!(best_hit(&[], "Anything", None), None);
    }

    #[test]
    fn large_aired_order_keeps_sparse_seasons_specials_and_clean_text() {
        let count = crate::Core::parallel::ROW_BATCH as u32 + 19;
        let input = (0..=count)
            .rev()
            .map(|n| EpisodeRecord {
                id: u64::from(n) + 1,
                series_id: None,
                season_number: Some(n / 1000),
                number: (n != 2001).then_some(n % 1000 + 1),
                absolute_number: (n == count).then_some(8500),
                name: Some(format!("  Épisode {n}\u{2003}")),
                overview: Some(" \tRésumé\n".into()),
                aired: Some(" 2018-03-04 ".into()),
                runtime: Some(0),
            })
            .collect();
        let series = series_from(series_record_for_tests(), input);
        assert_eq!(series.episodes.rows.len(), count as usize);
        for row in &series.episodes.rows {
            let n = (row.id - 1) as u32;
            assert_eq!(series.episode(n / 1000, n % 1000 + 1), Some(row));
            assert_eq!(row.name, format!("Épisode {n}"));
            assert_eq!(row.overview, "Résumé");
            assert_eq!(row.aired, "2018-03-04");
            assert_eq!(row.runtime_minutes, None);
        }
        assert_eq!(series.episode(0, 1).unwrap().id, 1);
        assert_eq!(series.episode(2, 2), None);
        assert_eq!(series.episode(u32::MAX, 1), None);
        assert_eq!(series.nth_episode(1001).unwrap().id, 2001);
        assert_eq!(series.nth_episode(1002), None);
        assert_eq!(series.nth_episode(8500).unwrap().id, u64::from(count) + 1);
    }

    #[test]
    fn overall_numbers_are_lazy_and_explicit_rows_override_inferred_positions() {
        let episode = |id, season, number, absolute| EpisodeRecord {
            id,
            series_id: None,
            season_number: Some(season),
            number: Some(number),
            absolute_number: absolute,
            name: None,
            overview: None,
            aired: None,
            runtime: None,
        };
        let series = series_from(
            series_record_for_tests(),
            vec![
                episode(15, 3, 4, Some(1)),
                episode(14, 3, 3, Some(u32::MAX)),
                episode(13, 3, 2, Some(1)),
                episode(12, 1, 2, None),
                episode(11, 1, 1, None),
                episode(10, 0, 1, Some(2)),
            ],
        );
        let untouched = series.clone();
        assert_eq!(series.episode(3, 2).unwrap().id, 13);
        assert_eq!(series.nth_episode(0), None);
        assert!(series.episodes.overall.get().is_none());
        for _ in 0..2 {
            assert_eq!(series.nth_episode(1).unwrap().id, 13);
            assert_eq!(series.nth_episode(2).unwrap().id, 12);
            assert_eq!(series.nth_episode(3), None);
            assert_eq!(series.nth_episode(u32::MAX).unwrap().id, 14);
        }
        assert_eq!(series.episodes.overall.get().unwrap().len(), 3);
        assert_eq!(series, untouched);
    }

    #[test]
    fn the_nth_episode_follows_tvdbs_overall_numbers() {
        let episode = |id: u64, season: u32, number: u32, absolute: Option<u32>| EpisodeRecord {
            id,
            series_id: None,
            season_number: Some(season),
            number: Some(number),
            absolute_number: absolute,
            name: None,
            overview: None,
            aired: None,
            runtime: None,
        };
        // A special first, and an overall numbering that skips a two-part opener.
        let series = series_from(
            series_record_for_tests(),
            vec![
                episode(10, 0, 1, None),
                episode(11, 1, 1, Some(1)),
                episode(12, 1, 2, Some(1)),
                episode(13, 1, 3, Some(2)),
                episode(14, 2, 1, Some(3)),
            ],
        );
        assert_eq!(
            series.nth_episode(3).map(|e| e.id),
            Some(14),
            "TVDb's number"
        );
        assert_eq!(series.nth_episode(1).map(|e| e.id), Some(11));
        assert_eq!(series.nth_episode(9), None);
        assert_eq!(series.nth_episode(0), None);
        // Without overall numbers: the show's episodes in order, specials aside.
        let plain = series_from(
            series_record_for_tests(),
            vec![
                episode(20, 0, 1, None),
                episode(21, 1, 1, None),
                episode(22, 2, 1, None),
            ],
        );
        assert_eq!(plain.nth_episode(2).map(|e| e.id), Some(22));
    }

    fn series_record_for_tests() -> SeriesRecord {
        SeriesRecord {
            id: 0,
            name: Some("Show".into()),
            year: None,
            first_aired: None,
            last_aired: None,
            status: None,
            image: None,
            overview: None,
            genres: Vec::new(),
            remote_ids: Vec::new(),
            translations: None,
        }
    }

    #[test]
    fn placeholder_air_dates_do_not_override_the_series_year() {
        let mut series = series_record_for_tests();
        series.first_aired = Some("0000-00-00".into());
        series.year = Some("2018".into());
        series.last_aired = Some("2020-06-21".into());
        assert_eq!(year_range(&series), "2018–2020");
        series.last_aired = Some("0000-00-00".into());
        assert_eq!(year_range(&series), "2018");
        series.last_aired = Some("2016-10-14".into());
        assert_eq!(year_range(&series), "2018");
    }

    #[test]
    fn years_follow_the_status_and_the_season_count() {
        let record = |first: &str, last: &str, status: &str| SeriesRecord {
            id: 1,
            name: Some("Show".into()),
            year: None,
            first_aired: Some(first.into()),
            last_aired: Some(last.into()),
            status: Some(NamedRecord {
                name: Some(status.into()),
            }),
            image: None,
            overview: None,
            genres: Vec::new(),
            remote_ids: Vec::new(),
            translations: None,
        };
        let episode = |season: u32| EpisodeRecord {
            id: u64::from(season),
            series_id: None,
            season_number: Some(season),
            number: Some(1),
            absolute_number: None,
            name: None,
            overview: None,
            aired: None,
            runtime: None,
        };
        let two_seasons = || vec![episode(1), episode(2)];
        assert_eq!(
            series_from(record("2008-01-20", "2013-09-29", "Ended"), two_seasons()).year_display,
            "2008 - 2013"
        );
        assert_eq!(
            series_from(
                record("2019-11-12", "2024-01-01", "Continuing"),
                two_seasons()
            )
            .year_display,
            "2019 - Present"
        );
        // One season: just the year it began.
        assert_eq!(
            series_from(
                record("2016-07-15", "2016-08-30", "Ended"),
                vec![episode(1)]
            )
            .year_display,
            "2016"
        );
        assert_eq!(
            series_from(record("", "", "Ended"), two_seasons()).year_display,
            "Unknown"
        );
        // Without an English translation the original title stays.
        let mut original = record("2017-05-02", "2021-12-03", "Ended");
        original.name = Some("La casa de papel".into());
        assert_eq!(
            series_from(original, two_seasons()).name,
            "La casa de papel"
        );
    }

    #[test]
    fn legacy_links_cannot_select_an_unrelated_or_ambiguous_show() {
        for page in [
            "thetvdb.com/movies/example?id=10",
            "thetvdb.com/dereferrer/episode/900?id=10",
            "thetvdb.com/?tab=series&id=10&id=11",
            "thetvdb.com/?tab=series&id=10&seriesid=11",
            "thetvdb.com/?tab=episode&seriesid=10&seriesid=11",
        ] {
            assert_eq!(parse_tvdb_show(page), None, "{page}");
        }
        assert_eq!(
            parse_tvdb_show("thetvdb.com/index.php?tab=episode&id=900&seriesid=10"),
            Some(TvdbShowRef::Id(10))
        );
    }

    #[test]
    fn fix_match_reads_tvdb_ids_and_addresses() {
        let id = |n: u64| Some(TvdbShowRef::Id(n));
        let slug = |name: &str| Some(TvdbShowRef::Slug(name.to_string()));
        assert_eq!(parse_tvdb_show("tvdb:81189"), id(81189));
        assert_eq!(parse_tvdb_show(" TVDB 81189 "), id(81189));
        assert_eq!(parse_tvdb_show("81189"), id(81189));
        assert_eq!(
            parse_tvdb_show("https://thetvdb.com/dereferrer/series/81189"),
            id(81189)
        );
        assert_eq!(
            parse_tvdb_show("https://thetvdb.com/?tab=series&id=81189&lid=7"),
            id(81189)
        );
        assert_eq!(
            parse_tvdb_show("https://thetvdb.com/?tab=episode&seriesid=81189&id=349232"),
            id(81189)
        );
        // A show's page carries its name, which can be all digits.
        assert_eq!(
            parse_tvdb_show("https://thetvdb.com/series/breaking-bad"),
            slug("breaking-bad")
        );
        assert_eq!(parse_tvdb_show("thetvdb.com/series/1923"), slug("1923"));
        assert_eq!(
            parse_tvdb_show("https://www.thetvdb.com/series/the-office-us/seasons/official/2#x"),
            slug("the-office-us")
        );
        assert_eq!(
            parse_tvdb_show("https://thetvdb.com/series/breaking-bad/episodes/349232"),
            slug("breaking-bad")
        );
        // Not a show: an episode by its own number, a movie, another site, an IMDb ID.
        assert_eq!(
            parse_tvdb_show("https://thetvdb.com/dereferrer/episode/349232"),
            None
        );
        assert_eq!(
            parse_tvdb_show("https://thetvdb.com/?tab=episode&id=349232"),
            None
        );
        assert_eq!(
            parse_tvdb_show("https://thetvdb.com/movies/the-matrix"),
            None
        );
        assert_eq!(
            parse_tvdb_show("https://example.com/thetvdb.com/series/x"),
            None
        );
        assert_eq!(parse_tvdb_show("tt0903747"), None);
        assert_eq!(parse_tvdb_show("tvdb:0"), None);
        assert_eq!(parse_tvdb_show(""), None);
        assert_eq!(TvdbShowRef::Id(81189).to_string(), "81189");
    }

    #[test]
    fn a_slug_cannot_select_a_different_show() {
        let (endpoint, seen) = serve(vec![
            ("POST", "/v4/login", 200, LOGIN.to_string()),
            (
                "GET",
                "/v4/series/slug/story",
                200,
                r#"{"status":"success","data":{"id":42,"slug":"other-story"}}"#.into(),
            ),
        ]);
        let mut tvdb = client(endpoint);
        assert!(matches!(
            tvdb.series_by_slug("story"),
            Err(TvdbError::InvalidRecord(_))
        ));
        assert_eq!(seen.lock().unwrap().len(), 2);
    }

    #[test]
    fn episode_cross_references_are_bound_to_the_requested_series() {
        let reply = r#"{"status":"success","data":{"id":15,"seriesId":42,
            "remoteIds":[{"sourceName":"IMDb","id":"tt1000002"}]}}"#;
        let (endpoint, seen) = serve(vec![
            ("POST", "/v4/login", 200, LOGIN.to_string()),
            ("GET", "/v4/episodes/15/extended", 200, reply.into()),
            ("GET", "/v4/episodes/15/extended", 200, reply.into()),
        ]);
        let mut tvdb = client(endpoint);
        assert_eq!(
            tvdb.episode_imdb_id(Some(42), 15).unwrap().as_deref(),
            Some("tt1000002")
        );
        assert!(matches!(
            tvdb.episode_imdb_id(Some(43), 15),
            Err(TvdbError::InvalidRecord(_))
        ));
        assert_eq!(seen.lock().unwrap().len(), 3);
    }

    #[test]
    fn a_show_page_address_is_looked_up_by_its_name() {
        let (endpoint, seen) = serve(vec![
            ("POST", "/v4/login", 200, LOGIN.to_string()),
            (
                "GET",
                "/v4/series/slug/1923",
                200,
                r#"{"status":"success","data":{"id":81189,"slug":"1923","name":"Breaking Bad"}}"#
                    .to_string(),
            ),
            ("GET", "/v4/series/81189/extended", 200, series_body()),
            (
                "GET",
                "/v4/series/81189/episodes/official/eng",
                200,
                episodes_body(SEASON_ONE, "null"),
            ),
        ]);
        let mut tvdb = client(endpoint);
        let series = tvdb.series_by_slug("1923").unwrap().expect("found");
        assert_eq!(series.id, 81189);
        assert_eq!(tvdb.series_by_slug("1923").unwrap().unwrap().id, series.id);
        // No such page; and nothing but a page name is ever put in the address.
        assert_eq!(tvdb.series_by_slug("no-such-show").unwrap(), None);
        assert_eq!(tvdb.series_by_slug("../login").unwrap(), None);
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 5);
        assert!(seen[1].target.starts_with("/v4/series/slug/1923"));
        assert!(seen[4].target.starts_with("/v4/series/slug/no-such-show"));
    }

    #[test]
    fn ids_and_artwork_addresses_are_read_from_either_form() {
        let hit = |tvdb_id: Option<&str>, id: Option<&str>| SearchHit {
            tvdb_id: tvdb_id.map(str::to_string),
            id: id.map(str::to_string),
            ..SearchHit::default()
        };
        assert_eq!(
            hit(Some("81189"), Some("series-81189")).series_id(),
            Some(81189)
        );
        assert_eq!(hit(None, Some("series-81189")).series_id(), Some(81189));
        assert_eq!(hit(Some(" "), Some("series-7")).series_id(), Some(7));
        assert_eq!(hit(None, Some("movie-12")).series_id(), None);
        assert_eq!(hit(Some("12"), Some("movie-12")).series_id(), None);
        assert_eq!(hit(Some("12"), Some("series-13")).series_id(), None);
        assert_eq!(hit(None, None).series_id(), None);
        assert_eq!(
            artwork_url("/banners/posters/81189-1.jpg"),
            "https://artworks.thetvdb.com/banners/posters/81189-1.jpg"
        );
        assert_eq!(
            artwork_url("https://artworks.thetvdb.com/banners/v4/series/81189/posters/x.jpg"),
            "https://artworks.thetvdb.com/banners/v4/series/81189/posters/x.jpg"
        );
        assert_eq!(artwork_url(""), "");
    }

    #[test]
    fn genres_are_spelt_as_imdb_spells_them() {
        assert_eq!(imdb_genre("Science Fiction").as_deref(), Some("Sci-Fi"));
        assert_eq!(imdb_genre("Reality").as_deref(), Some("Reality-TV"));
        assert_eq!(imdb_genre("Game Show").as_deref(), Some("Game-Show"));
        assert_eq!(imdb_genre("Talk Show").as_deref(), Some("Talk-Show"));
        assert_eq!(imdb_genre("Children").as_deref(), Some("Family"));
        assert_eq!(imdb_genre("Anime").as_deref(), Some("Animation"));
        assert_eq!(imdb_genre("Drama").as_deref(), Some("Drama"));
        assert_eq!(imdb_genre("Mini-Series"), None);
        assert_eq!(imdb_genre("  "), None);
    }

    #[test]
    fn malformed_search_results_are_retryable_and_never_cached_as_misses() {
        let invalid = r#"{"status":"success","data":[
            {"tvdb_id":"1","id":"series-2","name":"Wrong"},
            {"tvdb_id":"0","name":"Zero"}
        ]}"#;
        let empty = r#"{"status":"success","data":[]}"#;
        let (endpoint, server) = serve(vec![
            ("POST", "/v4/login", 200, LOGIN.to_string()),
            ("GET", "/v4/search", 200, invalid.to_string()),
            ("GET", "/v4/search", 200, empty.to_string()),
            ("GET", "/v4/search", 200, invalid.to_string()),
            ("GET", "/v4/search", 200, empty.to_string()),
        ]);
        let mut tvdb = client(endpoint);
        assert!(matches!(
            tvdb.find_series("Wrong", None),
            Err(TvdbError::InvalidRecord(_))
        ));
        assert!(tvdb.find_series("Wrong", None).unwrap().is_none());
        assert!(matches!(
            tvdb.search_candidates("Wrong", None),
            Err(TvdbError::InvalidRecord(_))
        ));
        assert!(tvdb.search_candidates("Wrong", None).unwrap().is_empty());
        assert_eq!(server.lock().unwrap().len(), 5);
    }

    #[test]
    fn a_nameless_search_hit_cannot_be_cached_as_a_miss() {
        let nameless = r#"{"status":"success","data":[
            {"tvdb_id":"81189","name":" ","translations":{"eng":""},"aliases":[" "]}
        ]}"#;
        let alias = r#"{"status":"success","data":[{"tvdb_id":"81189","aliases":["BB"]}]}"#;
        let (endpoint, seen) = serve(vec![
            ("POST", "/v4/login", 200, LOGIN.to_string()),
            ("GET", "/v4/search", 200, nameless.to_string()),
            ("GET", "/v4/search", 200, alias.to_string()),
            ("GET", "/v4/series/81189/extended", 200, series_body()),
            (
                "GET",
                "/v4/series/81189/episodes/official/eng",
                200,
                episodes_body(SEASON_ONE, "null"),
            ),
        ]);
        let mut tvdb = client(endpoint);
        assert!(matches!(
            tvdb.find_series("BB", None),
            Err(TvdbError::InvalidRecord(_))
        ));
        let found = tvdb.find_series("BB", None).unwrap().unwrap();
        assert_eq!(found.id, 81189);
        assert_eq!(seen.lock().unwrap().len(), 5);
    }

    #[test]
    fn fix_match_lists_shows_with_english_titles() {
        let (endpoint, _server) = serve(vec![
            ("POST", "/v4/login", 200, LOGIN.to_string()),
            ("GET", "/v4/search", 200, r#"{"status":"success","data":[
                {"tvdb_id":"327417","name":"La casa de papel","year":"2017","translations":{"eng":"Money Heist"}},
                {"tvdb_id":"not-a-number","name":"Broken"},
                {"tvdb_id":"1","name":"Heist","year":"2015"}
            ]}"#.to_string()),
        ]);
        let mut tvdb = client(endpoint);
        let found = tvdb.search_candidates("money heist", Some(" ")).unwrap();
        assert_eq!(
            found,
            [
                TvdbCandidate {
                    id: 327417,
                    name: "Money Heist".into(),
                    year: "2017".into()
                },
                TvdbCandidate {
                    id: 1,
                    name: "Heist".into(),
                    year: "2015".into()
                },
            ]
        );
        assert!(tvdb.search_candidates("   ", None).unwrap().is_empty());
    }

    #[test]
    fn cancel_interrupts_a_request_in_flight() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        thread::spawn(move || {
            let held = listener.accept();
            thread::sleep(Duration::from_secs(5));
            drop(held);
        });
        let flag = Arc::new(AtomicBool::new(false));
        let mut tvdb = TvdbClient::with_endpoint(
            TvdbCredentials::new("key", ""),
            Some(flag.clone()),
            format!("http://{addr}/v4"),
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
        let err = tvdb.find_series("Show", None).unwrap_err();
        canceller.join().unwrap();
        assert_eq!(err, TvdbError::Cancelled);
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn the_login_body_carries_the_key_and_pin_as_written() {
        #[derive(Deserialize)]
        struct Login {
            apikey: String,
            pin: Option<String>,
        }
        let credentials = TvdbCredentials::new("a\"b\\c\u{1}d", "12 34");
        let body = login_body(&credentials);
        assert_eq!(body, r#"{"apikey":"a\"b\\c\u0001d","pin":"12 34"}"#);
        // Read back as TVDb reads it: every character as typed.
        let login: Login = replies::read(&body).unwrap();
        assert_eq!(login.apikey, "a\"b\\c\u{1}d");
        assert_eq!(login.pin.as_deref(), Some("12 34"));
        // Without a PIN, none is sent.
        let body = login_body(&TvdbCredentials::new("key", ""));
        assert_eq!(body, r#"{"apikey":"key"}"#);
        assert_eq!(replies::read::<Login>(&body).unwrap().pin, None);
    }
}
