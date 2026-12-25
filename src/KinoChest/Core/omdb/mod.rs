mod records;
mod reply;
#[cfg(test)]
mod tests;
mod titles;

use crate::Core::{
    air_date::AirDate,
    imdb_data,
    lookup::{self, of_the_day},
    models::{AxonCatalogRecord, ExtendedDetails, FileFingerprint, OmdbSearchCandidate},
    parser::ParsedMediaFilename,
    replies,
};
pub(crate) use records::{
    FileFacts, format_tv_series_years, imdb_title_url, normalize_imdb_id, provider_imdb_id,
    unmatched_record,
};
use records::{
    calendar_year, candidates_from_hits, details_from, is_the_series, movie_record,
    runtime_minutes, series_record,
};
pub(crate) use reply::{IdLookupError, OmdbError, score_out_of_100, tomatoes_score};
#[cfg(test)]
use reply::{OmdbRating, classify_omdb_error};
use reply::{
    OmdbSearchHit, OmdbSearchResponse, OmdbSeasonResponse, OmdbTitleResponse, clean_omdb_field,
    describe_transport_error, interpret_response, omdb_value,
};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::{Duration, Instant};
use titles::{FranchiseFilm, is_minor_work, split_trailing_number};
pub(crate) use titles::{
    comparable_title, first_year_in, has_every_word, possessive_first_word, sequel_number,
};

const OMDB_ENDPOINT: &str = "https://www.omdbapi.com/";

const REQUEST_TIMEOUT: Duration = Duration::from_secs(12);

const CONNECT_TIMEOUT: Duration = Duration::from_secs(6);

static RATE_LIMIT: std::sync::LazyLock<replies::RateLimit> =
    std::sync::LazyLock::new(replies::RateLimit::default);

const MAX_ATTEMPTS: u32 = 3;

const FIRST_RETRY_DELAY: Duration = Duration::from_millis(400);

/// How often an in-flight request checks the cancel flag.
const CANCEL_POLL: Duration = Duration::from_millis(50);

/// How many episodes a season numbers, and how many seasons its series has (when OMDb says).
type SeasonLength = (u32, Option<u32>);

const MOST_SEASONS: u32 = 100;

struct CachedSeason {
    titles: Vec<(String, u32, String)>,
    /// The day each episode aired, for those OMDb dates, in the order of the days.
    aired: Vec<(AirDate, u32)>,
    counts: SeasonLength,
    ids: HashMap<u32, String>,
}

/// What a scan learned about a series (keyed by its IMDb ID in the scan result); applied to every
/// episode of that series in the catalog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeriesInfo {
    pub show_name: String,
    pub year_display: String,
    /// The series poster URL (empty when OMDb has none).
    pub poster_url: String,
    /// What the series is about (empty when the service that identified it had nothing).
    pub plot: String,
    /// IMDb's rating of the whole series (empty when OMDb could not be asked, or has none).
    pub imdb_rating: String,
}

/// A selected IMDb episode can have a different position in another provider's list.
#[derive(Clone, Copy)]
pub(crate) enum EpisodeRef<'a> {
    Numbered(Option<u32>, u32),
    ImdbId(&'a str),
}

/// What OMDb adds to an episode TVDb or TMDB identified: its IMDb ID and IMDb's rating, genres,
/// director, plot, runtime, and poster, and IMDb's rating of the whole series (each empty when
/// OMDb has none).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OmdbEnrichment {
    pub episode_imdb_id: String,
    pub episode_title: String,
    pub episode_air_date: String,
    pub details: ExtendedDetails,
    pub series_details: ExtendedDetails,
    pub series_imdb_rating: String,
}

/// Resilient OMDb client. Series lookups are cached per (title, year), or per IMDb ID, for the
/// client's lifetime, including "not found" answers, so a folder of 50 episodes of one show
/// costs one series request whether or not the show exists. Requests honour an optional cancel
/// flag while in flight.
pub struct OmdbClient {
    http: Option<reqwest::blocking::Client>,
    rate_limit: replies::RateLimit,
    api_key: String,
    cancel: Option<Arc<AtomicBool>>,
    series_cache: HashMap<(String, Option<String>), Option<OmdbTitleResponse>>,
    /// Titles (movies, series) by IMDb ID, hits and misses.
    titles_by_id: HashMap<String, Option<OmdbTitleResponse>>,
    /// A numbered title's franchise (see [`OmdbClient::numbered_title`]): its feature films, by
    /// the comparable title they share.
    franchises: HashMap<String, Vec<FranchiseFilm>>,
    /// How many episodes a series' season numbers, and how many seasons it has, by (series
    /// IMDb ID, season); `None` when OMDb has no such season.
    season_lengths: HashMap<(String, u32), Option<CachedSeason>>,
    // Keep failed and invalidated attempts separate from successful replies.
    // The end-of-scan score check must never retry either kind of season.
    requested_seasons: HashSet<(String, u32)>,
    /// Series whose own page contradicts their IMDb ID, and series whose season lists contradict
    /// each other. Their other episodes would only get the same answer
    /// (see [`Self::enrich_episode`]).
    odd_pages: HashSet<String>,
    odd_season_lists: HashSet<String>,
    endpoint: String,
}

impl OmdbClient {
    pub fn new(api_key: String, cancel: Option<Arc<AtomicBool>>) -> Self {
        Self::with_endpoint(api_key, cancel, OMDB_ENDPOINT.to_string(), false)
    }

    /// `direct` bypasses system proxies (used by tests talking to a local server).
    pub(crate) fn with_endpoint(
        api_key: String,
        cancel: Option<Arc<AtomicBool>>,
        endpoint: String,
        direct: bool,
    ) -> Self {
        let http = replies::metadata_client(REQUEST_TIMEOUT, CONNECT_TIMEOUT, direct);
        let rate_limit = if endpoint.trim_end_matches('/') == OMDB_ENDPOINT.trim_end_matches('/') {
            RATE_LIMIT.clone()
        } else {
            replies::RateLimit::default()
        };
        Self {
            rate_limit,
            http,
            api_key: api_key.trim().to_string(),
            cancel,
            series_cache: HashMap::new(),
            season_lengths: HashMap::new(),
            requested_seasons: HashSet::new(),
            odd_pages: HashSet::new(),
            odd_season_lists: HashSet::new(),
            titles_by_id: HashMap::new(),
            franchises: HashMap::new(),
            endpoint,
        }
    }

    pub fn has_api_key(&self) -> bool {
        !self.api_key.is_empty()
    }

    fn is_cancelled(&self) -> bool {
        self.cancel
            .as_ref()
            .is_some_and(|flag| flag.load(Ordering::Relaxed))
    }

    fn require_key(&self) -> Result<(), OmdbError> {
        if self.api_key.is_empty() {
            Err(OmdbError::Fatal(
                "No OMDb API key; add one in Settings".to_string(),
            ))
        } else {
            Ok(())
        }
    }

    fn url(&self, params: &[(&str, &str)]) -> Result<reqwest::Url, OmdbError> {
        let mut all: Vec<(&str, &str)> = vec![("apikey", self.api_key.as_str())];
        all.extend_from_slice(params);
        reqwest::Url::parse_with_params(&self.endpoint, &all)
            .map_err(|_| OmdbError::Transient("Could not build the OMDb request".to_string()))
    }

    fn sleep_cancellable(&self, total: Duration) -> Result<(), OmdbError> {
        let deadline = Instant::now() + total;
        while Instant::now() < deadline {
            if self.is_cancelled() {
                return Err(OmdbError::Cancelled);
            }
            thread::sleep(CANCEL_POLL.min(deadline.saturating_duration_since(Instant::now())));
        }
        Ok(())
    }

    /// Runs one GET on a helper thread and waits for it while polling the cancel flag, so a
    /// cancelled scan returns within ~50 ms instead of waiting out the request timeout. An
    /// abandoned request finishes (or times out) in the background and is discarded.
    fn fetch_once(&self, url: &reqwest::Url) -> Result<(u16, String), OmdbError> {
        if self.is_cancelled() {
            return Err(OmdbError::Cancelled);
        }
        let (tx, rx) = mpsc::channel();
        let http = self.http.as_ref().ok_or_else(|| {
            OmdbError::Transient("could not initialise the protected HTTP client".to_string())
        })?;
        let rate_limit = self.rate_limit.clone();
        let http = http.clone();
        let url = url.clone();
        thread::Builder::new()
            .spawn(move || {
                let result = http
                    .get(url)
                    .send()
                    .map_err(|err| describe_transport_error(&err))
                    .and_then(|response| replies::response_body(response, &rate_limit));
                let _ = tx.send(result);
            })
            .map_err(|_| OmdbError::Transient("Could not start the OMDb request".into()))?;
        loop {
            if self.is_cancelled() {
                return Err(OmdbError::Cancelled);
            }
            match rx.recv_timeout(CANCEL_POLL) {
                Ok(Ok(pair)) => return Ok(pair),
                Ok(Err(err)) => return Err(OmdbError::Transient(err)),
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(OmdbError::Transient(
                        "The OMDb request ended unexpectedly".to_string(),
                    ));
                }
            }
        }
    }

    /// GET with exponential backoff on transient failures (network, HTTP 429/5xx).
    fn get_reply<T: DeserializeOwned>(&self, url: &reqwest::Url) -> Result<T, OmdbError> {
        let mut delay = FIRST_RETRY_DELAY;
        let mut attempt = 1;
        loop {
            self.rate_limit.wait(
                |delay| self.sleep_cancellable(delay),
                || OmdbError::Transient("OMDb requested a cooldown; retry later".into()),
            )?;
            let outcome = self
                .fetch_once(url)
                .and_then(|(status, body)| interpret_response::<T>(status, &body));
            match outcome {
                Err(OmdbError::Transient(_)) if attempt < MAX_ATTEMPTS => {
                    self.sleep_cancellable(delay)?;
                    delay *= 2;
                    attempt += 1;
                }
                other => return other,
            }
        }
    }

    /// Searches OMDb by title (and optional year) for the interactive Fix Match modal.
    /// Games are dropped: they are never the subject of a video file.
    pub fn search_candidates(
        &self,
        query: &str,
        year: Option<&str>,
    ) -> Result<Vec<OmdbSearchCandidate>, OmdbError> {
        self.require_key()?;
        let query = query.trim();
        if query.is_empty() {
            return Ok(Vec::new());
        }
        let mut params = vec![("s", query)];
        if let Some(y) = year.map(str::trim).filter(|y| !y.is_empty()) {
            params.push(("y", y));
        }
        match self.get_reply::<OmdbSearchResponse>(&self.url(&params)?) {
            Ok(resp) => {
                // Games are legitimately absent from Fix Match. An unusable page of
                // video titles instead signals a provider problem, not zero results.
                let had_titles = resp
                    .search
                    .iter()
                    .any(|hit| !hit.media_type.trim().eq_ignore_ascii_case("game"));
                let choices = candidates_from_hits(resp.search);
                if had_titles && choices.is_empty() {
                    return Err(OmdbError::InvalidRecord(
                        "no usable titles in search results".into(),
                    ));
                }
                Ok(choices)
            }
            Err(OmdbError::NotFound(_)) => Ok(Vec::new()),
            Err(err) => Err(err),
        }
    }

    /// Series lookup by title and optional year, cached for the client's lifetime (hits and misses).
    fn lookup_series(
        &mut self,
        title: &str,
        year: Option<&str>,
    ) -> Result<Option<OmdbTitleResponse>, OmdbError> {
        let cache_key = (title.to_lowercase(), year.map(str::to_string));
        if let Some(cached) = self.series_cache.get(&cache_key) {
            return Ok(cached.clone());
        }
        let found = self.find_title(title, year, "series")?;
        self.series_cache.insert(cache_key, found.clone());
        Ok(found)
    }

    /// Whether [`Self::resolve_media_record`] has settled which series a title is, or that
    /// there is none.
    pub(crate) fn knows_series(&self, title: &str, year: Option<&str>) -> bool {
        self.series_cache
            .contains_key(&(title.to_lowercase(), year.map(str::to_string)))
    }

    /// A title (movie or series) by its IMDb ID, cached for the client's lifetime (hits and
    /// misses).
    fn title_by_imdb_id(
        &mut self,
        imdb_id: &str,
        kind: Option<&str>,
    ) -> Result<Option<OmdbTitleResponse>, OmdbError> {
        self.checked_title_by_id(imdb_id, kind)
            .map_err(IdLookupError::into_error)
    }

    fn checked_title_by_id(
        &mut self,
        imdb_id: &str,
        kind: Option<&str>,
    ) -> Result<Option<OmdbTitleResponse>, IdLookupError> {
        if let Some(cached) = self.titles_by_id.get(imdb_id) {
            if cached
                .as_ref()
                .is_some_and(|title| kind.is_some_and(|kind| !title.has_type(kind)))
            {
                return Err(IdLookupError::Conflict(OmdbError::InvalidRecord(
                    "OMDb returned a different kind of title".into(),
                )));
            }
            return Ok(cached.clone());
        }
        let url = self
            .url(&[("i", imdb_id)])
            .map_err(IdLookupError::Request)?;
        let found = match self.get_reply::<OmdbTitleResponse>(&url) {
            Ok(title) => Some(
                title
                    .checked(Some(imdb_id), kind)
                    .map_err(IdLookupError::Conflict)?,
            ),
            Err(OmdbError::NotFound(_)) => None,
            Err(err) => return Err(IdLookupError::Request(err)),
        };
        self.titles_by_id.insert(imdb_id.to_string(), found.clone());
        Ok(found)
    }

    /// OMDb's search hits for `query` among titles of `kind` ("movie" or "series"), from its
    /// first `pages` pages (ten hits a page). None found, or too many to list, gives none.
    fn search_hits(
        &self,
        query: &str,
        kind: &str,
        year: Option<&str>,
        pages: u32,
    ) -> Result<Vec<OmdbSearchHit>, OmdbError> {
        let mut hits = Vec::new();
        for page in 1..=pages {
            let page_text = page.to_string();
            let mut params = vec![("s", query), ("type", kind), ("page", page_text.as_str())];
            if let Some(y) = year {
                params.push(("y", y));
            }
            match self.get_reply::<OmdbSearchResponse>(&self.url(&params)?) {
                Ok(response) => {
                    let mut found = response.search;
                    for hit in &mut found {
                        hit.imdb_id = provider_imdb_id(&hit.imdb_id).ok_or_else(|| {
                            OmdbError::InvalidRecord("invalid IMDb ID in search results".into())
                        })?;
                        if !hit.media_type.trim().eq_ignore_ascii_case(kind)
                            || hit.title.trim().is_empty()
                        {
                            return Err(OmdbError::InvalidRecord(
                                "inconsistent title in search results".into(),
                            ));
                        }
                    }
                    let full_page = found.len() >= 10;
                    hits.extend(found);
                    if !full_page {
                        break;
                    }
                }
                Err(OmdbError::NotFound(_)) => break,
                Err(err) => return Err(err),
            }
        }
        Ok(hits)
    }

    /// The title OMDb has for a file's title and year, among titles of `kind` ("movie" or
    /// "series"). OMDb's own title lookup (`t=`) is used when it gives this very title (titles
    /// compare as in [`comparable_title`]): it can answer a title it does not have with another
    /// (`The Wicker Man` (1973) with a talk show of that name), and miss one that differs by
    /// punctuation or a year. Otherwise, in order:
    /// 1. a search hit with the same title: in the file's year, else at most a year off it (OMDb
    ///    and release names often disagree by one), or for a file with no year, the first;
    /// 2. for a movie numbered after its franchise (`Pines of the North 3`), that film of
    ///    the franchise (see [`Self::numbered_title`]);
    /// 3. a search with the apostrophe that release names drop from a possessive first word
    ///    (`Cutters Way` → `Cutter's Way`);
    /// 4. a longer title that includes the requested words, excluding shorts and talk shows
    ///    when a movie was wanted.
    fn find_title(
        &mut self,
        title: &str,
        year: Option<&str>,
        kind: &str,
    ) -> Result<Option<OmdbTitleResponse>, OmdbError> {
        let wanted = comparable_title(title);
        let mut params = vec![("t", title), ("type", kind)];
        if let Some(y) = year {
            params.push(("y", y));
        }
        let looked = match self.get_reply::<OmdbTitleResponse>(&self.url(&params)?) {
            Ok(found) => Some(found.checked(None, Some(kind))?),
            Err(OmdbError::NotFound(_)) => None,
            Err(err) => return Err(err),
        };
        let looked = looked.filter(|found| {
            kind != "movie"
                || year
                    .and_then(first_year_in)
                    .zip(found.year.as_deref().and_then(first_year_in))
                    .is_none_or(|(wanted, actual)| wanted.abs_diff(actual) <= 1)
        });
        // A film or series can share its name with a different release.
        // Keep an approximate direct reply until we have checked for the exact year.
        let same_name = !wanted.is_empty()
            && looked.as_ref().is_some_and(|found| {
                comparable_title(found.title.as_deref().unwrap_or("")) == wanted
            });
        let direct_year = looked
            .as_ref()
            .and_then(|found| found.year.as_deref())
            .and_then(first_year_in);
        if same_name
            && year
                .and_then(first_year_in)
                .is_none_or(|wanted| direct_year == Some(wanted))
        {
            return Ok(looked);
        }
        if let Some(id) = self.search_same_title(title, &wanted, kind, year)? {
            if same_name
                && looked.as_ref().and_then(|found| found.imdb_id.as_deref()) == Some(id.as_str())
            {
                return Ok(looked);
            }
            return self.searched_title(&id, kind, year, &wanted).map(Some);
        }
        if same_name && kind == "movie" {
            return Ok(looked);
        }
        if kind == "movie"
            && year.is_none()
            && let Some(id) = self.numbered_title(title)?
        {
            return self.title_by_imdb_id(&id, Some(kind));
        }
        if let Some(query) = possessive_first_word(title)
            && let Some(id) = self.search_same_title(&query, &wanted, kind, year)?
        {
            return self.searched_title(&id, kind, year, &wanted).map(Some);
        }
        Ok(looked.filter(|found| {
            // A loose match cannot overrule an ambiguous series listing
            // just because the subtitle contains the requested number.
            if kind == "movie"
                && let Some((prefix, number)) = split_trailing_number(title)
            {
                let base = comparable_title(prefix);
                let actual = comparable_title(found.title.as_deref().unwrap_or(""));
                return year.and_then(first_year_in).is_some()
                    && direct_year.is_some()
                    && !base.is_empty()
                    && !is_minor_work(found)
                    && runtime_minutes(found).is_some_and(|minutes| minutes >= 60)
                    && actual
                        .strip_prefix(&base)
                        .and_then(|tail| tail.strip_prefix(' '))
                        .and_then(sequel_number)
                        == Some(number);
            }
            (kind != "movie" || !is_minor_work(found))
                && has_every_word(found.title.as_deref(), &wanted)
        }))
    }

    /// A hit without its detail record is an inconsistent lookup. In particular,
    /// skipping one film would shift the remaining positions in a franchise.
    fn search_details(&mut self, id: &str, kind: &str) -> Result<OmdbTitleResponse, OmdbError> {
        self.title_by_imdb_id(id, Some(kind))?.ok_or_else(|| {
            self.titles_by_id.remove(id);
            OmdbError::InvalidRecord("OMDb search result is missing its details".into())
        })
    }

    /// Recheck the movie behind the search hit before caching a sequence.
    /// An unrelated detail reply must neither fill a slot nor shift the
    /// following films up one place.
    fn searched_title(
        &mut self,
        id: &str,
        kind: &str,
        year: Option<&str>,
        wanted: &str,
    ) -> Result<OmdbTitleResponse, OmdbError> {
        let found = self.search_details(id, kind)?;
        let release = found.year.as_deref().and_then(first_year_in);
        if kind == "movie"
            && (comparable_title(found.title.as_deref().unwrap_or("")) != wanted
                || year
                    .and_then(first_year_in)
                    .zip(release)
                    .is_some_and(|(wanted, actual)| wanted.abs_diff(actual) > 1))
        {
            // Do not pin the conflicting detail in the ID cache for the rest of the scan.
            self.titles_by_id.remove(id);
            return Err(OmdbError::InvalidRecord(
                "OMDb returned conflicting movie titles or release years".into(),
            ));
        }
        Ok(found)
    }

    /// The IMDb ID of a search hit with the same title (see [`Self::find_title`]).
    fn search_same_title(
        &self,
        query: &str,
        wanted: &str,
        kind: &str,
        year: Option<&str>,
    ) -> Result<Option<String>, OmdbError> {
        if wanted.is_empty() {
            return Ok(None);
        }
        let same =
            |hit: &OmdbSearchHit| !hit.imdb_id.is_empty() && comparable_title(&hit.title) == wanted;
        let file_year = year.and_then(first_year_in);
        let mut hits = Vec::new();
        if let Some(year) = year {
            hits = self.search_hits(query, kind, Some(year), 1)?;
            if let Some(hit) = hits
                .iter()
                .find(|h| same(h) && first_year_in(&h.year) == file_year)
            {
                return Ok(Some(hit.imdb_id.clone()));
            }
        }
        let filtered = hits.len();
        hits.extend(self.search_hits(query, kind, None, 1)?);
        let pick = match file_year {
            Some(file_year) => hits
                .iter()
                .filter(|h| same(h))
                .filter_map(|h| Some((first_year_in(&h.year)?.abs_diff(file_year), h)))
                .filter(|(off, _)| *off <= 1)
                .min_by_key(|(off, _)| *off)
                .map(|(_, h)| h)
                .or_else(|| {
                    hits[..filtered]
                        .iter()
                        .find(|h| same(h) && first_year_in(&h.year).is_none())
                }),
            None => hits.iter().find(|h| same(h)),
        };
        Ok(pick.map(|h| h.imdb_id.clone()))
    }

    /// For a movie named after its franchise and a number (`Pines of the North 3`, no
    /// year), the IMDb ID of that film: among the franchise's feature films (search hits whose
    /// title begins with the name, an hour long or more and not shorts), the one whose title
    /// carries the number (`Rocky III`, `Star Wars: Episode IV - A New Hope`), else the one
    /// that number in order of release. The franchise is looked up once per client.
    fn numbered_title(&mut self, title: &str) -> Result<Option<String>, OmdbError> {
        let Some((name, number)) = split_trailing_number(title) else {
            return Ok(None);
        };
        let base = comparable_title(name);
        if base.is_empty() {
            return Ok(None);
        }
        if !self.franchises.contains_key(&base) {
            let hits = self.search_hits(name, "movie", None, 2)?;
            let mut films = Vec::new();
            let mut seen = std::collections::HashSet::new();
            for hit in hits {
                let comparable = comparable_title(&hit.title);
                let in_franchise =
                    comparable == base || comparable.starts_with(&format!("{base} "));
                // Results can overlap between pages. Count each film only once
                // before selecting the nth entry in release order.
                if !in_franchise || hit.imdb_id.is_empty() || !seen.insert(hit.imdb_id.clone()) {
                    continue;
                }
                let details =
                    self.searched_title(&hit.imdb_id, "movie", Some(&hit.year), &comparable)?;
                let runtime = runtime_minutes(&details);
                if is_minor_work(&details) || runtime.is_some_and(|m| m < 60) {
                    continue;
                }
                let released = details.released.as_deref().and_then(replies::omdb_air_date);
                let year = first_year_in(&hit.year)
                    .or_else(|| details.year.as_deref().and_then(first_year_in))
                    .or_else(|| released.as_deref().and_then(first_year_in));
                films.push(FranchiseFilm {
                    imdb_id: hit.imdb_id,
                    year,
                    released,
                    feature: runtime.is_some(),
                    number: sequel_number(&comparable[base.len()..]),
                });
            }
            films.sort_by(|a, b| {
                a.year
                    .cmp(&b.year)
                    .then_with(|| a.released.cmp(&b.released))
            });
            self.franchises.insert(base.clone(), films);
        }
        let films = &self.franchises[&base];
        let mut numbered = films.iter().filter(|film| film.number == Some(number));
        if let Some(film) = numbered.next() {
            return Ok((film.feature && numbered.next().is_none()).then(|| film.imdb_id.clone()));
        }
        // The ordinal is limited to 1..=20 above. A missing
        // release year or an unconfirmed feature before this position makes
        // the ordinal unreliable. Never use alphabetical order to break a tie.
        let index = number as usize - 1;
        let Some(target) = films.get(index) else {
            return Ok(None);
        };
        // Search results may omit a film altogether. A sequel explicitly
        // labelled "III" or "Part 3" cannot fill the second slot in its place.
        if target.number.is_some() {
            return Ok(None);
        }
        if films[..=index]
            .iter()
            .any(|film| !film.feature || (films.len() > 1 && film.year.is_none()))
            || films.iter().enumerate().any(|(i, film)| {
                i != index
                    && film.year == target.year
                    && (film.released.is_none()
                        || target.released.is_none()
                        || film.released == target.released)
            })
        {
            return Ok(None);
        }
        Ok(Some(target.imdb_id.clone()))
    }

    /// Keeps show metadata separate from the episode's own metadata. Callers combining
    /// two numbering systems can discard an ambiguous episode while keeping verified show data.
    /// Whatever OMDb contradicts itself about is left out: TVDb or TMDB identified the episode,
    /// and what fits together is still worth having.
    pub(crate) fn enrich_episode(
        &mut self,
        series_imdb_id: &str,
        episode: EpisodeRef<'_>,
    ) -> Result<OmdbEnrichment, OmdbError> {
        self.require_key()?;
        let mut enrichment = OmdbEnrichment::default();
        let series_id = normalize_imdb_id(series_imdb_id);
        if let Some(id) = &series_id
            && !self.odd_pages.contains(id)
        {
            match self.title_by_imdb_id(id, Some("series")) {
                Ok(Some(series)) => {
                    enrichment.series_details = details_from(&series);
                    enrichment.series_imdb_rating = enrichment.series_details.imdb_rating.clone();
                }
                Ok(None) => {}
                Err(OmdbError::InvalidRecord(_)) => {
                    self.odd_pages.insert(id.clone());
                }
                Err(err) => return Err(err),
            }
        }
        let found = match (episode, series_id.as_deref()) {
            // Numbers mean nothing in a series that is not the one asked about.
            (EpisodeRef::Numbered(..), Some(id)) if self.odd_pages.contains(id) => Ok(None),
            (EpisodeRef::Numbered(None, _), Some(id)) if self.odd_season_lists.contains(id) => {
                Ok(None)
            }
            (EpisodeRef::Numbered(season, number), Some(id)) => {
                let found = self.episode_by_number(id, season, number);
                if season.is_none() && matches!(found, Err(OmdbError::InvalidRecord(_))) {
                    self.odd_season_lists.insert(id.to_owned());
                }
                found
            }
            (EpisodeRef::ImdbId(id), parent) if parent.is_some() || series_imdb_id.is_empty() => {
                self.episode_by_id(id, parent)
            }
            _ => Ok(None),
        };
        let found = match found {
            Err(OmdbError::InvalidRecord(_)) => None,
            found => found?,
        };
        if let Some(ep) = found {
            enrichment.episode_imdb_id = ep
                .imdb_id
                .as_deref()
                .and_then(provider_imdb_id)
                .unwrap_or_default();
            enrichment.episode_title = clean_omdb_field(ep.title.clone());
            enrichment.episode_air_date = ep
                .released
                .as_deref()
                .and_then(replies::omdb_air_date)
                .unwrap_or_default();
            enrichment.details = details_from(&ep);
        }
        Ok(enrichment)
    }

    /// A series' episode by the file's numbers: its season and episode, or for a file numbered
    /// without a season, the series' `episode`th episode (see [`Self::overall_episode`]).
    fn episode_by_number(
        &mut self,
        series_imdb_id: &str,
        season: Option<u32>,
        episode: u32,
    ) -> Result<Option<OmdbTitleResponse>, OmdbError> {
        // A day is no number to ask for. Its episode has been looked for already.
        if AirDate::from_number(episode).is_some() {
            return Ok(None);
        }
        match season {
            Some(season) => self.lookup_episode(series_imdb_id, season, episode),
            None => match self.overall_episode(series_imdb_id, episode)? {
                Some((season, episode)) => self.lookup_episode(series_imdb_id, season, episode),
                None => Ok(None),
            },
        }
    }

    /// Where a series' episode of a day is, as (season, episode), looked for from the season the
    /// file's folder names. OMDb lists one season at a time, and each list says whether the day
    /// comes before or after it.
    pub(crate) fn aired_on(
        &mut self,
        series_imdb_id: &str,
        folder: Option<u32>,
        day: AirDate,
        title: Option<&str>,
    ) -> Result<Option<(u32, u32)>, OmdbError> {
        let (mut first, mut last) = (1, MOST_SEASONS);
        let mut season = folder
            .filter(|season| (first..=last).contains(season))
            .unwrap_or(1);
        while first <= last {
            let Some((_, total)) = self.season_length(series_imdb_id, season)? else {
                // A folder can name a season that OMDb does not have.
                if folder == Some(season) && season > 1 && last == MOST_SEASONS {
                    last = season - 1;
                    season = 1;
                    continue;
                }
                return Ok(None);
            };
            let Some(Some(list)) = self
                .season_lengths
                .get(&(series_imdb_id.to_string(), season))
            else {
                return Ok(None);
            };
            let of_day: Vec<(u32, &str)> = list
                .aired
                .iter()
                .filter(|(aired, _)| *aired == day)
                .map(|&(_, number)| {
                    let title = list.titles.iter().find(|(_, at, _)| *at == number);
                    (number, title.map_or("", |(name, _, _)| name.as_str()))
                })
                .collect();
            if let Some((number, _)) = of_the_day(of_day.iter(), |row| (season, row.1), title) {
                return Ok(Some((season, *number)));
            }
            last = last.min(total.unwrap_or(season).max(season));
            match (list.aired.first(), list.aired.last()) {
                (Some((begin, _)), _) if day < *begin => last = season - 1,
                (_, Some((end, _))) if day > *end => first = season + 1,
                _ => return Ok(None),
            }
            season = first + last.saturating_sub(first) / 2;
        }
        Ok(None)
    }

    /// Where a series' `number`th episode is, as (season, episode): OMDb numbers episodes only
    /// within seasons, so its seasons are counted through in order (each season's list is asked
    /// for once per client). `None` when the series has fewer episodes.
    fn overall_episode(
        &mut self,
        series_imdb_id: &str,
        number: u32,
    ) -> Result<Option<(u32, u32)>, OmdbError> {
        let mut remaining = number;
        let mut last_season = MOST_SEASONS;
        let mut season = 1;
        while remaining > 0 && season <= last_season {
            let Some((length, total)) = self.season_length(series_imdb_id, season)? else {
                return Ok(None);
            };
            if let Some(total) = total {
                last_season = total.min(MOST_SEASONS);
            }
            if remaining <= length {
                return Ok(Some((season, remaining)));
            }
            remaining -= length;
            season += 1;
        }
        Ok(None)
    }

    /// A repeat of a season finale in the next season can shift every later
    /// absolute number. Drop the conflicting lists together so the next file
    /// can retry the complete mapping, including the earlier season.
    fn check_season_ids(
        &mut self,
        series_id: &str,
        season: u32,
        contains: impl Fn(&str) -> bool,
    ) -> Result<(), OmdbError> {
        let conflict = self.season_lengths.iter().any(|((series, other), list)| {
            series == series_id
                && *other != season
                && list
                    .as_ref()
                    .is_some_and(|list| list.ids.values().any(|id| contains(id)))
        });
        if conflict {
            self.season_lengths
                .retain(|(series, _), _| series != series_id);
            return Err(OmdbError::InvalidRecord(
                "OMDb listed an episode in multiple seasons".into(),
            ));
        }
        Ok(())
    }

    /// How many episodes a season numbers (its highest episode number, as OMDb's lists can miss
    /// an episode), and the series' season count; `None` when OMDb has no such season.
    fn season_length(
        &mut self,
        series_imdb_id: &str,
        season: u32,
    ) -> Result<Option<SeasonLength>, OmdbError> {
        let cache_key = (series_imdb_id.to_string(), season);
        if let Some(cached) = self.season_lengths.get(&cache_key) {
            return Ok(cached.as_ref().map(|season| season.counts));
        }
        self.requested_seasons.insert(cache_key.clone());
        let season_text = season.to_string();
        let params = [("i", series_imdb_id), ("Season", season_text.as_str())];
        let found = match self.get_reply::<OmdbSeasonResponse>(&self.url(&params)?) {
            Ok(list) => {
                if list
                    .season
                    .as_deref()
                    .and_then(|s| s.trim().parse::<u32>().ok())
                    != Some(season)
                    || omdb_value(list.series_id.as_deref())
                        .is_some_and(|id| !id.eq_ignore_ascii_case(series_imdb_id))
                {
                    return Err(OmdbError::InvalidRecord(
                        "OMDb returned the wrong season or series".into(),
                    ));
                }
                let mut length = 0;
                let mut ids = HashMap::new();
                let mut seen = std::collections::HashSet::new();
                let mut positions = std::collections::HashSet::new();
                let mut titles = Vec::new();
                let mut aired = Vec::new();
                for row in list.episodes {
                    let number = row
                        .episode
                        .as_deref()
                        .and_then(|e| e.trim().parse::<u32>().ok())
                        .ok_or_else(|| {
                            OmdbError::InvalidRecord("incomplete episode list from OMDb".into())
                        })?;
                    if !positions.insert(number) {
                        return Err(OmdbError::InvalidRecord(
                            "duplicate episode number in season list".into(),
                        ));
                    }
                    if let Some(id) = omdb_value(row.imdb_id.as_deref()) {
                        let id = provider_imdb_id(id).ok_or_else(|| {
                            OmdbError::InvalidRecord("invalid episode ID in season list".into())
                        })?;
                        if id == series_imdb_id || !seen.insert(id.clone()) {
                            return Err(OmdbError::InvalidRecord(
                                "conflicting episode IDs in season list".into(),
                            ));
                        }
                        ids.insert(number, id);
                    }
                    if let Some(day) = row.released.as_deref().and_then(AirDate::parse) {
                        aired.push((day, number));
                    }
                    let rating =
                        crate::Core::scores::imdb_label(row.rating.as_deref().unwrap_or(""));
                    titles.push((clean_omdb_field(row.title), number, rating.to_owned()));
                    length = length.max(number);
                }
                let total = list
                    .total_seasons
                    .as_deref()
                    .and_then(|t| t.trim().parse::<u32>().ok());
                if total.is_some_and(|count| count < season) || length == 0 {
                    return Err(OmdbError::InvalidRecord(
                        "inconsistent season list from OMDb".into(),
                    ));
                }
                self.check_season_ids(series_imdb_id, season, |id| seen.contains(id))?;
                aired.sort_unstable();
                Some(CachedSeason {
                    titles,
                    aired,
                    counts: (length, total),
                    ids,
                })
            }
            Err(OmdbError::NotFound(_)) => None,
            Err(err) => return Err(err),
        };
        let counts = found.as_ref().map(|season| season.counts);
        self.season_lengths.insert(cache_key, found);
        Ok(counts)
    }

    // A native provider can use a different order. Never break ties by position.
    pub(crate) fn season_match(
        &mut self,
        series: &str,
        season: u32,
        title: &str,
    ) -> Result<Option<(String, String)>, OmdbError> {
        self.season_length(series, season)?;
        let Some(Some(list)) = self.season_lengths.get(&(series.to_owned(), season)) else {
            return Ok(None);
        };
        let mut matches = list
            .titles
            .iter()
            .filter(|(candidate, _, _)| lookup::same_season_title(title, candidate));
        let Some((listed_title, number, rating)) = matches.next() else {
            return Ok(None);
        };
        if matches.next().is_some() {
            return Ok(None);
        }
        if let Some(id) = list.ids.get(number) {
            // Another copy may already have supplied the exact episode page.
            // Keep the listing unless the page, position and all titles agree.
            let score = self
                .cached_episode_rating(series, id, Some((season, title)))
                .unwrap_or_else(|| rating.clone());
            return Ok(Some((id.clone(), score)));
        }
        // A sparse list can give a unique title without its ID. Ask for the
        // position that OMDb listed, even if the local file numbers it differently.
        let (listed_title, number, listed_score) = (listed_title.clone(), *number, rating.clone());
        let Some(detail) = self.lookup_episode(series, season, number)? else {
            return Ok(None);
        };
        let Some(candidate) = omdb_value(detail.title.as_deref()) else {
            return Ok(None);
        };
        if !lookup::same_season_title(title, candidate)
            || !lookup::same_season_title(&listed_title, candidate)
        {
            return Ok(None);
        }
        let Some(id) = detail.imdb_id.as_ref() else {
            return Ok(None);
        };
        let mut score = detail.imdb_score();
        if score.is_empty() {
            score = listed_score;
        }
        // Remember verified details for duplicate files and for the ID conflict
        // checks on later rows, including sparse rows in other seasons.
        if let Some(Some(list)) = self.season_lengths.get_mut(&(series.to_owned(), season)) {
            list.ids.insert(number, id.clone());
            if let Some((_, _, previous)) = list.titles.iter_mut().find(|(_, at, _)| *at == number)
            {
                previous.clone_from(&score);
            }
        }
        // A sparse listing can be compared with a page only after the
        // numbered lookup above has supplied the missing ID.
        let score = self
            .cached_episode_rating(series, id, Some((season, title)))
            .unwrap_or(score);
        Ok(Some((id.clone(), score)))
    }

    /// After a verified absolute-number lookup, the season lists are cached. The
    /// detail page can fill a blank in a sparse list, but cannot resolve a title
    /// repeated at another position or override a conflicting listed title.
    pub(crate) fn absolute_title_consistent(
        &mut self,
        series: &str,
        number: u32,
        title: &str,
        corroborate_part: Option<(&str, &str)>,
    ) -> bool {
        let Ok(Some((season, position))) = self.overall_episode(series, number) else {
            return false;
        };
        let Some(Some(list)) = self.season_lengths.get(&(series.to_owned(), season)) else {
            return false;
        };
        let consistent = |name: &str| {
            list.titles.iter().all(|(candidate, at, _)| {
                candidate.is_empty()
                    || lookup::same_season_title(name, candidate) == (*at == position)
            })
        };
        if !consistent(title) {
            return false;
        }
        // A bare title can match two numbered parts. Require an explicit
        // listed ID and check both spellings independently before relaxing it.
        corroborate_part.is_none_or(|(detail, id)| {
            list.ids.get(&position).is_some_and(|listed| listed == id)
                && list
                    .titles
                    .iter()
                    .any(|(name, at, _)| *at == position && !name.is_empty())
                && consistent(detail)
        })
    }

    // A season can have a score even when the detail page says N/A.
    // Only reuse the score for this exact episode in this series and season.
    pub(crate) fn cached_episode_score(
        &self,
        key: &(String, u32),
        number: u32,
        id: &str,
    ) -> Option<&str> {
        let list = self.season_lengths.get(key)?.as_ref()?;
        if list.ids.get(&number)? != id {
            return None;
        }
        list.titles
            .iter()
            .find(|(_, at, score)| *at == number && !score.is_empty())
            .map(|(_, _, score)| score.as_str())
    }

    /// A saved page may follow a different order from the file. Use only
    /// the provider's explicit coordinates for that exact page and parent.
    pub(crate) fn cached_episode_position(&self, series: &str, id: &str) -> Option<(u32, u32)> {
        let detail = self.titles_by_id.get(id)?.as_ref()?;
        if !detail.has_type("episode")
            || detail.imdb_id.as_deref()? != id
            || !detail
                .series_id
                .as_deref()?
                .trim()
                .eq_ignore_ascii_case(series.trim())
        {
            return None;
        }
        let season = detail.season.as_deref()?.trim().parse().ok()?;
        let number = detail.episode.as_deref()?.trim().parse().ok()?;
        Some((season, number))
    }

    /// Verify both ways of numbering a file against the final, still valid
    /// season lists. This never makes a request or assumes a missing season
    /// has length zero. A detail page alone cannot establish the offset.
    pub(crate) fn cached_numbering(
        &self,
        series: &str,
        season: Option<u32>,
        number: u32,
        id: &str,
    ) -> Option<imdb_data::VerifiedNumbering> {
        if number == 0 || season.is_some_and(|s| !(1..=MOST_SEASONS).contains(&s)) {
            return None;
        }
        let mut key = (series.to_owned(), 1);
        let mut offset = 0u32;
        let mut last = MOST_SEASONS;
        while key.1 <= last {
            let list = self.season_lengths.get(&key)?.as_ref()?;
            let (length, total) = list.counts;
            if let Some(count) = total {
                last = last.min(count);
            }
            let local = if season.is_some() {
                number
            } else {
                number.checked_sub(offset)?
            };
            if season.map_or(local <= length, |s| key.1 == s) {
                if list.ids.get(&local)? != id
                    || self
                        .cached_episode_position(series, id)
                        .is_some_and(|pos| pos != (key.1, local))
                {
                    return None;
                }
                return Some(imdb_data::VerifiedNumbering {
                    parent: imdb_data::verified_identity(series, "")??,
                    season: key.1,
                    episode: local,
                    absolute: offset.checked_add(local)?,
                });
            }
            // An unidentified finale is too weak to link two different
            // local positions, even if a numbered request was possible.
            list.ids.get(&length)?;
            offset = offset.checked_add(length)?;
            key.1 += 1;
        }
        None
    }

    /// An episode page saved by another lookup can settle a numbered
    /// response only when the parent and the exact provider slot agree.
    pub(crate) fn cached_page_score_at(
        &self,
        series: &str,
        season: u32,
        number: u32,
        id: &str,
    ) -> Option<String> {
        if self.cached_episode_position(series, id)? != (season, number) {
            return None;
        }
        let rating = self.titles_by_id.get(id)?.as_ref()?.imdb_score();
        (!rating.is_empty()).then_some(rating)
    }

    /// Returns true only when this pass actually requested a new listing.
    pub(crate) fn load_score_season(
        &mut self,
        series: &str,
        season: u32,
    ) -> Result<bool, OmdbError> {
        if self
            .requested_seasons
            .contains(&(series.to_owned(), season))
        {
            return Ok(false);
        }
        self.season_length(series, season).map(|_| true)
    }

    // A saved absolute page does not itself trigger season requests. If
    // another copy asks about the same page by season, check its slot
    // first, then only the earlier boundaries needed to verify the offset.
    pub(crate) fn load_numbering(
        &mut self,
        series: &str,
        season: u32,
        number: u32,
        id: &str,
        absolute: u32,
    ) -> Result<bool, OmdbError> {
        if !(1..=MOST_SEASONS).contains(&season)
            || number == 0
            || absolute.checked_sub(number).is_none_or(|n| n < season - 1)
            || self
                .cached_episode_position(series, id)
                .is_some_and(|pos| pos != (season, number))
        {
            return Ok(false);
        }
        let mut requested = self.load_score_season(series, season)?;
        let mut key = (series.to_owned(), season);
        if self
            .season_lengths
            .get(&key)
            .and_then(Option::as_ref)
            .and_then(|list| list.ids.get(&number))
            .is_none_or(|listed| listed != id)
        {
            return Ok(requested);
        }
        let mut remaining = absolute - number;
        for prior in 1..season {
            if remaining < season - prior {
                break;
            }
            requested |= self.load_score_season(series, prior)?;
            key.1 = prior;
            let Some(Some(list)) = self.season_lengths.get(&key) else {
                break;
            };
            let (length, total) = list.counts;
            if total.is_some_and(|last| last < season)
                || !list.ids.contains_key(&length)
                || length > remaining
            {
                break;
            }
            remaining -= length;
        }
        Ok(requested)
    }

    /// Complete an empty rating from the other response, without another request.
    /// A title match uses the provider's listed slot, which can differ from the file.
    pub(crate) fn cached_episode_rating(
        &self,
        series: &str,
        id: &str,
        title_match: Option<(u32, &str)>,
    ) -> Option<String> {
        let (season, number) = self.cached_episode_position(series, id)?;
        let key = (provider_imdb_id(series)?, season);
        let Some((requested_season, title)) = title_match else {
            return self
                .cached_episode_score(&key, number, id)
                .map(str::to_owned);
        };
        let list = self.season_lengths.get(&key)?.as_ref()?;
        if requested_season != season || list.ids.get(&number)? != id {
            return None;
        }
        let (listed, _, _) = list.titles.iter().find(|(_, at, _)| *at == number)?;
        let detail = self.titles_by_id.get(id)?.as_ref()?;
        let name = detail.title.as_deref()?;
        use crate::Core::lookup::same_season_title;
        if !same_season_title(title, listed)
            || !same_season_title(title, name)
            || !same_season_title(listed, name)
        {
            return None;
        }
        let score = detail.imdb_score();
        (!score.is_empty()).then_some(score)
    }

    fn lookup_episode(
        &mut self,
        series_imdb_id: &str,
        season: u32,
        episode: u32,
    ) -> Result<Option<OmdbTitleResponse>, OmdbError> {
        let season_text = season.to_string();
        let episode_text = episode.to_string();
        let params = [
            ("i", series_imdb_id),
            ("Season", season_text.as_str()),
            ("Episode", episode_text.as_str()),
        ];
        match self.get_reply::<OmdbTitleResponse>(&self.url(&params)?) {
            Ok(ep) if is_the_series(&ep, series_imdb_id) => Ok(None),
            Ok(mut ep) => {
                let id = ep
                    .imdb_id
                    .as_deref()
                    .and_then(provider_imdb_id)
                    .ok_or_else(|| {
                        OmdbError::InvalidRecord("OMDb returned an invalid episode ID".into())
                    })?;
                let key = (series_imdb_id.to_owned(), season);
                self.check_season_ids(series_imdb_id, season, |other| other == id)?;
                // A sparse list may omit the requested position's own ID,
                // yet still assign the returned ID to a different episode.
                if self
                    .season_lengths
                    .get(&key)
                    .and_then(Option::as_ref)
                    .is_some_and(|list| match list.ids.get(&episode) {
                        Some(listed) => *listed != id,
                        None => list.ids.values().any(|listed| *listed == id),
                    })
                {
                    self.season_lengths.remove(&key);
                    return Err(OmdbError::InvalidRecord(
                        "OMDb changed the episode ID from its season list".into(),
                    ));
                }
                let parent_conflicts = omdb_value(ep.series_id.as_deref())
                    .is_some_and(|id| !id.eq_ignore_ascii_case(series_imdb_id));
                let kind_conflicts = omdb_value(ep.media_type.as_deref())
                    .is_some_and(|kind| !kind.eq_ignore_ascii_case("episode"));
                if id == series_imdb_id
                    || parent_conflicts
                    || kind_conflicts
                    || ep
                        .season
                        .as_deref()
                        .and_then(|s| s.trim().parse::<u32>().ok())
                        != Some(season)
                    || ep
                        .episode
                        .as_deref()
                        .and_then(|e| e.trim().parse::<u32>().ok())
                        != Some(episode)
                {
                    return Err(OmdbError::InvalidRecord(
                        "OMDb returned an inconsistent episode".into(),
                    ));
                }
                if ep.imdb_score().is_empty()
                    && let Some(score) = self.cached_episode_score(&key, episode, &id)
                {
                    ep.imdb_rating = Some(score.to_owned());
                }
                ep.imdb_id = Some(id);
                Ok(Some(ep))
            }
            Err(OmdbError::NotFound(_)) => Ok(None),
            Err(err) => Err(err),
        }
    }

    /// Resolves full Movie or TV Series + Episode metadata for a parsed file.
    ///
    /// A definitive "no match" still returns `Ok` (an unmatched record stamped with `now`, so it
    /// is not re-queried until the retry window passes). Fatal, transient, and cancelled lookups
    /// return `Err` so the caller can keep the file for a later scan.
    pub fn resolve_media_record(
        &mut self,
        parsed: &ParsedMediaFilename,
        facts: FileFacts,
        now: u64,
    ) -> Result<(AxonCatalogRecord, Option<(String, SeriesInfo)>), OmdbError> {
        self.require_key()?;

        if let Some(episode) = parsed.episode {
            let Some(series) = self.lookup_series(&parsed.title, parsed.year.as_deref())? else {
                return Ok((unmatched_record(parsed, facts, now), None));
            };
            let series_id = series.imdb_id.clone().unwrap_or_default();
            let position = match parsed.aired() {
                None => Some((parsed.season, episode)),
                Some(_) if series_id.is_empty() => None,
                Some(day) => self
                    .aired_on(
                        &series_id,
                        parsed.season,
                        day,
                        parsed.episode_title.as_deref(),
                    )?
                    .map(|(season, episode)| (Some(season), episode)),
            };
            // Many shows can share the name of a daily one. Only the day confirms this one.
            let Some((season, episode)) = position else {
                return Ok((unmatched_record(parsed, facts, now), None));
            };
            let episode_data = if series_id.is_empty() {
                None
            } else {
                self.episode_by_number(&series_id, season, episode)?
            };
            let record = series_record(
                &series,
                episode_data.as_ref(),
                parsed,
                season,
                episode,
                facts,
                now,
            );
            let info = match &record {
                AxonCatalogRecord::TvSeriesEpisode {
                    show_name,
                    year_display,
                    details,
                    series_plot,
                    series_imdb_rating,
                    ..
                } if !series_id.is_empty() => Some((
                    series_id,
                    SeriesInfo {
                        show_name: show_name.clone(),
                        year_display: year_display.clone(),
                        poster_url: details.poster_url.clone(),
                        plot: series_plot.clone(),
                        imdb_rating: series_imdb_rating.clone(),
                    },
                )),
                _ => None,
            };
            return Ok((record, info));
        }

        match self.find_title(&parsed.title, parsed.year.as_deref(), "movie")? {
            Some(movie) => Ok((movie_record(&movie, parsed, facts, now), None)),
            None => Ok((unmatched_record(parsed, facts, now), None)),
        }
    }

    /// IMDb's data for a movie another service identified, by its IMDb ID: its rating, runtime,
    /// genres, director, plot, and poster (each empty when OMDb has none). Cached for the
    /// client's lifetime; `Ok(None)` when OMDb does not know the ID.
    pub fn title_details(&mut self, imdb_id: &str) -> Result<Option<ExtendedDetails>, OmdbError> {
        self.require_key()?;
        let Some(id) = normalize_imdb_id(imdb_id) else {
            return Ok(None);
        };
        let title = self
            .movie_by_imdb_id(&id)
            .map_err(IdLookupError::into_error)?;
        Ok(title.as_ref().map(details_from))
    }

    /// The title a movie's own IMDb ID stands for. IMDb lists some movies as an episode (a
    /// Christmas special) or a series (a miniseries in several files): under its own ID, that is
    /// still the same title.
    fn movie_by_imdb_id(
        &mut self,
        imdb_id: &str,
    ) -> Result<Option<OmdbTitleResponse>, IdLookupError> {
        let title = self.checked_title_by_id(imdb_id, None)?;
        if title.as_ref().is_some_and(|title| {
            !["movie", "episode", "series"]
                .iter()
                .any(|kind| title.has_type(kind))
        }) {
            return Err(IdLookupError::Conflict(OmdbError::InvalidRecord(
                "OMDb returned a different kind of title".into(),
            )));
        }
        Ok(title)
    }

    /// Return only the genre of a movie, with the reason a lookup failed.
    pub(crate) fn movie_genre(&mut self, imdb_id: &str) -> Result<Option<String>, IdLookupError> {
        self.require_key().map_err(IdLookupError::Request)?;
        if !imdb_data::valid_title_id(imdb_id) {
            return Err(IdLookupError::Conflict(OmdbError::InvalidRecord(
                "Invalid stored movie identity".into(),
            )));
        }
        Ok(self
            .movie_by_imdb_id(imdb_id)?
            .and_then(|title| title.genre))
    }

    pub(crate) fn series_details(
        &mut self,
        imdb_id: &str,
    ) -> Result<Option<ExtendedDetails>, OmdbError> {
        self.details_for_kind(imdb_id, "series")
    }

    /// Check the exact episode and any known parent without assuming agreement on numbering.
    fn episode_by_id(
        &mut self,
        episode: &str,
        series: Option<&str>,
    ) -> Result<Option<OmdbTitleResponse>, OmdbError> {
        self.require_key()?;
        let id = provider_imdb_id(episode)
            .filter(|id| series.is_none_or(|s| !id.eq_ignore_ascii_case(s.trim())))
            .ok_or_else(|| OmdbError::InvalidRecord("Invalid stored episode identity".into()))?;
        let Some(title) = self.title_by_imdb_id(&id, Some("episode"))? else {
            return Ok(None);
        };
        if let Some(parent) = omdb_value(title.series_id.as_deref())
            && (provider_imdb_id(parent).is_none()
                || id.eq_ignore_ascii_case(parent)
                || series.is_some_and(|s| !parent.eq_ignore_ascii_case(s.trim())))
        {
            self.titles_by_id.remove(&id);
            return Err(OmdbError::InvalidRecord(
                "OMDb returned an episode of another series".into(),
            ));
        }
        Ok(Some(title))
    }

    /// Read only the selected episode’s rating, regardless of provider numbering.
    pub(crate) fn episode_rating_by_id(
        &mut self,
        episode: &str,
        series: &str,
    ) -> Result<String, OmdbError> {
        let parent = (!series.is_empty()).then_some(series);
        let Some(title) = self.episode_by_id(episode, parent)? else {
            return Ok(String::new());
        };
        // A direct episode lookup must not infer a missing parent or
        // substitute the local file's position for the provider's order.
        let score = title.imdb_score();
        if score.is_empty()
            && let Some(series) = parent
            && let Some(id) = title.imdb_id.as_deref()
            && let Some(listed) = self.cached_episode_rating(series, id, None)
        {
            return Ok(listed);
        }
        Ok(score)
    }

    fn details_for_kind(
        &mut self,
        imdb_id: &str,
        kind: &str,
    ) -> Result<Option<ExtendedDetails>, OmdbError> {
        self.require_key()?;
        let Some(id) = normalize_imdb_id(imdb_id) else {
            return Ok(None);
        };
        Ok(self
            .title_by_imdb_id(&id, Some(kind))?
            .as_ref()
            .map(details_from))
    }

    /// The poster URL OMDb has for an IMDb ID (a movie or a series), for titles catalogued before
    /// posters were stored. `Ok(None)` when OMDb has no poster for it or does not know the ID.
    pub fn fetch_poster_url(&self, imdb_id: &str) -> Result<Option<String>, OmdbError> {
        self.require_key()?;
        let Some(id) = normalize_imdb_id(imdb_id) else {
            return Ok(None);
        };
        match self.get_reply::<OmdbTitleResponse>(&self.url(&[("i", id.as_str())])?) {
            Ok(title)
                if title.poster.is_none()
                    || title
                        .imdb_id
                        .as_deref()
                        .is_some_and(|returned| !returned.trim().eq_ignore_ascii_case(&id)) =>
            {
                Err(OmdbError::InvalidRecord(
                    "OMDb returned an incomplete or inconsistent poster response".into(),
                ))
            }
            Ok(title) => Ok(Some(clean_omdb_field(title.poster)).filter(|url| !url.is_empty())),
            Err(OmdbError::NotFound(_)) => Ok(None),
            Err(err) => Err(err),
        }
    }

    /// Verifies the identity and kind before applying a selection to an entire show.
    pub fn require_series_id(&mut self, imdb_id: &str) -> Result<(), String> {
        self.require_key().map_err(|err| err.to_string())?;
        let id = normalize_imdb_id(imdb_id).ok_or_else(|| "Invalid IMDb title ID".to_string())?;
        let record = self
            .title_by_imdb_id(&id, None)
            .map_err(|err| err.to_string())?;
        if record.is_some_and(|series| series.has_type("series")) {
            Ok(())
        } else {
            Err(format!("{id} does not identify a series on OMDb."))
        }
    }

    /// Re-fetches a record by an explicit IMDb ID (or pasted IMDb URL) for Fix Match.
    ///
    /// - a movie ID becomes a Movie record;
    /// - an episode ID becomes that episode, with its series fetched for the show name and years;
    /// - a series ID needs season and episode numbers from the filename, otherwise the user is
    ///   asked for the episode's own ID instead of silently guessing S1E1;
    /// - anything else (games, etc.) is refused.
    ///
    /// The result is marked `manual_match` so later scans keep it.
    pub fn fetch_by_imdb_id(
        &mut self,
        raw_id: &str,
        parsed: &ParsedMediaFilename,
        facts: FileFacts,
        now: u64,
    ) -> Result<AxonCatalogRecord, String> {
        self.require_key().map_err(|e| e.to_string())?;
        let imdb_id = normalize_imdb_id(raw_id).ok_or_else(|| {
            format!(
                "'{}' is not an IMDb title ID (expected tt followed by 7–10 digits).",
                raw_id.trim()
            )
        })?;
        let data = self
            .title_by_imdb_id(&imdb_id, None)
            .map_err(|err| err.to_string())?
            .ok_or_else(|| format!("OMDb has no title with ID {imdb_id}."))?;
        let media_type = data
            .media_type
            .as_deref()
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase();

        let mut record = match media_type.as_str() {
            "movie" => movie_record(&data, parsed, facts, now),
            "series" => {
                let Some(episode) = parsed.episode else {
                    return Err(format!(
                        "{imdb_id} is a series, but this file has no episode number. \
                         Enter the episode's own IMDb ID instead."
                    ));
                };
                let title = parsed.episode_title.as_deref();
                let listed = match parsed.aired() {
                    Some(day) => self
                        .aired_on(&imdb_id, parsed.season, day, title)
                        .map_err(|e| e.to_string())?,
                    None => None,
                };
                let (season, episode) =
                    listed.map_or((parsed.season, episode), |(season, n)| (Some(season), n));
                let episode_data = self
                    .episode_by_number(&imdb_id, season, episode)
                    .map_err(|e| e.to_string())?;
                series_record(
                    &data,
                    episode_data.as_ref(),
                    parsed,
                    season,
                    episode,
                    facts,
                    now,
                )
            }
            "episode" => {
                // The file's numbers may be precisely what this manual correction replaces.
                let season = data
                    .season
                    .as_deref()
                    .and_then(|s| s.trim().parse::<u32>().ok())
                    .ok_or_else(|| format!("OMDb did not identify the season of {imdb_id}."))?;
                let episode = data
                    .episode
                    .as_deref()
                    .and_then(|e| e.trim().parse::<u32>().ok())
                    .ok_or_else(|| {
                        format!("OMDb did not identify the episode number of {imdb_id}.")
                    })?;
                let series_id = data
                    .series_id
                    .as_deref()
                    .and_then(provider_imdb_id)
                    .ok_or_else(|| format!("OMDb did not identify the series of {imdb_id}."))?;
                if series_id == imdb_id {
                    return Err("OMDb returned the episode as its own series".into());
                }
                let series = self
                    .title_by_imdb_id(&series_id, Some("series"))
                    .map_err(|err| err.to_string())?
                    .ok_or_else(|| {
                        format!("OMDb could not identify the parent series {series_id}.")
                    })?;
                series_record(
                    &series,
                    Some(&data),
                    parsed,
                    Some(season),
                    episode,
                    facts,
                    now,
                )
            }
            _ => {
                return Err(format!(
                    "{imdb_id} does not identify a movie, series or episode."
                ));
            }
        };
        record.set_manual_match(true);
        Ok(record)
    }
}
