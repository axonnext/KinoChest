//! Identifying a video with the services the user has keys for.
//!
//! TV episodes go to TVDb first: it finds the show and the episode (titles, plots, air dates,
//! runtimes, the series poster). Shows TVDb does not know, or every show when it has no key,
//! go to TMDB next, and movies go to TMDB first. OMDb then adds IMDb's rating, links, and genres
//! by the IMDb ID TVDb or TMDB gives, when an OMDb key is set. What neither identifies goes
//! to OMDb alone. A service that refuses its key, or fails three times in a row, is not asked
//! again for the rest of the scan; files it was needed for are tried again on a later scan,
//! including those OMDb alone could not identify while TVDb or TMDB could not be asked.
//!
//! A service that answers, but contradicts itself about a title, has not failed. That title
//! counts as not found, its other files do not ask again in the same scan, and the asking goes
//! on with the next title.

use crate::Core::{
    air_date::AirDate,
    imdb_data,
    models::{self, AxonCatalogRecord, ExtendedDetails},
    omdb::{
        self, EpisodeRef, FileFacts, OmdbClient, OmdbEnrichment, OmdbError, SeriesInfo,
        comparable_title, imdb_title_url, unmatched_record,
    },
    parser::{self, ParsedMediaFilename},
    replies::Failures,
    scores,
    tmdb::{
        TmdbClient, TmdbEpisode, TmdbError, TmdbFound, TmdbMovie, TmdbRef, TmdbShow, TmdbToken,
    },
    tvdb::{TvdbClient, TvdbCredentials, TvdbEpisode, TvdbError, TvdbSeries, TvdbShowRef},
};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

/// Maximum cached episodes per scan for which to look up a missing native cross-reference.
pub const NATIVE_BACKFILL_LIMIT: usize = 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NativeEpisodeSource {
    Tvdb {
        show: Option<u64>,
        id: u64,
        season: Option<u32>,
        number: u32,
    },
    Tmdb {
        show: Option<u64>,
        id: u64,
        season: Option<u32>,
        number: u32,
    },
}

/// The provider identity and last completed IMDb ID check copied at scan start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeEpisode {
    source: NativeEpisodeSource,
    series_imdb: String,
    episode_title: String,
    manual: bool,
    last_lookup: u64,
    checked: u64,
}

impl NativeEpisode {
    pub fn from_record(record: &AxonCatalogRecord) -> Option<Self> {
        let AxonCatalogRecord::TvSeriesEpisode {
            series_tvdb_id,
            episode_tvdb_id,
            series_tmdb_id,
            episode_tmdb_id,
            series_imdb_id,
            series_imdb_url,
            episode_imdb_id,
            episode_imdb_url,
            season_number,
            episode_number,
            episode_name,
            ..
        } = record
        else {
            return None;
        };
        let positive = models::native_id;
        let source = if let Some(id) = positive(episode_tvdb_id) {
            NativeEpisodeSource::Tvdb {
                show: positive(series_tvdb_id),
                id,
                season: *season_number,
                number: *episode_number,
            }
        } else {
            NativeEpisodeSource::Tmdb {
                // A saved TMDB episode can still be corroborated through its IMDb
                // series and title even when the native show ID is missing.
                show: positive(series_tmdb_id),
                id: positive(episode_tmdb_id)?,
                season: *season_number,
                number: *episode_number,
            }
        };
        let series = imdb_data::verified_identity(series_imdb_id, series_imdb_url)?;
        let episode = imdb_data::verified_identity(episode_imdb_id, episode_imdb_url)?;
        // An imported bare ID may be padded or uppercase. A page alone
        // can still gain its matching field from the native provider.
        if !scores::missing(episode_imdb_id) && episode != series {
            return None;
        }
        Some(Self {
            source,
            series_imdb: series.map(imdb_data::title_id).unwrap_or_default(),
            episode_title: episode_name.clone(),
            manual: record.is_manual_match(),
            last_lookup: record.last_lookup_unix_secs(),
            checked: record.imdb_listed_unix_secs(),
        })
    }

    pub fn last_checked(&self) -> u64 {
        self.checked
    }

    pub fn due(&self, now: u64) -> bool {
        self.checked == 0
            || self.checked > now
            || now - self.checked >= imdb_data::LISTING_STANDS_SECS
    }

    pub fn apply_to(&self, record: &mut AxonCatalogRecord, id: Option<&str>, checked: u64) -> bool {
        if Self::from_record(record).as_ref() != Some(self) {
            return false;
        }
        // A rejected cross-reference must not delay a later valid lookup.
        if let Some(id) = id {
            if !record.set_episode_imdb_id(id) {
                return false;
            }
            record.set_imdb_listed_unix_secs(checked);
            return true;
        }
        record.set_imdb_listed_unix_secs(checked)
    }
}

/// What looking a file up gave.
#[derive(Debug, Clone, PartialEq)]
pub enum Looked {
    /// A record to store: identified, or a definitive "no match" stamped with the lookup time.
    /// The second part is what was learned about the series, keyed by its group key (see
    /// `AxonCatalogRecord::series_group_key`), for the show's other episodes.
    Found(Box<AxonCatalogRecord>, Option<(String, SeriesInfo)>),
    /// No service could be asked now (no key for this kind of file, or the services it needs
    /// failed earlier in this scan): look it up again on a later scan.
    Later,
    Cancelled,
}

/// Whether a service can still be asked in this scan, and why not.
#[derive(Debug, Default)]
struct Service {
    configured: bool,
    given_up: bool,
    failures: Failures,
    /// Titles that it contradicts itself about, and how.
    contradictory: HashMap<String, String>,
    /// The first problem met, or the one that made the scan give the service up.
    problem: Option<String>,
}

impl Service {
    fn new(configured: bool) -> Self {
        Self {
            configured,
            ..Self::default()
        }
    }

    fn usable(&self) -> bool {
        self.configured && !self.given_up
    }

    /// Whether the service can be asked about `title`. A title that it stumbled over again and
    /// again waits for the next scan.
    fn can_ask(&self, title: &str) -> bool {
        self.usable() && !self.failures.only_about(title)
    }

    fn succeeded(&mut self) {
        self.failures.clear();
    }

    /// The service could not be reached, or did not answer.
    fn failed(&mut self, title: &str, fatal: bool, message: String) {
        self.given_up |= self.failures.add(title) || fatal;
        if self.problem.is_none() || fatal {
            self.problem = Some(message);
        }
    }

    /// The service answered, but contradicts itself about `title`. Other files of this title
    /// would only get the same answer in this scan.
    fn contradicted(&mut self, title: &str, message: String) {
        self.succeeded();
        self.contradictory.insert(title.to_owned(), message);
    }

    fn contradicts(&self, title: &str) -> bool {
        self.contradictory.contains_key(title)
    }
}

/// What a file asks a service about, the same for every file of that film or show. A number
/// without a season is counted through the lists of the show's seasons, so such files are a
/// title of their own.
fn title_of(parsed: &ParsedMediaFilename) -> String {
    let kind = match (parsed.episode, parsed.season) {
        (None, _) => "film",
        (Some(_), Some(_)) => "show by season",
        (Some(_), None) => "show",
    };
    let year = parsed.year.as_deref().unwrap_or_default().trim();
    format!("{kind}: {} ({year})", parsed.title.trim().to_lowercase())
}

/// What asking one service gave, for [`Lookup::resolve`].
enum Asked<T> {
    Found(T),
    /// A definitive "no such title".
    No,
    /// The service has a key but could not answer (it failed, or was given up earlier).
    Missed,
    /// Not configured: nothing to ask.
    Skipped,
    Cancelled,
}

/// The lookup was cancelled.
struct Cancelled;

/// What asking OMDb for an episode's own rating gave (see [`Lookup::episode_rating_for`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OwnRating {
    /// IMDb's rating for the episode itself: empty when it has none, or OMDb does not know it.
    Found(String),
    /// Evidence for a score in this scan only. A numbered lookup cannot pin a page.
    Numbered(String, String),
    Identified(String, String),
    /// OMDb cannot be asked now (it failed, or was given up in this scan).
    Later,
    Cancelled,
}

/// One scan's (or one Fix Match's) lookups.
pub struct Lookup {
    omdb: OmdbClient,
    tvdb: TvdbClient,
    tmdb: TmdbClient,
    confirmed_series: Option<(u64, String)>,
    native_backfill_left: usize,
    omdb_state: Service,
    try_tvdb_episode_ids: bool,
    try_tmdb_episode_ids: bool,
    tvdb_state: Service,
    tmdb_state: Service,
}

impl Lookup {
    pub fn new(
        omdb_key: String,
        tvdb: TvdbCredentials,
        tmdb: TmdbToken,
        cancel: Option<Arc<AtomicBool>>,
    ) -> Self {
        let omdb = OmdbClient::new(omdb_key, cancel.clone());
        let omdb_state = Service::new(omdb.has_api_key());
        let tvdb_state = Service::new(tvdb.is_set());
        let tmdb_state = Service::new(tmdb.is_set());
        Self {
            omdb,
            tvdb: TvdbClient::new(tvdb, cancel.clone()),
            tmdb: TmdbClient::new(tmdb, cancel),
            omdb_state,
            confirmed_series: None,
            native_backfill_left: NATIVE_BACKFILL_LIMIT,
            try_tvdb_episode_ids: true,
            try_tmdb_episode_ids: true,
            tvdb_state,
            tmdb_state,
        }
    }

    #[cfg(test)]
    pub(crate) fn with_clients(omdb: OmdbClient, tvdb: TvdbClient, tmdb: TmdbClient) -> Self {
        Self {
            confirmed_series: None,
            native_backfill_left: NATIVE_BACKFILL_LIMIT,
            try_tvdb_episode_ids: true,
            try_tmdb_episode_ids: true,
            omdb_state: Service::new(omdb.has_api_key()),
            tvdb_state: Service::new(tvdb.has_credentials()),
            tmdb_state: Service::new(tmdb.has_token()),
            omdb,
            tvdb,
            tmdb,
        }
    }

    /// Whether any service has a key.
    pub fn has_any_key(&self) -> bool {
        self.omdb_state.configured || self.tvdb_state.configured || self.tmdb_state.configured
    }

    /// Whether an OMDb key is set (titles waiting for their IMDb data need one).
    pub fn has_omdb_key(&self) -> bool {
        self.omdb_state.configured
    }

    /// Whether any service with a key can still be asked in this scan.
    pub fn any_usable(&self) -> bool {
        self.omdb_state.usable() || self.tvdb_state.usable() || self.tmdb_state.usable()
    }

    /// Whether OMDb has a key and can still be asked in this scan.
    pub fn omdb_usable(&self) -> bool {
        self.omdb_state.usable()
    }

    pub fn movie_usable(&self) -> bool {
        self.omdb_state.usable() || self.tmdb_state.usable()
    }

    pub fn native_episode_usable(&self, asked: &NativeEpisode) -> bool {
        let enabled = match asked.source {
            NativeEpisodeSource::Tvdb { .. } => {
                self.try_tvdb_episode_ids && self.tvdb_state.usable()
            }
            NativeEpisodeSource::Tmdb { show, .. } => {
                show.is_some() && self.try_tmdb_episode_ids && self.tmdb_state.usable()
            }
        };
        enabled && self.native_backfill_left > 0
    }

    /// Checks the saved native identity for a missing IMDb ID, including user-pinned matches.
    /// The outer option distinguishes a deferred lookup from a completed native lookup.
    pub fn native_episode_id(
        &mut self,
        asked: &NativeEpisode,
    ) -> Result<Option<Option<String>>, String> {
        if !self.native_episode_usable(asked) {
            return Ok(None);
        }
        self.native_backfill_left -= 1;
        let answer = match asked.source {
            NativeEpisodeSource::Tvdb { show, id, .. } => match self.tvdb.episode_imdb_id(show, id)
            {
                Ok(id) => id,
                Err(TvdbError::InvalidRecord(_)) => None,
                Err(TvdbError::Cancelled) => return Err("Cancelled".into()),
                Err(_) => {
                    self.try_tvdb_episode_ids = false;
                    return Ok(None);
                }
            },
            NativeEpisodeSource::Tmdb { show: None, .. } => return Ok(None),
            NativeEpisodeSource::Tmdb {
                show: Some(show),
                id,
                season,
                number,
            } => {
                let lookup = (|| {
                    let Some(series) = self.tmdb.show(show)? else {
                        return Ok(None);
                    };
                    let native = self.tmdb.episode(&series, season, number)?;
                    let Some(native) = native.filter(|episode| episode.id == id) else {
                        return Ok(None);
                    };
                    self.tmdb
                        .episode_imdb_id(show, native.season, native.number, id)
                })();
                match lookup {
                    Ok(id) => id,
                    Err(TmdbError::InvalidRecord(_)) => None,
                    Err(TmdbError::Cancelled) => return Err("Cancelled".into()),
                    Err(_) => {
                        self.try_tmdb_episode_ids = false;
                        return Ok(None);
                    }
                }
            }
        };
        Ok(Some(answer.filter(|id| id != &asked.series_imdb)))
    }

    /// IMDb's rating for the episode itself. Use its IMDb ID when known, otherwise
    /// locate it within the parent series and check the provider title when available.
    pub fn episode_rating_for(
        &mut self,
        series_imdb_id: &str,
        season: Option<u32>,
        episode: u32,
        expected_title: Option<&str>,
        expected_id: Option<&str>,
    ) -> OwnRating {
        // A pinned episode can use a different numbering system from OMDb.
        // Prefer its own verified identity to a title or position in the series.
        if let Some(id) = expected_id {
            let show = if series_imdb_id.is_empty() {
                id
            } else {
                series_imdb_id
            };
            if !self.omdb_state.can_ask(show) {
                return OwnRating::Later;
            }
            return match self.omdb.episode_rating_by_id(id, series_imdb_id) {
                Ok(rating) => {
                    self.omdb_state.succeeded();
                    OwnRating::Found(rating)
                }
                Err(OmdbError::Cancelled) => OwnRating::Cancelled,
                Err(OmdbError::InvalidRecord(_)) => {
                    self.omdb_state.succeeded();
                    OwnRating::Later
                }
                Err(err) => {
                    let fatal = matches!(err, OmdbError::Fatal(_));
                    self.omdb_state.failed(show, fatal, err.to_string());
                    OwnRating::Later
                }
            };
        }
        if let (Some(title), Some(season)) = (expected_title, season)
            && self.omdb_state.usable()
        {
            let list = format!("{series_imdb_id}, season {season}");
            if self.omdb_state.contradicts(&list) || !self.omdb_state.can_ask(series_imdb_id) {
                return OwnRating::Later;
            }
            match self.omdb.season_match(series_imdb_id, season, title) {
                Ok(Some((id, score))) => {
                    self.omdb_state.succeeded();
                    return OwnRating::Identified(id, score);
                }
                Ok(None) => return OwnRating::Later,
                Err(OmdbError::Cancelled) => return OwnRating::Cancelled,
                Err(err @ OmdbError::InvalidRecord(_)) => {
                    self.omdb_state.contradicted(&list, err.to_string());
                    return OwnRating::Later;
                }
                Err(err) => {
                    let fatal = matches!(err, OmdbError::Fatal(_));
                    self.omdb_state
                        .failed(series_imdb_id, fatal, err.to_string());
                    return OwnRating::Later;
                }
            }
        }
        match self.imdb_episode_data(series_imdb_id, EpisodeRef::Numbered(season, episode)) {
            Ok((Some(found), _)) => {
                let Some(title) = expected_title else {
                    // Number-only corrections must leave a pinned match unlinked.
                    if imdb_data::valid_title_id(&found.episode_imdb_id)
                        && found.episode_imdb_id != series_imdb_id
                    {
                        return OwnRating::Numbered(
                            found.episode_imdb_id,
                            found.details.imdb_rating,
                        );
                    }
                    return OwnRating::Found(found.details.imdb_rating);
                };
                // An absolute number was resolved against OMDb's season lists.
                // Preserve a corroborated ID even when only IMDb's dataset has the score.
                let detail = found.episode_title.as_str();
                let id = found.episode_imdb_id.as_str();
                let different_part_label = !same_episode_title(title, detail);
                if imdb_data::valid_title_id(id)
                    && id != series_imdb_id
                    && (!different_part_label || same_season_title(title, detail))
                    && self.omdb.absolute_title_consistent(
                        series_imdb_id,
                        episode,
                        title,
                        different_part_label.then_some((detail, id)),
                    )
                {
                    OwnRating::Identified(found.episode_imdb_id, found.details.imdb_rating)
                } else {
                    OwnRating::Later
                }
            }
            Ok((None, _)) => OwnRating::Later,
            Err(Cancelled) => OwnRating::Cancelled,
        }
    }

    pub(crate) fn cached_episode_season(&self, series: &str, id: &str) -> Option<u32> {
        self.omdb
            .cached_episode_position(series, id)
            .map(|(season, _)| season)
    }

    /// Missing scores are checked after regular lookups so they can share
    /// existing replies and never consume quota ahead of new matches.
    pub(crate) fn load_score_season(&mut self, series: &str, season: u32) -> Result<(), ()> {
        if self.omdb_state.can_ask(series) {
            let reply = self.omdb.load_score_season(series, season);
            self.note_listing(series, reply)?;
        }
        Ok(())
    }

    pub(crate) fn load_numbering(
        &mut self,
        series: &str,
        season: u32,
        number: u32,
        id: &str,
        absolute: u32,
    ) -> Result<(), ()> {
        if self.omdb_state.can_ask(series) {
            let reply = self
                .omdb
                .load_numbering(series, season, number, id, absolute);
            self.note_listing(series, reply)?;
        }
        Ok(())
    }

    fn note_listing(&mut self, series: &str, reply: Result<bool, OmdbError>) -> Result<(), ()> {
        match reply {
            // The client itself asks for each list only once.
            Ok(true) | Err(OmdbError::InvalidRecord(_)) => self.omdb_state.succeeded(),
            Ok(false) => {}
            Err(OmdbError::Cancelled) => return Err(()),
            Err(err) => {
                let fatal = matches!(err, OmdbError::Fatal(_));
                self.omdb_state.failed(series, fatal, err.to_string());
            }
        }
        Ok(())
    }

    pub(crate) fn cached_page_score_at(
        &self,
        series: &str,
        season: u32,
        number: u32,
        id: &str,
    ) -> Option<String> {
        self.omdb.cached_page_score_at(series, season, number, id)
    }

    /// Only a match at the file's own position may establish an equivalent
    /// number in the other scheme. A title in a different order cannot.
    pub(crate) fn cached_numbering(
        &self,
        series: &str,
        season: Option<u32>,
        number: u32,
        id: &str,
    ) -> Option<imdb_data::VerifiedNumbering> {
        self.omdb.cached_numbering(series, season, number, id)
    }

    /// Only the same episode ID at this exact position can supply a score.
    pub(crate) fn listed_episode_score(
        &self,
        series: &str,
        season: u32,
        episode: u32,
        id: &str,
    ) -> Option<&str> {
        self.omdb
            .cached_episode_score(&(series.to_owned(), season), episode, id)
    }

    /// The other response may have arrived later in this scan.
    pub(crate) fn cached_episode_rating(
        &self,
        series: &str,
        id: &str,
        title_match: Option<(u32, &str)>,
    ) -> Option<String> {
        self.omdb.cached_episode_rating(series, id, title_match)
    }

    /// What went wrong with OMDb in this scan, if anything.
    pub fn omdb_problem(&self) -> Option<&str> {
        self.omdb_state.problem.as_deref()
    }

    /// What went wrong with TVDb in this scan, if anything.
    pub fn tvdb_problem(&self) -> Option<&str> {
        self.tvdb_state.problem.as_deref()
    }

    /// What went wrong with TMDB in this scan, if anything.
    pub fn tmdb_problem(&self) -> Option<&str> {
        self.tmdb_state.problem.as_deref()
    }

    /// Identifies one file.
    pub fn resolve(&mut self, parsed: &ParsedMediaFilename, facts: FileFacts, now: u64) -> Looked {
        let title = title_of(parsed);
        let mut said_no = false;
        let mut missed = false;
        if let Some(episode) = parsed.episode {
            // Many shows can share the name of a daily one, or of someone's own recordings.
            // Only the day confirms the show.
            let day = parsed.aired();
            match self.ask_tvdb(&title, parsed) {
                Asked::Found(series) => match on_tvdb(&series, parsed) {
                    Some(parsed) => {
                        let episode = parsed.episode.unwrap_or(episode);
                        return self.episode_from_tvdb(&series, episode, &parsed, facts, now);
                    }
                    None => said_no = true,
                },
                Asked::No => said_no = true,
                Asked::Missed => missed = true,
                Asked::Skipped => {}
                Asked::Cancelled => return Looked::Cancelled,
            }
            let show = self.ask_tmdb(&title, |tmdb| {
                tmdb.find_show(&parsed.title, parsed.year.as_deref())
            });
            let show = match (show, day) {
                (Asked::Found(show), Some(day)) => match self.day_on_tmdb(&show, parsed, day) {
                    Asked::Found((season, episode)) => {
                        Asked::Found((show, parsed.at(season, episode)))
                    }
                    Asked::No => Asked::No,
                    Asked::Missed => Asked::Missed,
                    Asked::Skipped => Asked::Skipped,
                    Asked::Cancelled => Asked::Cancelled,
                },
                (Asked::Found(show), None) => Asked::Found((show, parsed.clone())),
                (Asked::No, _) => Asked::No,
                (Asked::Missed, _) => Asked::Missed,
                (Asked::Skipped, _) => Asked::Skipped,
                (Asked::Cancelled, _) => Asked::Cancelled,
            };
            match show {
                Asked::Found((show, parsed)) => {
                    let looked = self.episode_from_tmdb(
                        &show,
                        parsed.season,
                        parsed.episode.unwrap_or(episode),
                        None,
                        &parsed,
                        facts.clone(),
                        now,
                    );
                    match looked {
                        Ok(looked) => return looked,
                        // TMDB contradicts itself about the season.
                        Err(_) => said_no = true,
                    }
                }
                Asked::No => said_no = true,
                Asked::Missed => missed = true,
                Asked::Skipped => {}
                Asked::Cancelled => return Looked::Cancelled,
            }
        } else {
            let movie = self.ask_tmdb(&title, |tmdb| {
                tmdb.find_movie(&parsed.title, parsed.year.as_deref())
            });
            match movie {
                Asked::Found(movie) => return self.movie_from_tmdb(&movie, parsed, facts, now),
                Asked::No => said_no = true,
                Asked::Missed => missed = true,
                Asked::Skipped => {}
                Asked::Cancelled => return Looked::Cancelled,
            }
        }

        // A definitive "no such title" stands when nothing else could not be asked: the file
        // waits for the usual retry window instead of being asked about on every scan.
        let no_match = |facts| {
            if missed {
                Looked::Later
            } else {
                Looked::Found(Box::new(unmatched_record(parsed, facts, now)), None)
            }
        };
        if self.omdb_state.contradicts(&title) {
            return no_match(facts);
        }
        if !self.omdb_state.can_ask(&title) {
            return if said_no && !self.omdb_state.configured {
                no_match(facts)
            } else {
                Looked::Later
            };
        }
        match self.omdb.resolve_media_record(parsed, facts.clone(), now) {
            Ok((record, info)) => {
                self.omdb_state.succeeded();
                if missed && !record.has_match() {
                    // Not the last word: TVDb or TMDB may know the title. Stamped as
                    // unmatched, the file would wait out the retry window after an outage or a
                    // key fixed late.
                    return Looked::Later;
                }
                let info = info.map(|(series_id, info)| (format!("id:{series_id}"), info));
                Looked::Found(Box::new(record), info)
            }
            Err(OmdbError::Cancelled) => Looked::Cancelled,
            Err(err @ OmdbError::InvalidRecord(_)) => {
                // One contradictory episode says nothing about the others of its show. Which
                // series a title is, and the lists a number without a season is counted
                // through, are the same for all of them.
                if parsed.episode.is_some()
                    && parsed.season.is_some()
                    && self
                        .omdb
                        .knows_series(&parsed.title, parsed.year.as_deref())
                {
                    self.omdb_state.succeeded();
                } else {
                    self.omdb_state.contradicted(&title, err.to_string());
                }
                no_match(facts)
            }
            Err(err) => {
                let fatal = matches!(err, OmdbError::Fatal(_));
                self.omdb_state.failed(&title, fatal, err.to_string());
                Looked::Later
            }
        }
    }

    /// TVDb's show for an episode.
    fn ask_tvdb(&mut self, title: &str, parsed: &ParsedMediaFilename) -> Asked<Arc<TvdbSeries>> {
        if !self.tvdb_state.configured {
            return Asked::Skipped;
        }
        if self.tvdb_state.contradicts(title) {
            return Asked::No;
        }
        if !self.tvdb_state.can_ask(title) {
            return Asked::Missed;
        }
        match self.tvdb.find_series(&parsed.title, parsed.year.as_deref()) {
            Ok(found) => {
                self.tvdb_state.succeeded();
                found.map_or(Asked::No, Asked::Found)
            }
            Err(TvdbError::Cancelled) => Asked::Cancelled,
            Err(err @ TvdbError::InvalidRecord(_)) => {
                self.tvdb_state.contradicted(title, err.to_string());
                Asked::No
            }
            Err(err) => {
                let fatal = matches!(err, TvdbError::Fatal(_));
                self.tvdb_state.failed(title, fatal, err.to_string());
                Asked::Missed
            }
        }
    }

    /// TMDB's movie or show for a file.
    fn ask_tmdb<T>(
        &mut self,
        title: &str,
        find: impl FnOnce(&mut TmdbClient) -> Result<Option<T>, TmdbError>,
    ) -> Asked<T> {
        if !self.tmdb_state.configured {
            return Asked::Skipped;
        }
        if self.tmdb_state.contradicts(title) {
            return Asked::No;
        }
        if !self.tmdb_state.can_ask(title) {
            return Asked::Missed;
        }
        let before = self.tmdb.network_requests();
        match find(&mut self.tmdb) {
            Ok(found) => {
                if self.tmdb.network_requests() != before {
                    self.tmdb_state.succeeded();
                }
                found.map_or(Asked::No, Asked::Found)
            }
            Err(TmdbError::Cancelled) => Asked::Cancelled,
            Err(err @ TmdbError::InvalidRecord(_)) => {
                self.tmdb_state.contradicted(title, err.to_string());
                Asked::No
            }
            Err(err) => {
                let fatal = matches!(err, TmdbError::Fatal(_));
                self.tmdb_state.failed(title, fatal, err.to_string());
                Asked::Missed
            }
        }
    }

    /// Where TMDB lists a show's episode of a day, as (season, episode).
    fn day_on_tmdb(
        &mut self,
        show: &TmdbShow,
        parsed: &ParsedMediaFilename,
        day: AirDate,
    ) -> Asked<(u32, u32)> {
        let title = format!("show {}", show.id);
        let text = day.to_string();
        for season in show.seasons_of(day, parsed.season) {
            let list = format!("show {}, season {season}", show.id);
            if self.tmdb_state.contradicts(&list) {
                continue;
            }
            if !self.tmdb_state.can_ask(&title) {
                return Asked::Missed;
            }
            let before = self.tmdb.network_requests();
            match self.tmdb.season(show.id, season) {
                Ok(rows) => {
                    if self.tmdb.network_requests() != before {
                        self.tmdb_state.succeeded();
                    }
                    let rows = rows.iter().flat_map(|rows| rows.iter());
                    if let Some(found) = of_the_day(
                        rows.filter(|row| row.aired == text),
                        |row| (row.season, &row.name),
                        parsed.episode_title.as_deref(),
                    ) {
                        return Asked::Found((season, found.number));
                    }
                }
                Err(TmdbError::Cancelled) => return Asked::Cancelled,
                Err(err @ TmdbError::InvalidRecord(_)) => {
                    self.tmdb_state.contradicted(&list, err.to_string());
                }
                Err(err) => {
                    let fatal = matches!(err, TmdbError::Fatal(_));
                    self.tmdb_state.failed(&title, fatal, err.to_string());
                    return Asked::Missed;
                }
            }
        }
        Asked::No
    }

    /// IMDb's data for an episode TVDb or TMDB identified, and
    /// whether OMDb is needed for it but cannot be asked now (the next scan asks again).
    fn imdb_episode_data(
        &mut self,
        series_imdb_id: &str,
        episode: EpisodeRef<'_>,
    ) -> Result<(Option<OmdbEnrichment>, bool), Cancelled> {
        let can_lookup = match episode {
            EpisodeRef::Numbered(..) => imdb_data::valid_title_id(series_imdb_id),
            EpisodeRef::ImdbId(id) => imdb_data::valid_title_id(id),
        };
        if !self.omdb_state.configured || !can_lookup {
            return Ok((None, false));
        }
        let show = match episode {
            EpisodeRef::ImdbId(id) if series_imdb_id.is_empty() => id,
            _ => series_imdb_id,
        };
        if !self.omdb_state.can_ask(show) {
            return Ok((None, true));
        }
        match self.omdb.enrich_episode(series_imdb_id, episode) {
            Ok(found) => {
                self.omdb_state.succeeded();
                Ok((Some(found), false))
            }
            Err(OmdbError::Cancelled) => Err(Cancelled),
            Err(err) => {
                let fatal = matches!(err, OmdbError::Fatal(_));
                self.omdb_state.failed(show, fatal, err.to_string());
                Ok((None, true))
            }
        }
    }

    /// Prefer a native cross-reference or the episode selected in Fix Match over
    /// a provider's numbering. A failed detail request must not discard the
    /// verified series information from the first response.
    fn corroborate_episode(
        &mut self,
        series: &str,
        numbered: (Option<OmdbEnrichment>, bool),
        confirmed_id: Option<&str>,
        episode: Option<(&str, &str)>,
    ) -> Result<(OmdbEnrichment, bool), Cancelled> {
        let (mut found, mut pending) = numbered;
        if let Some(id) = confirmed_id
            && !pending
            && found.as_ref().is_none_or(|ep| ep.episode_imdb_id != id)
        {
            let (detail, retry) = self.imdb_episode_data(series, EpisodeRef::ImdbId(id))?;
            found = detail.or(found);
            pending = retry;
        }
        let mut found = found.unwrap_or_default();
        let agrees = match confirmed_id {
            Some(id) => id == found.episode_imdb_id,
            None => episode_agrees(Some(&found), episode),
        };
        if !agrees {
            found = OmdbEnrichment {
                series_imdb_rating: found.series_imdb_rating,
                series_details: found.series_details,
                ..Default::default()
            };
        }
        if let Some(id) = confirmed_id {
            found.episode_imdb_id = id.to_owned();
        }
        Ok((found, pending))
    }

    /// IMDb's data for a movie TMDB identified, by its IMDb ID, and whether OMDb is needed for
    /// it but cannot be asked now (the next scan asks again).
    fn imdb_movie_data(
        &mut self,
        imdb_id: &str,
    ) -> Result<(Option<ExtendedDetails>, bool), Cancelled> {
        if !self.omdb_state.configured || !imdb_data::valid_title_id(imdb_id) {
            return Ok((None, false));
        }
        if !self.omdb_state.can_ask(imdb_id) {
            return Ok((None, true));
        }
        match self.omdb.title_details(imdb_id) {
            Ok(found) => {
                self.omdb_state.succeeded();
                Ok((found, false))
            }
            Err(OmdbError::Cancelled) => Err(Cancelled),
            // Asked and answered. The check of the critics' scores asks again after a week.
            Err(OmdbError::InvalidRecord(_)) => {
                self.omdb_state.succeeded();
                Ok((None, false))
            }
            Err(err) => {
                let fatal = matches!(err, OmdbError::Fatal(_));
                self.omdb_state.failed(imdb_id, fatal, err.to_string());
                Ok((None, true))
            }
        }
    }

    /// An episode of a show TVDb found, with IMDb's data from OMDb when it can be had. The
    /// episode is the file's season and episode, or for a file numbered without a season, the
    /// show's `episode`th episode (see [`TvdbSeries::nth_episode`]).
    fn episode_from_tvdb(
        &mut self,
        series: &TvdbSeries,
        episode: u32,
        parsed: &ParsedMediaFilename,
        facts: FileFacts,
        now: u64,
    ) -> Looked {
        let found = match parsed.season {
            Some(season) => series.episode(season, episode),
            None => series.nth_episode(episode),
        };
        // OMDb numbers episodes within seasons: TVDb's numbers for the episode when it has
        // it, else the file's own.
        let (omdb_season, omdb_episode) = found
            .map(|e| (Some(e.season), e.number))
            .unwrap_or((parsed.season, episode));
        let Ok((enrichment, omdb_pending)) = self.imdb_episode_data(
            &series.imdb_id,
            EpisodeRef::Numbered(omdb_season, omdb_episode),
        ) else {
            return Looked::Cancelled;
        };
        let evidence = found.map(|ep| (ep.name.as_str(), ep.aired.as_str()));
        let mut direct = None;
        let mut checked_native = false;
        if let Some(ep) = found
            && self.try_tvdb_episode_ids
            && self.tvdb_state.usable()
            && !episode_agrees(enrichment.as_ref(), evidence)
        {
            match self.tvdb.episode_imdb_id(Some(series.id), ep.id) {
                Ok(id) => {
                    checked_native = true;
                    direct = id.filter(|id| id != &series.imdb_id);
                }
                Err(TvdbError::InvalidRecord(_)) => checked_native = true,
                Err(TvdbError::Cancelled) => return Looked::Cancelled,
                Err(_) => self.try_tvdb_episode_ids = false,
            }
        }
        let Ok((enrichment, omdb_pending)) = self.corroborate_episode(
            &series.imdb_id,
            (enrichment, omdb_pending),
            direct.as_deref(),
            evidence,
        ) else {
            return Looked::Cancelled;
        };
        let mut record = tvdb_episode_record(
            series,
            found,
            episode,
            enrichment,
            omdb_pending,
            parsed,
            facts,
            now,
        );
        if checked_native {
            record.set_imdb_listed_unix_secs(now);
        }
        let info = record.series_group_key().map(|key| {
            (
                key,
                SeriesInfo {
                    show_name: series_name(series, parsed),
                    year_display: series_year(&series.year_display, parsed),
                    poster_url: record.poster_url().to_string(),
                    plot: record.series_plot().to_string(),
                    imdb_rating: record.series_imdb_rating().to_string(),
                },
            )
        });
        Looked::Found(Box::new(record), info)
    }

    /// An episode of a show TMDB found, with IMDb's data from OMDb when it can be had: the
    /// show's episode `number` of `season`, or with no season, its `number`th episode (see
    /// [`TmdbShow::nth_episode`]). The record keeps these numbers. A season TMDB could not be
    /// asked for leaves the file for a later scan rather than storing it without the episode.
    /// `Err` says how TMDB contradicts itself about the season.
    #[allow(clippy::too_many_arguments)]
    fn episode_from_tmdb(
        &mut self,
        show: &TmdbShow,
        season: Option<u32>,
        number: u32,
        confirmed_imdb_id: Option<&str>,
        parsed: &ParsedMediaFilename,
        facts: FileFacts,
        now: u64,
    ) -> Result<Looked, String> {
        let title = format!("show {}", show.id);
        let place = show.place(season, number).map(|(season, _)| season);
        let list = place.map(|season| format!("show {}, season {season}", show.id));
        if let Some(list) = &list
            && let Some(message) = self.tmdb_state.contradictory.get(list)
        {
            return Err(message.clone());
        }
        if self.tmdb_state.failures.only_about(&title) {
            return Ok(Looked::Later);
        }
        let before = self.tmdb.network_requests();
        let found = match self.tmdb.episode(show, season, number) {
            Ok(found) => {
                if self.tmdb.network_requests() != before {
                    self.tmdb_state.succeeded();
                }
                found
            }
            Err(TmdbError::Cancelled) => return Ok(Looked::Cancelled),
            Err(err @ TmdbError::InvalidRecord(_)) => {
                let message = err.to_string();
                match list {
                    // The whole list is of no use, not only this file's place in it.
                    Some(list)
                        if place.is_some_and(|season| !self.tmdb.has_season(show.id, season)) =>
                    {
                        self.tmdb_state.contradicted(&list, message.clone());
                    }
                    _ => self.tmdb_state.succeeded(),
                }
                return Err(message);
            }
            Err(err) => {
                let fatal = matches!(err, TmdbError::Fatal(_));
                self.tmdb_state.failed(&title, fatal, err.to_string());
                return Ok(Looked::Later);
            }
        };
        // A pasted episode ID identifies the exact title even if OMDb numbers it
        // differently. Only use the TMDB or filename position for an unpinned lookup.
        let (enrichment, omdb_pending) = if confirmed_imdb_id.is_some() {
            (None, false)
        } else {
            let request = match &found {
                Some(ep) => EpisodeRef::Numbered(Some(ep.season), ep.number),
                None => EpisodeRef::Numbered(season, number),
            };
            let Ok(reply) = self.imdb_episode_data(&show.imdb_id, request) else {
                return Ok(Looked::Cancelled);
            };
            reply
        };
        let evidence = found
            .as_ref()
            .map(|ep| (ep.name.as_str(), ep.aired.as_str()));
        let mut direct = None;
        let mut checked_native = false;
        if let Some(ep) = &found
            && confirmed_imdb_id.is_none()
            && self.try_tmdb_episode_ids
            && self.tmdb_state.usable()
            && !episode_agrees(enrichment.as_ref(), evidence)
        {
            match self
                .tmdb
                .episode_imdb_id(show.id, ep.season, ep.number, ep.id)
            {
                Ok(id) => {
                    checked_native = true;
                    direct = id.filter(|id| id != &show.imdb_id);
                }
                Err(TmdbError::InvalidRecord(_)) => checked_native = true,
                Err(TmdbError::Cancelled) => return Ok(Looked::Cancelled),
                Err(_) => self.try_tmdb_episode_ids = false,
            }
        }
        let Ok((enrichment, omdb_pending)) = self.corroborate_episode(
            &show.imdb_id,
            (enrichment, omdb_pending),
            confirmed_imdb_id.or(direct.as_deref()),
            evidence,
        ) else {
            return Ok(Looked::Cancelled);
        };
        let mut record = tmdb_episode_record(
            show,
            found.as_ref(),
            (season, number),
            enrichment,
            omdb_pending,
            parsed,
            facts,
            now,
        );
        if checked_native {
            record.set_imdb_listed_unix_secs(now);
        }
        let info = record.series_group_key().map(|key| {
            (
                key,
                SeriesInfo {
                    show_name: show_name(show, parsed),
                    year_display: series_year(&show.year_display, parsed),
                    poster_url: record.poster_url().to_string(),
                    plot: record.series_plot().to_string(),
                    imdb_rating: record.series_imdb_rating().to_string(),
                },
            )
        });
        Ok(Looked::Found(Box::new(record), info))
    }

    /// A movie TMDB found, with IMDb's data from OMDb when it can be had. TMDB is asked for the
    /// directors only when IMDb's are not to hand: they cost a request of their own.
    fn movie_from_tmdb(
        &mut self,
        movie: &TmdbMovie,
        parsed: &ParsedMediaFilename,
        facts: FileFacts,
        now: u64,
    ) -> Looked {
        let Ok((imdb, omdb_pending)) = self.imdb_movie_data(&movie.imdb_id) else {
            return Looked::Cancelled;
        };
        let scores_checked = self.omdb_state.configured
            && imdb_data::valid_title_id(&movie.imdb_id)
            && !omdb_pending;
        let imdb = imdb.unwrap_or_default();
        let mut directors = String::new();
        if imdb.director.is_empty() {
            let before = self.tmdb.network_requests();
            match self.tmdb.movie_directors(movie.id) {
                Ok(names) => {
                    if self.tmdb.network_requests() != before {
                        self.tmdb_state.succeeded();
                    }
                    directors = names.join(", ");
                }
                Err(TmdbError::Cancelled) => return Looked::Cancelled,
                // The movie is identified; only its director is missing.
                Err(TmdbError::InvalidRecord(_)) => self.tmdb_state.succeeded(),
                Err(err) => {
                    let fatal = matches!(err, TmdbError::Fatal(_));
                    self.tmdb_state
                        .failed(&title_of(parsed), fatal, err.to_string());
                }
            }
        }
        let record = tmdb_movie_record(
            movie,
            &imdb,
            &directors,
            omdb_pending,
            scores_checked,
            parsed,
            facts,
            now,
        );
        Looked::Found(Box::new(record), None)
    }

    /// Fix Match with a show chosen on TVDb: the episode the file's season and episode
    /// numbers name, with IMDb's data when OMDb can give it. Marked as a manual match.
    pub fn apply_tvdb_show(
        &mut self,
        show: &TvdbShowRef,
        parsed: &ParsedMediaFilename,
        facts: FileFacts,
        now: u64,
    ) -> Result<AxonCatalogRecord, String> {
        let Some(episode) = parsed.episode else {
            return Err(no_episode_number());
        };
        let found = match show {
            TvdbShowRef::Id(id) => self.tvdb.series(*id),
            TvdbShowRef::Slug(slug) => self.tvdb.series_by_slug(slug),
        };
        let series = match found {
            Ok(Some(series)) => series,
            Ok(None) => {
                return Err(match show {
                    TvdbShowRef::Id(id) => format!("TVDb has no show with ID {id}."),
                    TvdbShowRef::Slug(slug) => {
                        format!("TVDb has no show at thetvdb.com/series/{slug}.")
                    }
                });
            }
            Err(err) => return Err(err.to_string()),
        };
        // The chosen show stands even when TVDb does not list the file's day.
        let listed = on_tvdb(&series, parsed);
        let parsed = listed.as_ref().unwrap_or(parsed);
        let episode = parsed.episode.unwrap_or(episode);
        let looked = self.episode_from_tvdb(&series, episode, parsed, facts, now);
        manual(looked, || "TVDb could not be reached.".to_string())
    }

    /// Fix Match with a title chosen on TMDB: a movie; a show, whose episode the file's season
    /// and episode numbers name; or one episode of a show, named by its address. IMDb's data is
    /// added when OMDb can give it. Marked as a manual match.
    pub fn apply_tmdb(
        &mut self,
        chosen: &TmdbRef,
        parsed: &ParsedMediaFilename,
        facts: FileFacts,
        now: u64,
    ) -> Result<AxonCatalogRecord, String> {
        let selected = match (chosen, &self.confirmed_series) {
            (TmdbRef::Show { id, episode: None }, Some((verified, imdb_id))) if id == verified => {
                Some(imdb_id.clone())
            }
            _ => None,
        };
        self.apply_tmdb_with_id(chosen, parsed, facts, now, selected.as_deref(), None)
    }

    fn apply_tmdb_with_id(
        &mut self,
        chosen: &TmdbRef,
        parsed: &ParsedMediaFilename,
        facts: FileFacts,
        now: u64,
        confirmed_imdb_id: Option<&str>,
        expected_episode_id: Option<u64>,
    ) -> Result<AxonCatalogRecord, String> {
        let chosen = match chosen {
            TmdbRef::Either(id) if parsed.is_episode() => TmdbRef::Show {
                id: *id,
                episode: None,
            },
            TmdbRef::Either(id) => TmdbRef::Movie(*id),
            other => other.clone(),
        };
        let looked = match chosen {
            TmdbRef::Movie(id) => {
                let mut movie = match self.tmdb.movie(id) {
                    Ok(Some(movie)) => movie,
                    Ok(None) => return Err(format!("TMDB has no movie with ID {id}.")),
                    Err(err) => return Err(err.to_string()),
                };
                if let Some(confirmed) = confirmed_imdb_id {
                    verify_external_id(&mut Arc::make_mut(&mut movie).imdb_id, confirmed)?;
                }
                self.movie_from_tmdb(&movie, parsed, facts, now)
            }
            TmdbRef::Show { id, episode } => {
                let (season, number) = match (episode, parsed.episode) {
                    (Some((season, number)), _) => (Some(season), number),
                    (None, Some(number)) => (parsed.season, number),
                    (None, None) => return Err(no_episode_number()),
                };
                let mut show = match self.tmdb.show(id) {
                    Ok(Some(show)) => show,
                    Ok(None) => return Err(format!("TMDB has no show with ID {id}.")),
                    Err(err) => return Err(err.to_string()),
                };
                if episode.is_none()
                    && let Some(confirmed) = confirmed_imdb_id
                {
                    verify_external_id(&mut Arc::make_mut(&mut show).imdb_id, confirmed)?;
                }
                if episode.is_some() {
                    let native = self
                        .tmdb
                        .episode(&show, season, number)
                        .map_err(|err| err.to_string())?
                        .ok_or_else(|| format!("TMDB has no such episode of {}.", show.name))?;
                    if expected_episode_id.is_some_and(|id| id != native.id)
                        || confirmed_imdb_id.is_some_and(|id| id == show.imdb_id.as_str())
                    {
                        return Err(
                            "TMDB returned conflicting identities for the selected episode.".into(),
                        );
                    }
                }
                let episode_id = episode.and(confirmed_imdb_id);
                // The chosen show stands even when TMDB does not list the file's day.
                let listed = match parsed.aired().filter(|_| episode.is_none()) {
                    Some(day) => match self.day_on_tmdb(&show, parsed, day) {
                        Asked::Found((season, number)) => Some(parsed.at(season, number)),
                        Asked::Cancelled => return Err("Cancelled".to_string()),
                        _ => None,
                    },
                    None => None,
                };
                let (season, number, parsed) = match &listed {
                    Some(parsed) => (parsed.season, parsed.episode.unwrap_or(number), parsed),
                    None => (season, number, parsed),
                };
                self.episode_from_tmdb(&show, season, number, episode_id, parsed, facts, now)?
            }
            TmdbRef::Either(_) => unreachable!("resolved to a movie or a show above"),
        };
        let problem = self.tmdb_problem().map(str::to_string);
        manual(looked, || {
            problem.unwrap_or_else(|| "TMDB could not be reached.".to_string())
        })
    }

    /// Resolves a whole-show IMDb choice before touching any catalogue entry.
    pub fn imdb_show(&mut self, id: &str) -> Result<Option<TmdbRef>, String> {
        self.confirmed_series = None;
        let id = omdb::normalize_imdb_id(id).ok_or("Enter a valid series IMDb ID.")?;
        let found = match self.tmdb.find_imdb(&id) {
            Ok(found) => found,
            Err(TmdbError::Cancelled) => return Err("Cancelled".into()),
            Err(_) if self.omdb_state.configured => return Ok(None),
            Err(err) => return Err(err.to_string()),
        };
        match found {
            TmdbFound::Show { id: show_id, .. } => {
                self.confirmed_series = Some((show_id, id));
                Ok(Some(TmdbRef::Show {
                    id: show_id,
                    episode: None,
                }))
            }
            TmdbFound::Movie { .. } => {
                Err("That IMDb ID identifies a movie. Choose the show.".into())
            }
            TmdbFound::Episode { .. } => {
                Err("That IMDb ID identifies one episode. Choose the show.".into())
            }
            TmdbFound::Nothing => Ok(None),
        }
    }

    /// Fix Match with an IMDb ID (or a pasted IMDb URL), identified on TMDB: a movie, a show
    /// (the file's episode numbers pick the episode), or an episode. `Ok(None)` when TMDB does
    /// not know the ID, so OMDb can be asked instead.
    pub fn apply_imdb_via_tmdb(
        &mut self,
        imdb_id: &str,
        parsed: &ParsedMediaFilename,
        facts: FileFacts,
        now: u64,
    ) -> Result<Option<AxonCatalogRecord>, String> {
        let Some(imdb_id) = omdb::normalize_imdb_id(imdb_id) else {
            return Ok(None);
        };
        let (chosen, episode_id) = match self.tmdb.find_imdb(&imdb_id).map_err(|e| e.to_string())? {
            TmdbFound::Movie { id, .. } => (TmdbRef::Movie(id), None),
            TmdbFound::Show { id, .. } => (TmdbRef::Show { id, episode: None }, None),
            TmdbFound::Episode {
                id,
                show,
                season,
                number,
            } => (
                TmdbRef::Show {
                    id: show,
                    episode: Some((season, number)),
                },
                Some(id),
            ),
            TmdbFound::Nothing => return Ok(None),
        };
        self.apply_tmdb_with_id(&chosen, parsed, facts, now, Some(&imdb_id), episode_id)
            .map(Some)
    }
}

/// The file as TVDb's list has it: for a file named by a day, the episode of that day. `None`
/// when the list has none.
fn on_tvdb(series: &TvdbSeries, parsed: &ParsedMediaFilename) -> Option<ParsedMediaFilename> {
    let Some(day) = parsed.aired() else {
        return Some(parsed.clone());
    };
    series
        .aired_on(day, parsed.episode_title.as_deref())
        .map(|found| parsed.at(found.season, found.number))
}

/// Of a day's episodes, the only one, or the one with the title the file gives. Specials count
/// when nothing else aired that day. `about`: an episode's season and name.
pub(crate) fn of_the_day<'a, T>(
    rows: impl Iterator<Item = &'a T>,
    about: impl for<'b> Fn(&'b T) -> (u32, &'b str),
    title: Option<&str>,
) -> Option<&'a T> {
    let mut rows: Vec<&T> = rows.collect();
    if rows.iter().any(|row| about(row).0 > 0) {
        rows.retain(|row| about(row).0 > 0);
    }
    if let [only] = rows.as_slice() {
        return Some(only);
    }
    let title = title?;
    rows.retain(|row| same_season_title(title, about(row).1));
    match rows.as_slice() {
        [only] => Some(only),
        _ => None,
    }
}

fn no_episode_number() -> String {
    "This file has no episode number, so it cannot be matched to a show's episode. Rename it \
     with SxxEyy or Episode N, or choose a movie instead."
        .to_string()
}

/// A Fix Match result: the record, marked as a manual match, or why there is none.
fn manual(
    looked: Looked,
    unreachable: impl FnOnce() -> String,
) -> Result<AxonCatalogRecord, String> {
    match looked {
        Looked::Found(mut record, _) => {
            record.set_manual_match(true);
            Ok(*record)
        }
        Looked::Cancelled => Err("Cancelled".to_string()),
        Looked::Later => Err(unreachable()),
    }
}

fn verify_external_id(stored: &mut String, selected: &str) -> Result<(), String> {
    if !stored.is_empty() && stored.as_str() != selected {
        return Err("TMDB returned conflicting IMDb identities for the selected title.".into());
    }
    *stored = selected.to_owned();
    Ok(())
}

// The on-disk name can still identify an episode after a provider returned
// only the series. A prefix title needs two agreeing numbers and the series
// name. Never interpret a seasonless number as a season-one position.
pub(crate) fn rating_filename_title(row: &AxonCatalogRecord) -> Option<String> {
    if row.is_manual_match() {
        return None;
    }
    filename_episode_label(row)
}

// Manual matches can veto a duplicate label, never propose a new link.
pub(crate) fn filename_episode_label(row: &AxonCatalogRecord) -> Option<String> {
    let AxonCatalogRecord::TvSeriesEpisode {
        raw_filename,
        show_name,
        season_number,
        episode_number,
        ..
    } = row
    else {
        return None;
    };
    if *episode_number == 0 {
        return None;
    }
    let raw = raw_filename.replace('_', " ");
    let parsed = crate::Core::release_name::read_file(&raw);
    let title = if parsed.episode_title.is_none()
        && let Some(season) = *season_number
    {
        // Older rows can have only "Episode 5" for "Season 2/05 - The Crossing.mkv".
        // Reuse the scanner only when the whole saved path, numbers and file agree.
        let saved = row.file_path();
        let path = std::path::Path::new(saved);
        if !raw
            .trim_start()
            .starts_with(|c: char| c.is_ascii_digit() || matches!(c, 'e' | 'E'))
            || parsed.season.is_some_and(|n| n != season)
            || parsed.episode.is_some_and(|n| n != *episode_number)
            || path.file_name()?.to_str()? != raw_filename.as_str()
            || !models::valid_library_key(raw_filename)
            || parser::video_extension(path) == parser::VideoExtension::No
            || saved.contains('\0')
            || !saved.ends_with(raw_filename.as_str())
            || saved
                .split(['/', '\\'])
                .any(|part| matches!(part, "." | ".."))
            || parser::season_from_folder_name(path.parent()?.file_name()?.to_str()?)
                != Some(season)
        {
            return None;
        }
        let scan = parser::parse_video_path(path, None);
        if scan.season != Some(season) || scan.episode != Some(*episode_number) {
            return None;
        }
        scan.episode_title?
    } else if parsed.episode != Some(*episode_number) || parsed.season != *season_number {
        return None;
    } else if let Some(name) = parsed.episode_title {
        name
    } else {
        let (initial, tail) = raw.split_once(" - ")?;
        let (prefix, name) = initial.split_once(". ")?;
        if prefix.parse::<u32>().ok()? != *episode_number {
            return None;
        }
        let series = crate::Core::release_name::read_file(tail);
        if series.season.is_some()
            || series.episode != Some(*episode_number)
            || series.episode_title.is_some()
            || scores::missing(show_name)
            || comparable_title(&series.title) != comparable_title(show_name)
        {
            return None;
        }
        name.trim().to_owned()
    };
    (title.chars().any(char::is_alphabetic) && same_season_title(&title, &title)).then_some(title)
}

/// Only the final parenthesised part is numeric evidence. Keep years,
/// numbers in the title and the catalogue's displayed spelling intact.
pub(crate) fn episode_parts(value: &str) -> (&str, Option<u8>) {
    let value = value.trim();
    if let Some((title, part)) = value.strip_suffix(')').and_then(|s| s.rsplit_once(" ("))
        && let Ok(n) = part.parse::<u8>()
        && n > 0
    {
        return (title.trim(), Some(n));
    }
    (value, None)
}

pub(crate) fn episode_stem(value: &str) -> &str {
    episode_parts(value).0
}

pub(crate) fn same_season_title(left: &str, right: &str) -> bool {
    let a = episode_stem(left);
    let b = episode_stem(right);
    same_episode_title(left, right)
        || ((a == left.trim() || b == right.trim()) && same_episode_title(a, b))
}

fn same_episode_title(left: &str, right: &str) -> bool {
    // “(01)” and “(1)” identify the same part. Do not let a different
    // part through, even if punctuation disappears during comparison.
    let (left, right) = match (episode_parts(left), episode_parts(right)) {
        ((a, Some(m)), (b, Some(n))) if m == n => (a, b),
        ((_, Some(_)), (_, Some(_))) => return false,
        _ => (left, right),
    };
    let left = comparable_title(left);
    let generic = left == "episode"
        || left.strip_prefix("episode ").is_some_and(|number| {
            number
                .split_whitespace()
                .all(|part| part.bytes().all(|b| b.is_ascii_digit()))
        });
    !left.is_empty() && !generic && left == comparable_title(right)
}

fn episode_agrees(found: Option<&OmdbEnrichment>, episode: Option<(&str, &str)>) -> bool {
    let (Some(found), Some((title, aired))) = (found, episode) else {
        return false;
    };
    imdb_data::valid_title_id(&found.episode_imdb_id)
        && same_episode_title(title, &found.episode_title)
        && (aired.is_empty()
            || found.episode_air_date.is_empty()
            || aired == found.episode_air_date)
}

/// Skip blank values and provider placeholders before selecting a fallback.
fn first_of<const N: usize>(values: [&str; N]) -> String {
    values
        .into_iter()
        .map(str::trim)
        .find(|v| !scores::missing(v))
        .unwrap_or("")
        .to_string()
}

/// Both native providers use "Unknown" when a show's first air date is missing.
/// Keep the year from the release name in both the episode and the shared show data.
fn series_year(display: &str, parsed: &ParsedMediaFilename) -> String {
    match display.trim() {
        "" | "Unknown" => first_of([parsed.year.as_deref().unwrap_or(""), "Unknown"]),
        value => value.to_owned(),
    }
}

/// The show's title as stored: TVDb's (English) title, else the one the file gave.
fn series_name(series: &TvdbSeries, parsed: &ParsedMediaFilename) -> String {
    if scores::missing(&series.name) {
        parsed.title.clone()
    } else {
        series.name.clone()
    }
}

/// The show's title as stored: TMDB's (English) title, else the one the file gave.
fn show_name(show: &TmdbShow, parsed: &ParsedMediaFilename) -> String {
    if scores::missing(&show.name) {
        parsed.title.clone()
    } else {
        show.name.clone()
    }
}

/// Builds an episode record from TVDb's show and episode and, when OMDb answered, IMDb's data
/// for it. TVDb's titles, plots, and runtimes come first; IMDb's genres are preferred over
/// TVDb's so a show sits on the same genre shelf as before; the poster is the show's.
/// `found` is TVDb's episode for the file, when it has one. The record keeps the file's own
/// season and episode numbers (no season for an `Episode N` file).
#[allow(clippy::too_many_arguments)]
pub fn tvdb_episode_record(
    series: &TvdbSeries,
    found: Option<&TvdbEpisode>,
    episode: u32,
    imdb: OmdbEnrichment,
    omdb_pending: bool,
    parsed: &ParsedMediaFilename,
    facts: FileFacts,
    now: u64,
) -> AxonCatalogRecord {
    let episode_name = first_of([
        found.map(|e| e.name.as_str()).unwrap_or(""),
        &imdb.episode_title,
        parsed.episode_title.as_deref().unwrap_or("Episode"),
    ]);
    let runtime = found
        .and_then(|e| e.runtime_minutes)
        .map(|minutes| format!("{minutes} min"))
        .unwrap_or_default();
    let tvdb_genres = series.genres.join(", ");
    let details = ExtendedDetails {
        imdb_rating: imdb.details.imdb_rating.clone(),
        runtime: first_of([&runtime, &imdb.details.runtime]),
        genre: first_of([
            &imdb.details.genre,
            &imdb.series_details.genre,
            &tvdb_genres,
        ]),
        director: imdb.details.director.clone(),
        plot: first_of([
            found.map(|e| e.overview.as_str()).unwrap_or(""),
            &imdb.details.plot,
            &series.overview,
        ]),
        poster_url: first_of([&series.poster_url, &imdb.series_details.poster_url]),
        rotten_tomatoes: imdb.details.rotten_tomatoes.clone(),
        metacritic: imdb.details.metacritic.clone(),
    };
    AxonCatalogRecord::TvSeriesEpisode {
        show_name: series_name(series, parsed),
        year_display: series_year(&series.year_display, parsed),
        series_imdb_url: imdb_title_url(&series.imdb_id),
        series_imdb_id: series.imdb_id.clone(),
        episode_name,
        season_number: parsed.season,
        episode_number: episode,
        episode_imdb_url: imdb_title_url(&imdb.episode_imdb_id),
        episode_imdb_id: imdb.episode_imdb_id,
        raw_filename: facts.raw_filename,
        file_path: facts.file_path,
        watched: false,
        fingerprint: facts.fingerprint,
        details,
        manual_match: false,
        last_lookup_unix_secs: now,
        shelf_genre: String::new(),
        series_tvdb_id: series.id.to_string(),
        episode_tvdb_id: found.map(|e| e.id.to_string()).unwrap_or_default(),
        omdb_pending,
        series_tmdb_id: String::new(),
        episode_tmdb_id: String::new(),
        series_plot: first_of([&series.overview, &imdb.series_details.plot]),
        series_imdb_rating: imdb.series_imdb_rating,
        imdb_rated_unix_secs: 0,
        imdb_listed_unix_secs: 0,
        added_unix_secs: 0,
    }
}

/// Builds an episode record from TMDB's show and episode and, when OMDb answered, IMDb's data
/// for it, as [`tvdb_episode_record`] does for TVDb's; the director is IMDb's, else TMDB's.
/// `numbers` are the season and episode the record keeps.
#[allow(clippy::too_many_arguments)]
pub fn tmdb_episode_record(
    show: &TmdbShow,
    found: Option<&TmdbEpisode>,
    numbers: (Option<u32>, u32),
    imdb: OmdbEnrichment,
    omdb_pending: bool,
    parsed: &ParsedMediaFilename,
    facts: FileFacts,
    now: u64,
) -> AxonCatalogRecord {
    let episode_name = first_of([
        found.map(|e| e.name.as_str()).unwrap_or(""),
        &imdb.episode_title,
        parsed.episode_title.as_deref().unwrap_or("Episode"),
    ]);
    let runtime = found
        .and_then(|e| e.runtime_minutes)
        .map(|minutes| format!("{minutes} min"))
        .unwrap_or_default();
    let tmdb_genres = show.genres.join(", ");
    let tmdb_directors = found.map(|e| e.directors.join(", ")).unwrap_or_default();
    let details = ExtendedDetails {
        imdb_rating: imdb.details.imdb_rating.clone(),
        runtime: first_of([&runtime, &imdb.details.runtime]),
        genre: first_of([
            &imdb.details.genre,
            &imdb.series_details.genre,
            &tmdb_genres,
        ]),
        director: first_of([&imdb.details.director, &tmdb_directors]),
        plot: first_of([
            found.map(|e| e.overview.as_str()).unwrap_or(""),
            &imdb.details.plot,
            &show.overview,
        ]),
        poster_url: first_of([&show.poster_url, &imdb.series_details.poster_url]),
        rotten_tomatoes: imdb.details.rotten_tomatoes.clone(),
        metacritic: imdb.details.metacritic.clone(),
    };
    AxonCatalogRecord::TvSeriesEpisode {
        show_name: show_name(show, parsed),
        year_display: series_year(&show.year_display, parsed),
        series_imdb_url: imdb_title_url(&show.imdb_id),
        series_imdb_id: show.imdb_id.clone(),
        episode_name,
        season_number: numbers.0,
        episode_number: numbers.1,
        episode_imdb_url: imdb_title_url(&imdb.episode_imdb_id),
        episode_imdb_id: imdb.episode_imdb_id,
        raw_filename: facts.raw_filename,
        file_path: facts.file_path,
        watched: false,
        fingerprint: facts.fingerprint,
        details,
        manual_match: false,
        last_lookup_unix_secs: now,
        shelf_genre: String::new(),
        series_tvdb_id: String::new(),
        episode_tvdb_id: String::new(),
        omdb_pending,
        series_tmdb_id: show.id.to_string(),
        episode_tmdb_id: found.map(|e| e.id.to_string()).unwrap_or_default(),
        series_plot: first_of([&show.overview, &imdb.series_details.plot]),
        series_imdb_rating: imdb.series_imdb_rating,
        imdb_rated_unix_secs: 0,
        imdb_listed_unix_secs: 0,
        added_unix_secs: 0,
    }
}

/// Builds a movie record from TMDB's movie and, when OMDb answered, IMDb's data for it: TMDB's
/// title, year, plot, runtime, and poster come first, IMDb's genres (so a movie sits on the same
/// genre shelf as before) and director (else TMDB's `directors`).
#[allow(clippy::too_many_arguments)]
pub fn tmdb_movie_record(
    movie: &TmdbMovie,
    imdb: &ExtendedDetails,
    directors: &str,
    omdb_pending: bool,
    scores_checked: bool,
    parsed: &ParsedMediaFilename,
    facts: FileFacts,
    now: u64,
) -> AxonCatalogRecord {
    let runtime = movie
        .runtime_minutes
        .map(|minutes| format!("{minutes} min"))
        .unwrap_or_default();
    // A provider can send a comma-separated list consisting entirely of
    // placeholders. Test the individual genres before choosing the source.
    let mut genres = crate::Core::unsorted_providers::clean_genres(&imdb.genre);
    if genres.is_empty() {
        genres = crate::Core::unsorted_providers::clean_genres(&movie.genres.join(", "));
    }
    let collection = movie.collection.as_ref();
    AxonCatalogRecord::Movie {
        title: first_of([&movie.title, &parsed.title]),
        year: first_of([&movie.year, parsed.year.as_deref().unwrap_or(""), "Unknown"]),
        imdb_url: imdb_title_url(&movie.imdb_id),
        imdb_id: movie.imdb_id.clone(),
        raw_filename: facts.raw_filename,
        file_path: facts.file_path,
        watched: false,
        fingerprint: facts.fingerprint,
        details: ExtendedDetails {
            imdb_rating: imdb.imdb_rating.clone(),
            runtime: first_of([&runtime, &imdb.runtime]),
            genre: genres,
            director: first_of([&imdb.director, directors]),
            plot: first_of([&movie.overview, &imdb.plot]),
            poster_url: first_of([&movie.poster_url, &imdb.poster_url]),
            rotten_tomatoes: imdb.rotten_tomatoes.clone(),
            metacritic: imdb.metacritic.clone(),
        },
        manual_match: false,
        last_lookup_unix_secs: now,
        shelf_genre: String::new(),
        tmdb_id: movie.id.to_string(),
        omdb_pending,
        imdb_rated_unix_secs: 0,
        // Incomplete movie replies leave the collection check due.
        collection: collection
            .filter(|series| !scores::missing(&series.name))
            .map(|series| series.name.clone())
            .unwrap_or_default(),
        collection_tmdb_id: collection
            .map(|series| series.id.to_string())
            .unwrap_or_default(),
        collection_checked_unix_secs: if movie.collection_checked { now } else { 0 },
        // OMDb's answer, when it came, holds the scores (if it has any).
        scores_checked_unix_secs: if scores_checked { now.max(1) } else { 0 },
        added_unix_secs: 0,
    }
}

/// What a series' page was shown without, as [`SeriesAsk`] found it: what the series is about,
/// and IMDb's rating of it. Each is empty when it was not asked for, or the services asked had
/// none.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SeriesFound {
    pub plot: String,
    pub imdb_rating: String,
}

/// Asking for what a series' page is shown without (its episodes were catalogued before it was
/// kept, or by a scan whose service had none), of the services that identified the series, by
/// their IDs for it. What the series is about is asked of each in turn until one has it: TVDb
/// first (its overview, in English when it has one), then TMDB (its overview), then OMDb (IMDb's
/// plot, by the series' IMDb ID). IMDb's rating of it is asked of OMDb alone, by the same ID (in
/// the same request, when OMDb is asked for the plot too). Holds the keys to ask with, so it is
/// deliberately not `Debug`.
pub struct SeriesAsk {
    tvdb: Option<(TvdbClient, u64)>,
    tmdb: Option<(TmdbClient, u64)>,
    omdb: Option<(OmdbClient, String)>,
    /// What is asked for: what the series is about, IMDb's rating of it.
    plot: bool,
    rating: bool,
}

impl SeriesAsk {
    /// For a series, from its episodes' IDs and the keys set, asking for what it is about
    /// (`plot`) and IMDb's rating of it (`rating`): `None` when nothing asked for can be.
    pub fn new<'a>(
        episodes: impl IntoIterator<Item = &'a AxonCatalogRecord>,
        omdb_key: &str,
        tvdb: TvdbCredentials,
        tmdb: TmdbToken,
        plot: bool,
        rating: bool,
        cancel: Arc<AtomicBool>,
    ) -> Option<Self> {
        Self::with_clients(
            episodes,
            (
                OmdbClient::new(omdb_key.trim().to_string(), Some(cancel.clone())),
                TvdbClient::new(tvdb, Some(cancel.clone())),
                TmdbClient::new(tmdb, Some(cancel)),
            ),
            plot,
            rating,
        )
    }

    fn with_clients<'a>(
        episodes: impl IntoIterator<Item = &'a AxonCatalogRecord>,
        (omdb, tvdb, tmdb): (OmdbClient, TvdbClient, TmdbClient),
        plot: bool,
        rating: bool,
    ) -> Option<Self> {
        // Different episodes may disagree about a provider. Ask only providers whose
        // valid identifiers agree, regardless of which episode was scanned first.
        fn agreed<T>(ids: std::collections::HashSet<T>) -> Option<T> {
            if ids.len() == 1 {
                ids.into_iter().next()
            } else {
                None
            }
        }
        let mut tvdb_ids = std::collections::HashSet::new();
        let mut tmdb_ids = std::collections::HashSet::new();
        let mut imdb_ids = std::collections::HashSet::new();
        for record in episodes {
            if let AxonCatalogRecord::TvSeriesEpisode {
                series_tvdb_id,
                series_tmdb_id,
                series_imdb_id,
                ..
            } = record
            {
                tvdb_ids.extend(models::native_id(series_tvdb_id));
                tmdb_ids.extend(models::native_id(series_tmdb_id));
                imdb_ids.extend(omdb::normalize_imdb_id(series_imdb_id));
            }
        }
        let ask = Self {
            tvdb: agreed(tvdb_ids)
                .filter(|_| plot && tvdb.has_credentials())
                .map(|id| (tvdb, id)),
            tmdb: agreed(tmdb_ids)
                .filter(|_| plot && tmdb.has_token())
                .map(|id| (tmdb, id)),
            omdb: agreed(imdb_ids)
                .filter(|_| (plot || rating) && omdb.has_api_key())
                .map(|id| (omdb, id)),
            plot,
            rating,
        };
        let for_plot = plot && (ask.tvdb.is_some() || ask.tmdb.is_some() || ask.omdb.is_some());
        let for_rating = rating && ask.omdb.is_some();
        (for_plot || for_rating).then_some(ask)
    }

    /// Asks: what the first service to have something says the series is about, and OMDb's
    /// IMDb rating of it. Each is empty when those that answered had none; an error (why,
    /// without any key) when none answered.
    #[cfg(test)]
    pub fn ask(self) -> Result<SeriesFound, String> {
        self.ask_with_retry().map(|(found, _, _)| found)
    }

    pub fn ask_with_retry(mut self) -> Result<(SeriesFound, bool, bool), String> {
        let mut retry_rating = false;
        let mut found = SeriesFound::default();
        let mut failed = Vec::new();
        let mut answered = false;
        if self.plot
            && let Some((client, id)) = &mut self.tvdb
        {
            match client.overview(*id) {
                Ok(overview) => {
                    answered = true;
                    found.plot = overview.unwrap_or_default().trim().to_string();
                }
                Err(err) => failed.push(err.to_string()),
            }
        }
        if self.plot
            && found.plot.is_empty()
            && let Some((client, id)) = &mut self.tmdb
        {
            match client.show(*id) {
                Ok(show) => {
                    answered = true;
                    found.plot = show
                        .map(|show| show.overview.trim().to_string())
                        .unwrap_or_default();
                }
                Err(err) => failed.push(err.to_string()),
            }
        }
        let plot_left = self.plot && found.plot.is_empty();
        if (self.rating || plot_left)
            && let Some((client, id)) = &mut self.omdb
        {
            match client.series_details(id) {
                Ok(details) => {
                    answered = true;
                    let details = details.unwrap_or_default();
                    if plot_left {
                        found.plot = details.plot.trim().to_string();
                    }
                    if self.rating {
                        found.imdb_rating = details.imdb_rating.trim().to_string();
                    }
                }
                Err(err) => {
                    retry_rating = self.rating;
                    failed.push(err.to_string());
                }
            }
        }
        if answered || failed.is_empty() {
            let retry_plot = self.plot && found.plot.is_empty() && !failed.is_empty();
            Ok((found, retry_plot, retry_rating))
        } else {
            Err(failed.join("; "))
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_unique_season_title_can_supply_a_missing_rating_out_of_order() {
        let (base,_seen)=serve(vec![("GET","Season=1",200,r#"{"Season":"1","seriesID":"tt1234567","Episodes":[{"Episode":"2","Title":"First Light","imdbID":"tt1234568","imdbRating":"7.4"}],"Response":"True"}"#.into())]);
        let mut client = lookup("key", &base, "", "");
        let answer =
            client.episode_rating_for("tt1234567", Some(1), 1, Some("First Light (1)"), None);
        assert_eq!(
            answer,
            OwnRating::Identified("tt1234568".into(), "7.4".into())
        );
    }

    #[test]
    fn a_padded_part_can_use_only_its_own_omdb_episode_score() {
        let (base, seen) = serve(vec![("GET","Season=1",200,
            r#"{"Season":"1","seriesID":"tt1234567","Episodes":[{"Episode":"1","Title":"First Light (2)","imdbID":"tt1234568","imdbRating":"6.3"},{"Episode":"2","Title":"First Light (1)","imdbID":"tt1234569","imdbRating":"7.4"}],"Response":"True"}"#.into())]);
        let mut client = lookup("key", &base, "", "");
        for (title, expected) in [
            (
                "First Light (01)",
                OwnRating::Identified("tt1234569".into(), "7.4".into()),
            ),
            (
                "First Light (02)",
                OwnRating::Identified("tt1234568".into(), "6.3".into()),
            ),
            ("First Light (03)", OwnRating::Later),
            ("First Light", OwnRating::Later),
        ] {
            assert_eq!(
                client.episode_rating_for("tt1234567", Some(1), 1, Some(title), None),
                expected,
                "{title}"
            );
        }
        assert_eq!(seen.lock().unwrap().len(), 1);
        assert!(!same_season_title(
            "First Light (1984)",
            "First Light (1985)"
        ));
        assert!(!same_season_title("First Light (1984)", "First Light"));
        assert!(!same_season_title("Episode (01)", "Episode (1)"));
        assert!(!same_episode_title("First Light (01)", "First Light"));
        assert!(!same_episode_title("Station 01 (01)", "Station 1 (1)"));
    }

    #[test]
    fn a_sparse_numbered_season_uses_the_unique_listed_position_and_caches_its_id() {
        let (base, seen) = serve(vec![
            (
                "GET",
                "Season=1&Episode=1",
                200,
                OMDB_PILOT.replace("9.0", "N/A"),
            ),
            (
                "GET",
                "Season=1",
                200,
                r#"{"Season":"1","seriesID":"tt0903747","Episodes":[
                {"Episode":"1","Title":"Pilot","imdbID":" n/a ","imdbRating":"8.7"},
                {"Episode":"2","Title":"Another","imdbID":"tt0959622"}
            ],"Response":"True"}"#
                    .into(),
            ),
        ]);
        let mut client = lookup("key", &base, "", "");
        for _ in 0..2 {
            let answer = client.episode_rating_for("tt0903747", Some(1), 2, Some("Pilot"), None);
            assert_eq!(
                answer,
                OwnRating::Identified("tt0959621".into(), "8.7".into())
            );
        }
        let log = seen.lock().unwrap();
        assert_eq!(log.len(), 2);
        assert!(log[1].target.contains("Season=1&Episode=1"));
    }

    #[test]
    fn sparse_season_details_must_confirm_the_title_parent_and_unique_id() {
        for detail in [
            OMDB_PILOT.replace("Pilot", "Different"),
            OMDB_PILOT.replace("Pilot", "N/A"),
            OMDB_PILOT.replace("tt0903747", "tt0903748"),
            OMDB_PILOT.replace("tt0959621", "tt0959622"),
            OMDB_PILOT.replace(r#""Episode":"1""#, r#""Episode":"2""#),
        ] {
            let (base, seen) = serve(vec![
                ("GET", "Season=1&Episode=1", 200, detail),
                (
                    "GET",
                    "Season=1",
                    200,
                    r#"{"Season":"1","Episodes":[
                    {"Episode":"1","Title":"Pilot","imdbRating":"8.7"},
                    {"Episode":"2","Title":"Another","imdbID":"tt0959622"}
                ],"Response":"True"}"#
                        .into(),
                ),
            ]);
            let mut client = lookup("key", &base, "", "");
            let answer = client.episode_rating_for("tt0903747", Some(1), 1, Some("Pilot"), None);
            assert_eq!(answer, OwnRating::Later);
            assert_eq!(seen.lock().unwrap().len(), 2);
        }
    }

    #[test]
    fn a_repeated_title_in_a_sparse_season_never_triggers_a_positional_guess() {
        let (base, seen) = serve(vec![(
            "GET",
            "Season=1",
            200,
            r#"{"Season":"1","Episodes":[
            {"Episode":"1","Title":"Pilot"},
            {"Episode":"2","Title":"Pilot (1)","imdbID":"tt0959622"}
        ],"Response":"True"}"#
                .into(),
        )]);
        let mut client = lookup("key", &base, "", "");
        let answer = client.episode_rating_for("tt0903747", Some(1), 1, Some("Pilot"), None);
        assert_eq!(answer, OwnRating::Later);
        assert_eq!(seen.lock().unwrap().len(), 1);
    }

    #[test]
    fn cached_detail_only_fills_its_own_unrated_season_entry() {
        for (detail, rating) in [
            (OMDB_PILOT.into(), "9.0"),
            (OMDB_PILOT.replace("9.0", "N/A"), ""),
            (OMDB_PILOT.replace("Pilot", "Another title"), ""),
            (OMDB_PILOT.replace(r#""seriesID":"tt0903747","#, ""), ""),
            (
                OMDB_PILOT.replace(r#""Episode":"1""#, r#""Episode":"2""#),
                "",
            ),
            (OMDB_PILOT.replace(r#""Season":"1""#, r#""Season":"2""#), ""),
        ] {
            let (base, seen) = serve(vec![
                ("GET", "i=tt0959621", 200, detail),
                (
                    "GET",
                    "Season=1",
                    200,
                    r#"{"Season":"1","seriesID":"tt0903747","Episodes":[
                    {"Episode":"1","Title":"Pilot","imdbID":"tt0959621","imdbRating":"N/A"},
                    {"Episode":"2","Title":"Another","imdbID":"tt0959622","imdbRating":"N/A"}
                ],"Response":"True"}"#
                        .into(),
                ),
            ]);
            let mut client = lookup("key", &base, "", "");
            let _ = client.episode_rating_for("tt0903747", Some(1), 1, None, Some("tt0959621"));
            // The provider order differs from the local order.
            assert_eq!(
                client.episode_rating_for("tt0903747", Some(1), 2, Some("Pilot"), None),
                OwnRating::Identified("tt0959621".into(), rating.into())
            );
            assert_eq!(
                client.episode_rating_for("tt0903747", Some(1), 1, Some("Another"), None),
                OwnRating::Identified("tt0959622".into(), String::new())
            );
            assert_eq!(seen.lock().unwrap().len(), 2);
        }
    }

    #[test]
    fn pinned_episode_reuses_only_its_own_verified_cached_season_score() {
        let missing = OMDB_PILOT.replace("9.0", "N/A");
        for (detail, listed_id, expected) in [
            (missing.clone(), "tt0959621", "8.7"),
            (OMDB_PILOT.into(), "tt0959621", "9.0"),
            (missing.clone(), "tt0959699", ""),
            (
                missing.replace(r#""seriesID":"tt0903747","#, ""),
                "tt0959621",
                "",
            ),
            (
                missing.replace(r#""Episode":"1""#, r#""Episode":"2""#),
                "tt0959621",
                "",
            ),
            (
                missing.replace(r#""Season":"1""#, r#""Season":"2""#),
                "tt0959621",
                "",
            ),
        ] {
            let (base, seen) = serve(vec![
                (
                    "GET",
                    "Season=1",
                    200,
                    format!(
                        r#"{{"Season":"1","seriesID":"tt0903747","Episodes":[
                    {{"Episode":"1","Title":"Pilot","imdbID":"{listed_id}","imdbRating":"8.7"}},
                    {{"Episode":"2","Title":"Another","imdbID":"tt0959622","imdbRating":"7.4"}}
                    ],"Response":"True"}}"#
                    ),
                ),
                ("GET", "i=tt0959621", 200, detail),
            ]);
            let mut client = lookup("key", &base, "", "");
            assert_eq!(
                client.episode_rating_for("tt0903747", Some(1), 2, Some("Another"), None),
                OwnRating::Identified("tt0959622".into(), "7.4".into())
            );
            assert_eq!(
                client.episode_rating_for("tt0903747", Some(1), 1, None, Some("tt0959621")),
                OwnRating::Found(expected.into())
            );
            assert_eq!(seen.lock().unwrap().len(), 2);
        }
    }

    #[test]
    fn an_absolute_episode_keeps_a_verified_season_score_when_the_detail_has_none() {
        for (detail_score, listed_id, expected) in [
            ("N/A", "tt0959621", "8.7"),
            ("9.0", "tt0959621", "9.0"),
            ("N/A", "N/A", ""),
        ] {
            let (base, _seen) = serve(vec![
                (
                    "GET",
                    "Season=1&Episode=1",
                    200,
                    OMDB_PILOT.replace("9.0", detail_score),
                ),
                (
                    "GET",
                    "Season=1",
                    200,
                    format!(
                        r#"{{"Season":"1","Episodes":[{{"Episode":"1","Title":"Pilot","imdbID":"{listed_id}","imdbRating":"8.7"}}],"Response":"True"}}"#
                    ),
                ),
                ("GET", "i=tt0903747", 200, OMDB_SERIES.into()),
            ]);
            let mut client = lookup("key", &base, "", "");
            let answer = client.episode_rating_for("tt0903747", None, 1, Some("Pilot"), None);
            assert_eq!(
                answer,
                OwnRating::Identified("tt0959621".into(), expected.into())
            );
        }
    }

    #[test]
    fn absolute_episode_details_can_fill_sparse_rows_but_never_break_title_ties() {
        let check = |rows: &str, detail: String, expected: Option<&str>| {
            let (base, seen) = serve(vec![
                ("GET", "Season=1&Episode=1", 200, detail),
                (
                    "GET",
                    "Season=1",
                    200,
                    format!(
                        r#"{{"Season":"1","seriesID":"tt0903747","Episodes":[{rows}],"Response":"True"}}"#
                    ),
                ),
                ("GET", "i=tt0903747", 200, OMDB_SERIES.into()),
            ]);
            let mut client = lookup("key", &base, "", "");
            let answer = client.episode_rating_for("tt0903747", None, 1, expected, None);
            assert_eq!(seen.lock().unwrap().len(), 3);
            answer
        };
        let sparse = r#"{"Episode":"1"}"#;
        let confirmed = r#"{"Episode":"1","Title":"Pilot","imdbID":"tt0959621"}"#;
        assert_eq!(
            check(confirmed, OMDB_PILOT.into(), Some("Pilot (1)")),
            OwnRating::Identified("tt0959621".into(), "9.0".into())
        );
        for rows in [
            sparse,
            r#"{"Episode":"1","Title":"Pilot"}"#,
            r#"{"Episode":"1","imdbID":"tt0959621"}"#,
            r#"{"Episode":"1","Title":"Pilot (2)","imdbID":"tt0959621"}"#,
            r#"{"Episode":"1","Title":"Pilot","imdbID":"tt0959621"},{"Episode":"2","Title":"Pilot (2)"}"#,
        ] {
            assert_eq!(
                check(rows, OMDB_PILOT.into(), Some("Pilot (1)")),
                OwnRating::Later
            );
        }
        assert_eq!(
            check(
                confirmed,
                OMDB_PILOT.replace("Pilot", "Pilot (2)"),
                Some("Pilot (1)")
            ),
            OwnRating::Later
        );
        assert_eq!(
            check(sparse, OMDB_PILOT.into(), Some("Pilot")),
            OwnRating::Identified("tt0959621".into(), "9.0".into())
        );
        assert_eq!(
            check(sparse, OMDB_PILOT.into(), None),
            OwnRating::Numbered("tt0959621".into(), "9.0".into())
        );
        for rows in [
            r#"{"Episode":"1","Title":"Pilot"},{"Episode":"2","Title":"Pilot (1)"}"#,
            r#"{"Episode":"1","Title":"Different"}"#,
            r#"{"Episode":"1"},{"Episode":"2","Title":"Pilot"}"#,
            r#"{"Episode":"1","imdbID":"tt0959622"}"#,
        ] {
            assert_eq!(
                check(rows, OMDB_PILOT.into(), Some("Pilot")),
                OwnRating::Later
            );
        }
        for detail in [
            OMDB_PILOT.replace("Pilot", "Different"),
            OMDB_PILOT.replace("tt0903747", "tt0903748"),
            OMDB_PILOT.replace("tt0959621", "tt0903747"),
            OMDB_PILOT.replace(r#""Episode":"1""#, r#""Episode":"2""#),
        ] {
            assert_eq!(check(sparse, detail, Some("Pilot")), OwnRating::Later);
        }
    }

    use super::*;
    use crate::Core::{models::FileFingerprint, test_server::serve};

    fn parsed(title: &str, season: Option<u32>, episode: Option<u32>) -> ParsedMediaFilename {
        ParsedMediaFilename {
            title: title.into(),
            season,
            episode,
            ..ParsedMediaFilename::default()
        }
    }

    fn facts(name: &str) -> FileFacts {
        FileFacts {
            raw_filename: name.into(),
            file_path: format!("/tv/{name}"),
            fingerprint: FileFingerprint {
                size_bytes: 10,
                modified_unix_secs: 20,
                modified_subsec_nanos: 0,
                object: None,
            },
        }
    }

    fn tvdb_routes(episodes: &str) -> Vec<(&'static str, &'static str, u16, String)> {
        vec![
            ("POST", "/v4/login", 200, r#"{"status":"success","data":{"token":"t"}}"#.to_string()),
            ("GET", "/v4/search", 200, r#"{"status":"success","data":[
                {"tvdb_id":"81189","name":"Breaking Bad","year":"2008","translations":{"eng":"Breaking Bad"}}
            ]}"#.to_string()),
            ("GET", "/v4/series/81189/extended", 200, r#"{"status":"success","data":{
                "id":81189,"name":"Breaking Bad","firstAired":"2008-01-20","lastAired":"2013-09-29",
                "status":{"name":"Ended"},"image":"https://artworks.thetvdb.com/bb.jpg",
                "overview":"Series overview","genres":[{"name":"Drama"},{"name":"Suspense"}],
                "remoteIds":[{"id":"tt0903747","sourceName":"IMDB"}]
            }}"#.to_string()),
            ("GET", "/v4/series/81189/episodes/official/eng", 200, format!(
                r#"{{"status":"success","data":{{"episodes":[{episodes}]}},"links":{{"next":null}}}}"#
            )),
        ]
    }

    const EPISODES: &str = r#"
        {"id":349232,"seasonNumber":1,"number":1,"name":"Pilot","overview":"TVDb plot","runtime":58},
        {"id":349235,"seasonNumber":1,"number":2,"name":"Cat's in the Bag...","runtime":48},
        {"id":438913,"seasonNumber":2,"number":1,"name":"Seven Thirty-Seven"}"#;

    const OMDB_SERIES: &str = r#"{"Title":"Breaking Bad","Year":"2008–2013","Type":"series",
        "imdbID":"tt0903747","totalSeasons":"5","imdbRating":"9.5","Genre":"Crime, Drama, Thriller",
        "Poster":"https://m.media-amazon.com/bb.jpg","Plot":"OMDb series plot","Response":"True"}"#;
    const OMDB_PILOT: &str = r#"{"Title":"Pilot","Season":"1","Episode":"1","imdbID":"tt0959621",
        "imdbRating":"9.0","Runtime":"58 min","Director":"Vince Gilligan","Plot":"OMDb plot",
        "Genre":"Crime, Drama, Thriller","seriesID":"tt0903747","Type":"episode","Response":"True"}"#;

    fn lookup(omdb_key: &str, omdb_base: &str, tvdb_key: &str, tvdb_base: &str) -> Lookup {
        lookup_with_tmdb(
            omdb_key,
            omdb_base,
            tvdb_key,
            tvdb_base,
            "",
            "http://127.0.0.1:9",
        )
    }

    fn lookup_with_tmdb(
        omdb_key: &str,
        omdb_base: &str,
        tvdb_key: &str,
        tvdb_base: &str,
        tmdb_token: &str,
        tmdb_base: &str,
    ) -> Lookup {
        Lookup::with_clients(
            OmdbClient::with_endpoint(omdb_key.into(), None, format!("{omdb_base}/"), true),
            TvdbClient::with_endpoint(
                TvdbCredentials::new(tvdb_key, ""),
                None,
                format!("{tvdb_base}/v4"),
                true,
            ),
            TmdbClient::with_endpoint(
                TmdbToken::new(tmdb_token),
                None,
                format!("{tmdb_base}/3"),
                true,
            ),
        )
    }

    fn found(looked: Looked) -> (AxonCatalogRecord, Option<(String, SeriesInfo)>) {
        match looked {
            Looked::Found(record, info) => (*record, info),
            other => panic!("expected a record, got {other:?}"),
        }
    }

    #[test]
    fn missing_native_dates_keep_the_year_in_episode_and_shared_series_info() {
        let mut file = parsed("Breaking Bad", Some(1), Some(1));
        file.year = Some("2008".into());
        let mut tvdb = tvdb_routes(EPISODES);
        tvdb[2].3 = tvdb[2].3.replace("2008-01-20", "");
        let mut tmdb = tmdb_show_routes(false, ("/3/tv/1396/season/1", TMDB_SEASON_ONE));
        tmdb[1].3 = tmdb[1].3.replace("2008-01-20", "");
        let (tv_base, _tv_server) = serve(tvdb);
        let (tm_base, _tm_server) = serve(tmdb);
        for mut provider in [
            lookup("", "", "key", &tv_base),
            lookup_with_tmdb("", "", "", "", "key", &tm_base),
        ] {
            let (record, series) =
                found(provider.resolve(&file, facts("Breaking Bad (2008) S01E01.mkv"), 5));
            let AxonCatalogRecord::TvSeriesEpisode { year_display, .. } = record else {
                panic!()
            };
            assert_eq!(year_display, "2008");
            assert_eq!(series.unwrap().1.year_display, year_display);
        }
    }

    #[test]
    fn tvdb_finds_the_episode_and_omdb_adds_imdbs_data() {
        let (tvdb_base, tvdb_seen) = serve(tvdb_routes(EPISODES));
        let (omdb_base, omdb_seen) = serve(vec![
            ("GET", "Season=1&Episode=1", 200, OMDB_PILOT.to_string()),
            (
                "GET",
                "Season=1&Episode=2",
                200,
                r#"{"Response":"False","Error":"Episode not found!"}"#.to_string(),
            ),
            ("GET", "i=tt0903747", 200, OMDB_SERIES.to_string()),
        ]);
        let mut lookup = lookup("key", &omdb_base, "tvdb-key", &tvdb_base);
        let (record, info) = found(lookup.resolve(
            &parsed("Breaking Bad", Some(1), Some(1)),
            facts("BB.S01E01.mkv"),
            100,
        ));
        let AxonCatalogRecord::TvSeriesEpisode {
            show_name,
            year_display,
            series_imdb_id,
            episode_name,
            episode_imdb_id,
            details,
            series_tvdb_id,
            episode_tvdb_id,
            omdb_pending,
            last_lookup_unix_secs,
            ..
        } = &record
        else {
            panic!("an episode")
        };
        assert_eq!(show_name, "Breaking Bad");
        assert_eq!(year_display, "2008 - 2013");
        assert_eq!(series_imdb_id, "tt0903747");
        assert_eq!(episode_name, "Pilot");
        assert_eq!(episode_imdb_id, "tt0959621");
        assert_eq!(series_tvdb_id, "81189");
        assert_eq!(episode_tvdb_id, "349232");
        assert!(!omdb_pending);
        assert_eq!(*last_lookup_unix_secs, 100);
        // TVDb's plot and runtime, IMDb's rating, genres, and director, TVDb's poster.
        assert_eq!(details.plot, "TVDb plot");
        assert_eq!(details.runtime, "58 min");
        assert_eq!(details.imdb_rating, "9.0");
        assert_eq!(details.genre, "Crime, Drama, Thriller");
        assert_eq!(details.director, "Vince Gilligan");
        assert_eq!(details.poster_url, "https://artworks.thetvdb.com/bb.jpg");
        // TVDb's overview of the show, and IMDb's rating of it, for the show's page.
        assert_eq!(record.series_plot(), "Series overview");
        assert_eq!(record.series_imdb_rating(), "9.5");
        assert!(record.has_match());
        let (key, info) = info.expect("series info");
        assert_eq!(key, "id:tt0903747");
        assert_eq!(info.show_name, "Breaking Bad");
        assert_eq!(info.poster_url, "https://artworks.thetvdb.com/bb.jpg");
        assert_eq!(
            (info.plot.as_str(), info.imdb_rating.as_str()),
            ("Series overview", "9.5")
        );

        // The cached show supplies the second episode. Neither provider supplies its IMDb
        // ID, so its own rating and page remain empty.
        let (second, _) = found(lookup.resolve(
            &parsed("Breaking Bad", Some(1), Some(2)),
            facts("BB.S01E02.mkv"),
            100,
        ));
        assert!(
            matches!(&second, AxonCatalogRecord::TvSeriesEpisode { episode_name, episode_imdb_id, details, .. }
            if episode_name == "Cat's in the Bag..." && episode_imdb_id.is_empty()
                && details.imdb_rating.is_empty() && details.genre == "Crime, Drama, Thriller")
        );
        assert_eq!(tvdb_seen.lock().unwrap().len(), 5);
        assert_eq!(omdb_seen.lock().unwrap().len(), 3);
        assert!(lookup.omdb_problem().is_none() && lookup.tvdb_problem().is_none());
    }

    #[test]
    fn a_tvdb_cross_reference_checks_the_correct_episode_in_another_order() {
        let alternate = OMDB_PILOT
            .replace("Pilot", "Other episode")
            .replace("tt0959621", "tt0959622")
            .replace("9.0", "5.7")
            .replace("Vince Gilligan", "Wrong director");
        let detail = OMDB_PILOT.replace(r#""Episode":"1""#, r#""Episode":"3""#);
        for (numbered, exact, score, calls) in [
            (alternate.clone(), detail.clone(), "9.0", 3),
            // The page belongs to another series: nothing is taken from it.
            (alternate, detail.replace("tt0903747", "tt0903748"), "", 3),
            // An alternate title with the same verified ID needs no extra lookup.
            (OMDB_PILOT.replace("Pilot", "Le pilote"), detail, "9.0", 2),
        ] {
            let mut routes = tvdb_routes(EPISODES);
            routes.push((
                "GET",
                "/v4/episodes/349232/extended",
                200,
                r#"{"status":"success","data":{"id":349232,"seriesId":81189,
                    "remoteIds":[{"id":"tt0959621","sourceName":"IMDB"}]}}"#
                    .into(),
            ));
            let (tvdb, _tvdb) = serve(routes);
            let (omdb, log) = serve(vec![
                ("GET", "Season=1&Episode=1", 200, numbered),
                ("GET", "i=tt0903747", 200, OMDB_SERIES.into()),
                ("GET", "i=tt0959621", 200, exact),
            ]);
            let mut client = lookup("key", &omdb, "tvdb-key", &tvdb);
            let (row, _) = found(client.resolve(
                &parsed("Breaking Bad", Some(1), Some(1)),
                facts("BB.S01E01.mkv"),
                100,
            ));
            assert_eq!(row.title_imdb_id(), "tt0959621");
            assert_eq!(row.episode_numbers(), Some((Some(1), 1)));
            assert_eq!(row.details().imdb_rating, score);
            assert_eq!(
                row.details().director,
                if score.is_empty() {
                    ""
                } else {
                    "Vince Gilligan"
                }
            );
            assert_eq!(row.series_imdb_rating(), "9.5");
            assert!(!row.is_omdb_pending(), "OMDb has answered");
            assert!(client.omdb_problem().is_none());
            assert_eq!(log.lock().unwrap().len(), calls);
        }
    }

    #[test]
    fn when_omdb_is_out_of_requests_tvdbs_episode_waits_for_its_imdb_data() {
        let (tvdb_base, _server_tvdb_base) = serve(tvdb_routes(EPISODES));
        let (omdb_base, omdb_seen) = serve(vec![(
            "GET",
            "i=tt0903747",
            401,
            r#"{"Response":"False","Error":"Request limit reached!"}"#.to_string(),
        )]);
        let mut lookup = lookup("key", &omdb_base, "tvdb-key", &tvdb_base);
        for (episode, name) in [(1, "Pilot"), (2, "Cat's in the Bag...")] {
            let (record, _) = found(lookup.resolve(
                &parsed("Breaking Bad", Some(1), Some(episode)),
                facts("x.mkv"),
                100,
            ));
            assert!(record.is_omdb_pending(), "IMDb's data is still to come");
            assert!(record.has_match());
            assert!(
                matches!(&record, AxonCatalogRecord::TvSeriesEpisode { episode_name, details, .. }
                if episode_name == name && details.imdb_rating.is_empty() && details.genre == "Drama, Thriller")
            );
        }
        // OMDb was asked once, then given up for the rest of the scan.
        assert_eq!(omdb_seen.lock().unwrap().len(), 1);
        assert!(
            lookup
                .omdb_problem()
                .is_some_and(|p| p.contains("Request limit"))
        );
    }

    #[test]
    fn a_show_tvdb_does_not_know_goes_to_omdb() {
        let (tvdb_base, _server_tvdb_base) = serve(vec![
            (
                "POST",
                "/v4/login",
                200,
                r#"{"status":"success","data":{"token":"t"}}"#.to_string(),
            ),
            (
                "GET",
                "/v4/search",
                200,
                r#"{"status":"success","data":[]}"#.to_string(),
            ),
        ]);
        let (omdb_base, _server_omdb_base) = serve(vec![
            ("GET", "Season=1&Episode=2", 200, r#"{"Title":"Second","Season":"1","Episode":"2","imdbID":"tt7770002","imdbRating":"7.0","Response":"True"}"#.to_string()),
            ("GET", "t=Obscure", 200, r#"{"Title":"Obscure Show","Year":"2001","Type":"series","imdbID":"tt7770000","totalSeasons":"1","Response":"True"}"#.to_string()),
        ]);
        let mut lookup = lookup("key", &omdb_base, "tvdb-key", &tvdb_base);
        let (record, info) =
            found(lookup.resolve(&parsed("Obscure Show", Some(1), Some(2)), facts("o.mkv"), 5));
        assert!(
            matches!(&record, AxonCatalogRecord::TvSeriesEpisode { series_tvdb_id, episode_name, series_imdb_id, .. }
            if series_tvdb_id.is_empty() && episode_name == "Second" && series_imdb_id == "tt7770000")
        );
        assert_eq!(info.expect("series info").0, "id:tt7770000");
    }

    #[test]
    fn a_refused_tvdb_key_falls_back_to_omdb_and_is_not_tried_again() {
        let (tvdb_base, tvdb_seen) = serve(vec![(
            "POST",
            "/v4/login",
            401,
            r#"{"status":"failure","message":"InvalidAPIKey"}"#.to_string(),
        )]);
        let series = r#"{"Title":"Obscure Show","Year":"2001","Type":"series","imdbID":"tt7770000","Response":"True"}"#;
        let (omdb_base, _server_omdb_base) = serve(vec![
            (
                "GET",
                "Episode=1",
                200,
                r#"{"Title":"One","Season":"1","Episode":"1","imdbID":"tt7770001","Response":"True"}"#.to_string(),
            ),
            ("GET", "t=Obscure", 200, series.to_string()),
            (
                "GET",
                "Episode=2",
                200,
                r#"{"Title":"Two","Season":"1","Episode":"2","imdbID":"tt7770002","Response":"True"}"#.to_string(),
            ),
        ]);
        let mut lookup = lookup("key", &omdb_base, "tvdb-key", &tvdb_base);
        for episode in [1, 2] {
            let (record, _) = found(lookup.resolve(
                &parsed("Obscure Show", Some(1), Some(episode)),
                facts("o.mkv"),
                5,
            ));
            assert!(record.has_match());
        }
        assert_eq!(
            tvdb_seen.lock().unwrap().len(),
            1,
            "TVDb is given up after the refusal"
        );
        assert!(
            lookup
                .tvdb_problem()
                .is_some_and(|p| !p.contains("tvdb-key"))
        );
    }

    #[test]
    fn omdbs_no_match_waits_while_tvdb_cannot_be_asked() {
        let not_found = || r#"{"Response":"False","Error":"Series not found!"}"#.to_string();
        // TVDb is unreachable; OMDb knows neither show.
        let (omdb_base, omdb_seen) = serve(vec![
            ("GET", "t=Home+Video", 200, not_found()),
            ("GET", "s=Home+Video", 200, not_found()),
            ("GET", "t=Other+Home+Video", 200, not_found()),
            ("GET", "s=Other+Home+Video", 200, not_found()),
            ("GET", "t=Third+Home+Video", 200, not_found()),
            ("GET", "s=Third+Home+Video", 200, not_found()),
            ("GET", "t=Last+Home+Video", 200, not_found()),
            ("GET", "s=Last+Home+Video", 200, not_found()),
        ]);
        let mut shows = lookup("key", &omdb_base, "tvdb-key", "http://127.0.0.1:9");
        for title in [
            "Home Video",
            "Other Home Video",
            "Third Home Video",
            "Last Home Video",
        ] {
            assert_eq!(
                shows.resolve(&parsed(title, Some(1), Some(1)), facts("h.mkv"), 5),
                Looked::Later,
                "{title}"
            );
        }
        // TVDb was given up after three failures; OMDb was still asked about every file (its
        // title lookup, then its search).
        assert_eq!(omdb_seen.lock().unwrap().len(), 8);
        assert!(
            shows
                .tvdb_problem()
                .is_some_and(|p| p.contains("could not connect"))
        );

        // A movie is OMDb's alone: its "no match" (neither its title lookup nor its search
        // knows it) stands.
        let movie_not_found = || r#"{"Response":"False","Error":"Movie not found!"}"#.to_string();
        let (omdb_base, _server_omdb_base) = serve(vec![
            ("GET", "t=Birthday", 200, movie_not_found()),
            ("GET", "s=Birthday", 200, movie_not_found()),
        ]);
        let mut movies = lookup("key", &omdb_base, "tvdb-key", "http://127.0.0.1:9");
        let (record, _) = found(movies.resolve(&parsed("Birthday", None, None), facts("b.mkv"), 5));
        assert!(!record.has_match());
        assert_eq!(record.last_lookup_unix_secs(), 5);
    }

    #[test]
    fn with_only_a_tvdb_key_movies_wait_and_unknown_shows_are_unmatched() {
        let (tvdb_base, tvdb_seen) = serve(vec![
            (
                "POST",
                "/v4/login",
                200,
                r#"{"status":"success","data":{"token":"t"}}"#.to_string(),
            ),
            (
                "GET",
                "/v4/search",
                200,
                r#"{"status":"success","data":[]}"#.to_string(),
            ),
        ]);
        let mut lookup = lookup("", "http://127.0.0.1:9", "tvdb-key", &tvdb_base);
        assert!(lookup.has_any_key() && !lookup.has_omdb_key());
        // A movie needs OMDb: nothing is asked, and it is looked up once there is a key.
        assert_eq!(
            lookup.resolve(&parsed("The Matrix", None, None), facts("m.mkv"), 5),
            Looked::Later
        );
        assert!(tvdb_seen.lock().unwrap().is_empty());
        // TVDb's "no such show" stands: stamped, so it waits for the retry window.
        let (record, info) =
            found(lookup.resolve(&parsed("Home Video", Some(1), Some(1)), facts("h.mkv"), 5));
        assert!(!record.has_match());
        assert_eq!(record.last_lookup_unix_secs(), 5);
        assert!(info.is_none());
    }

    #[test]
    fn an_episode_missing_from_tvdbs_list_still_belongs_to_its_show() {
        let (tvdb_base, _server_tvdb_base) = serve(tvdb_routes(EPISODES));
        let mut lookup = lookup("", "http://127.0.0.1:9", "tvdb-key", &tvdb_base);
        let (record, info) =
            found(lookup.resolve(&parsed("Breaking Bad", Some(9), Some(9)), facts("x.mkv"), 5));
        assert!(
            matches!(&record, AxonCatalogRecord::TvSeriesEpisode { episode_name, episode_tvdb_id, series_tvdb_id, omdb_pending, details, .. }
            if episode_name == "Episode" && episode_tvdb_id.is_empty() && series_tvdb_id == "81189"
                && !omdb_pending && details.plot == "Series overview")
        );
        assert!(record.has_match());
        assert_eq!(record.series_group_key().as_deref(), Some("id:tt0903747"));
        // What the show is about, for its page, and for every episode of it the scan has.
        assert_eq!(record.series_plot(), "Series overview");
        let (group, info) = info.unwrap();
        assert_eq!(group, "id:tt0903747");
        assert_eq!(info.plot, "Series overview");
        // No page of its own, so its info page has nothing to open; Series Info opens the
        // series' TVDb page.
        let series_page = "https://thetvdb.com/dereferrer/series/81189".to_string();
        assert_eq!(record.info_link(), (String::new(), "Open on TVDb"));
        assert_eq!(
            models::series_info_link([&record]),
            (series_page, "Series Info")
        );
    }

    #[test]
    fn an_episode_without_a_season_is_the_shows_nth_and_keeps_no_season() {
        // The show's third episode is the first of season 2 (season 1 has two, the special in
        // season 0 does not count): no season is assumed.
        let (tvdb_base, _server_tvdb_base) = serve(tvdb_routes(EPISODES));
        let mut lookup = lookup("", "http://127.0.0.1:9", "tvdb-key", &tvdb_base);
        let (record, _) =
            found(lookup.resolve(&parsed("Breaking Bad", None, Some(3)), facts("x.mkv"), 5));
        assert!(
            matches!(&record, AxonCatalogRecord::TvSeriesEpisode { episode_name, season_number: None, episode_number: 3, episode_tvdb_id, .. }
            if episode_name == "Seven Thirty-Seven" && episode_tvdb_id == "438913"),
            "{record:?}"
        );
    }

    #[test]
    fn fix_match_with_a_tvdb_show_is_manual() {
        let (tvdb_base, _server_tvdb_base) = serve(tvdb_routes(EPISODES));
        let mut lookup = lookup("", "http://127.0.0.1:9", "tvdb-key", &tvdb_base);
        // The search route is not used: the show is chosen by its ID.
        let record = lookup
            .apply_tvdb_show(
                &TvdbShowRef::Id(81189),
                &parsed("BB", Some(2), Some(1)),
                facts("x.mkv"),
                5,
            )
            .expect("matched");
        assert!(record.is_manual_match());
        assert!(
            matches!(&record, AxonCatalogRecord::TvSeriesEpisode { episode_name, .. } if episode_name == "Seven Thirty-Seven")
        );
        // Its info page opens the episode's TVDb page; Series Info the show's.
        assert_eq!(
            record.info_link(),
            (
                "https://thetvdb.com/dereferrer/episode/438913".to_string(),
                "Open on TVDb"
            )
        );
        assert_eq!(
            models::series_info_link([&record]),
            (
                "https://thetvdb.com/dereferrer/series/81189".to_string(),
                "Series Info"
            )
        );
        let err = lookup
            .apply_tvdb_show(
                &TvdbShowRef::Id(81189),
                &parsed("BB", None, None),
                facts("x.mkv"),
                5,
            )
            .unwrap_err();
        assert!(err.contains("no episode number"), "{err}");
        // A show page TVDb does not have.
        let err = lookup
            .apply_tvdb_show(
                &TvdbShowRef::Slug("no-such-show".into()),
                &parsed("BB", Some(1), Some(1)),
                facts("x.mkv"),
                5,
            )
            .unwrap_err();
        assert_eq!(err, "TVDb has no show at thetvdb.com/series/no-such-show.");
    }

    // TMDB: movies first, and shows TVDb does not know.

    const TMDB_MATRIX: &str = r#"{"id":603,"title":"The Matrix","release_date":"1999-03-30",
        "imdb_id":"tt0133093","poster_path":"/matrix.jpg","overview":"TMDB plot","runtime":136,
        "genres":[{"name":"Action"},{"name":"Science Fiction"}]}"#;
    const OMDB_MATRIX: &str = r#"{"Title":"The Matrix","Year":"1999","imdbID":"tt0133093",
        "Type":"movie","imdbRating":"8.7","Genre":"Action, Sci-Fi","Runtime":"136 min",
        "Director":"Lana Wachowski, Lilly Wachowski","Plot":"OMDb plot",
        "Poster":"https://m.media-amazon.com/matrix.jpg","Response":"True"}"#;

    fn tmdb_movie_routes(with_credits: bool) -> Vec<(&'static str, &'static str, u16, String)> {
        let mut routes = Vec::new();
        if with_credits {
            routes.push((
                "GET",
                "/3/movie/603/credits",
                200,
                r#"{"id":603,"cast":[],"crew":[{"job":"Producer","name":"Joel Silver"},
                    {"job":"Director","name":"Lana Wachowski"},{"job":"Director","name":"Lilly Wachowski"}]}"#
                    .to_string(),
            ));
        }
        routes.push((
            "GET",
            "/3/search/movie",
            200,
            r#"{"results":[{"id":603,"title":"The Matrix","release_date":"1999-03-30"}]}"#
                .to_string(),
        ));
        routes.push(("GET", "/3/movie/603", 200, TMDB_MATRIX.to_string()));
        routes
    }

    #[test]
    fn a_movie_search_hit_without_details_is_a_miss_that_is_asked_about_once() {
        let mut routes = vec![
            (
                "GET",
                "/3/search/movie",
                200,
                r#"{"results":[{"id":603,"title":"The Matrix"}]}"#.into(),
            ),
            ("GET", "/3/movie/603", 404, "{}".into()),
        ];
        routes.extend(tmdb_movie_routes(true));
        let (base, seen) = serve(routes);
        let file = parsed("The Matrix", None, None);
        let mut scan = lookup_with_tmdb("", &base, "", &base, "token", &base);
        for (name, asked) in [("a.mkv", 2), ("b.mkv", 2)] {
            let (record, _) = found(scan.resolve(&file, facts(name), 5));
            assert!(!record.has_match());
            assert_eq!(record.last_lookup_unix_secs(), 5, "asked again in a week");
            assert_eq!(seen.lock().unwrap().len(), asked, "{name}");
        }
        assert!(scan.tmdb_problem().is_none());
        let mut scan = lookup_with_tmdb("", &base, "", &base, "token", &base);
        let (record, _) = found(scan.resolve(&file, facts("a.mkv"), 6));
        assert_eq!(record.movie_tmdb_id(), Some(603));
        assert_eq!(seen.lock().unwrap().len(), 5);
    }

    /// The Matrix, for the end of a scan that met something odd before.
    fn the_matrix() -> ParsedMediaFilename {
        ParsedMediaFilename {
            year: Some("1999".into()),
            ..parsed("The Matrix", None, None)
        }
    }

    #[test]
    fn a_show_numbered_straight_through_its_seasons_does_not_stop_the_asking() {
        let rows = |numbers: std::ops::Range<u32>, season: u32| {
            let rows: Vec<_> = numbers
                .map(|n| {
                    format!(
                        r#"{{"id":{},"show_id":37854,"season_number":{season},"episode_number":{n},"name":"Island {n}"}}"#,
                        9000 + n
                    )
                })
                .collect();
            format!(
                r#"{{"show_id":37854,"season_number":{season},"episodes":[{}]}}"#,
                rows.join(",")
            )
        };
        let mut routes = vec![
            (
                "GET",
                "/3/search/tv",
                200,
                r#"{"results":[{"id":37854,"name":"One Piece","first_air_date":"1999-10-20"}]}"#
                    .into(),
            ),
            (
                "GET",
                "/3/tv/37854?append",
                200,
                r#"{"id":37854,"name":"One Piece","first_air_date":"1999-10-20",
                    "number_of_seasons":2,"seasons":[{"season_number":0,"episode_count":34},
                    {"season_number":1,"episode_count":61},{"season_number":2,"episode_count":16}],
                    "external_ids":{"imdb_id":"tt0388629"}}"#
                    .into(),
            ),
            (
                "GET",
                "/episode/62/external_ids",
                200,
                r#"{"id":9062,"imdb_id":null}"#.into(),
            ),
            ("GET", "/3/tv/37854/season/2", 200, rows(62..78, 2)),
        ];
        routes.extend(tmdb_movie_routes(true));
        let (base, seen) = serve(routes);
        let mut scan = lookup_with_tmdb("", NOWHERE, "", NOWHERE, "token", &base);
        // TMDB's second season starts at 62, so a file's own S02E01 names none of its episodes.
        for episode in 1..=3 {
            let file = parsed("One Piece", Some(2), Some(episode));
            let (record, _) = found(scan.resolve(&file, facts("One Piece S02.mkv"), 5));
            assert!(record.has_match(), "the show is known");
            assert_eq!(record.episode_numbers(), Some((Some(2), episode)));
            assert!(matches!(
                &record,
                AxonCatalogRecord::TvSeriesEpisode { episode_tmdb_id, .. }
                if episode_tmdb_id.is_empty()
            ));
        }
        // A file numbered through the whole show, like the list, does.
        let file = parsed("One Piece", None, Some(62));
        let (record, _) = found(scan.resolve(&file, facts("One Piece - 62.mkv"), 5));
        assert!(matches!(
            &record,
            AxonCatalogRecord::TvSeriesEpisode { episode_name, .. } if episode_name == "Island 62"
        ));
        let (film, _) = found(scan.resolve(&the_matrix(), facts("The Matrix (1999).mkv"), 5));
        assert_eq!(film.movie_tmdb_id(), Some(603));
        assert!(scan.tmdb_problem().is_none());
        let lists = seen.lock().unwrap();
        let lists = lists.iter().filter(|r| r.target.ends_with("/season/2"));
        assert_eq!(lists.count(), 1);
    }

    #[test]
    fn a_season_that_contradicts_itself_is_asked_about_once_and_does_not_stop_the_asking() {
        let doubled = r#"{"episodes":[{"id":7,"episode_number":1},{"id":8,"episode_number":1}]}"#;
        let gap = r#"{"episodes":[{"id":7,"episode_number":1},{"id":9,"episode_number":3}]}"#;
        for (list, known) in [(doubled, false), (gap, true)] {
            let mut routes = tmdb_show_routes(false, ("/3/tv/1396/season/1", list));
            routes.push((
                "GET",
                "/episode/3/external_ids",
                200,
                r#"{"id":9,"imdb_id":null}"#.into(),
            ));
            routes.extend(tmdb_movie_routes(true));
            let (base, seen) = serve(routes);
            let mut scan = lookup_with_tmdb("", NOWHERE, "", NOWHERE, "token", &base);
            for (episode, known) in [(2, false), (3, known), (2, false), (4, false)] {
                let file = parsed("Breaking Bad", Some(1), Some(episode));
                let (record, _) = found(scan.resolve(&file, facts("BB.mkv"), 5));
                assert_eq!(record.has_match(), known, "{list}, episode {episode}");
                assert_eq!(record.last_lookup_unix_secs(), 5);
            }
            let (film, _) = found(scan.resolve(&the_matrix(), facts("M.mkv"), 5));
            assert_eq!(film.movie_tmdb_id(), Some(603));
            assert!(scan.tmdb_problem().is_none());
            let requests = seen.lock().unwrap();
            let lists = requests.iter().filter(|r| r.target.ends_with("/season/1"));
            assert_eq!(lists.count(), 1);
        }
    }

    #[test]
    fn a_show_tvdb_contradicts_itself_about_is_asked_about_once_and_left_to_tmdb() {
        let doubled = format!(
            "{EPISODES},{}",
            r#"{"id":349299,"seasonNumber":1,"number":2,"name":"Another second episode"}"#
        );
        let mut routes = tvdb_routes(&doubled);
        routes.extend(tmdb_show_routes(
            true,
            ("/3/tv/1396/season/1", TMDB_SEASON_ONE),
        ));
        let (base, seen) = serve(routes);
        let mut scan = lookup_with_tmdb("", NOWHERE, "tvdb-key", &base, "token", &base);
        for _ in 0..4 {
            let file = parsed("Breaking Bad", Some(1), Some(9));
            let (record, _) = found(scan.resolve(&file, facts("BB.S01E09.mkv"), 5));
            assert_eq!(record.series_group_key().as_deref(), Some("id:tt0903747"));
        }
        assert!(scan.tvdb_state.usable() && scan.tvdb_problem().is_none());
        let requests = seen.lock().unwrap();
        let searches = requests
            .iter()
            .filter(|r| r.target.starts_with("/v4/search"));
        assert_eq!(searches.count(), 1);
    }

    #[test]
    fn films_that_imdb_lists_as_episodes_get_their_ratings_and_do_not_stop_the_asking() {
        // TMDB lists these as films, IMDb (and so OMDb) as episodes of a series.
        let films = [
            ("379170", "The Abominable Bride", "tt3845232"),
            ("374430", "White Christmas", "tt3973198"),
            ("313106", "The Day of the Doctor", "tt2779318"),
        ];
        let part = |text: String| -> &'static str { Box::leak(text.into_boxed_str()) };
        let mut tmdb = Vec::new();
        let mut omdb = Vec::new();
        for (id, title, imdb) in films {
            tmdb.push((
                "GET",
                part(format!("/3/movie/{id}/credits")),
                200,
                format!(r#"{{"id":{id},"crew":[]}}"#),
            ));
            tmdb.push((
                "GET",
                "/3/search/movie",
                200,
                format!(r#"{{"results":[{{"id":{id},"title":"{title}"}}]}}"#),
            ));
            tmdb.push((
                "GET",
                part(format!("/3/movie/{id}")),
                200,
                format!(r#"{{"id":{id},"title":"{title}","imdb_id":"{imdb}"}}"#),
            ));
            omdb.push((
                "GET",
                part(format!("i={imdb}")),
                200,
                format!(
                    r#"{{"Title":"{title}","imdbID":"{imdb}","Type":"episode","imdbRating":"8.1","Response":"True"}}"#
                ),
            ));
        }
        tmdb.extend(tmdb_movie_routes(false));
        omdb.push(("GET", "i=tt0133093", 200, OMDB_MATRIX.to_string()));
        let (tmdb, _tmdb) = serve(tmdb);
        let (omdb, _omdb) = serve(omdb);
        let mut scan = lookup_with_tmdb("key", &omdb, "", NOWHERE, "token", &tmdb);
        for (_, title, _) in films {
            let file = parsed(title, None, None);
            let (record, _) = found(scan.resolve(&file, facts("a.mkv"), 5));
            assert_eq!(record.details().imdb_rating, "8.1", "{title}");
            assert!(!record.is_omdb_pending());
        }
        let (film, _) = found(scan.resolve(&the_matrix(), facts("m.mkv"), 5));
        assert_eq!(film.details().imdb_rating, "8.7");
        assert!(scan.omdb_problem().is_none());
    }

    #[test]
    fn titles_omdb_contradicts_itself_about_do_not_stop_the_asking() {
        // The three pages belong to other titles than the ones asked for.
        let odd = r#"{"Title":"Another","imdbID":"tt9999999","Type":"series","Response":"True"}"#;
        let (base, seen) = serve(vec![
            ("GET", "t=First", 200, odd.replace("tt9999999", "bad")),
            ("GET", "t=Second", 200, odd.replace("tt9999999", "bad")),
            ("GET", "t=Third", 200, odd.replace("tt9999999", "bad")),
            ("GET", "t=The+Matrix", 200, OMDB_MATRIX.into()),
        ]);
        let mut scan = lookup("key", &base, "", NOWHERE);
        for title in ["First", "Second", "Third"] {
            for episode in 1..=3 {
                let file = parsed(title, Some(1), Some(episode));
                let (record, _) = found(scan.resolve(&file, facts("x.mkv"), 5));
                assert!(!record.has_match());
                assert_eq!(record.last_lookup_unix_secs(), 5);
            }
        }
        let (film, _) = found(scan.resolve(&the_matrix(), facts("m.mkv"), 5));
        assert_eq!(film.details().imdb_rating, "8.7");
        assert!(scan.omdb_problem().is_none());
        assert_eq!(seen.lock().unwrap().len(), 4, "one request for each title");
    }

    #[test]
    fn a_title_that_keeps_failing_waits_while_the_others_are_asked_about() {
        // TMDB fails each time it is asked about this one show.
        let mut routes = vec![("GET", "/3/search/tv", 500, "{}".into()); 9];
        routes.extend(tmdb_movie_routes(true));
        let (base, seen) = serve(routes);
        let mut scan = lookup_with_tmdb("", NOWHERE, "", NOWHERE, "token", &base);
        for episode in 1..=5 {
            let file = parsed("Unlucky Show", Some(1), Some(episode));
            assert_eq!(scan.resolve(&file, facts("u.mkv"), 5), Looked::Later);
        }
        assert_eq!(
            seen.lock().unwrap().len(),
            9,
            "three files, three tries each"
        );
        let (film, _) = found(scan.resolve(&the_matrix(), facts("m.mkv"), 5));
        assert_eq!(film.movie_tmdb_id(), Some(603));
        assert!(
            scan.tmdb_problem()
                .is_some_and(|text| text.contains("HTTP 500"))
        );
    }

    #[test]
    fn an_outage_ends_the_asking_after_three_titles() {
        let mut scan = lookup_with_tmdb("", NOWHERE, "", NOWHERE, "token", NOWHERE);
        for title in ["One", "Two", "Three"] {
            assert!(scan.any_usable(), "{title}");
            assert_eq!(
                scan.resolve(&parsed(title, None, None), facts("x.mkv"), 5),
                Looked::Later
            );
        }
        assert!(!scan.any_usable());
        assert!(
            scan.tmdb_problem()
                .is_some_and(|text| text.contains("could not connect"))
        );
    }

    #[test]
    fn omdb_can_leave_the_series_id_of_an_episode_open() {
        for (parent, taken) in [
            (r#""seriesID":"tt0903747","#, true),
            ("", true),
            (r#""seriesID":"N/A","#, true),
            (r#""seriesID":"tt0903748","#, false),
        ] {
            let page = OMDB_PILOT.replace(r#""seriesID":"tt0903747","#, parent);
            let (tvdb, _tvdb) = serve(tvdb_routes(EPISODES));
            let (omdb, _omdb) = serve(vec![
                ("GET", "Season=1&Episode=1", 200, page),
                ("GET", "i=tt0903747", 200, OMDB_SERIES.into()),
            ]);
            let mut scan = lookup("key", &omdb, "tvdb-key", &tvdb);
            let file = parsed("Breaking Bad", Some(1), Some(1));
            let (record, _) = found(scan.resolve(&file, facts("BB.S01E01.mkv"), 7));
            let (id, rating) = if taken {
                ("tt0959621", "9.0")
            } else {
                ("", "")
            };
            assert_eq!(record.title_imdb_id(), id, "{parent}");
            assert_eq!(record.details().imdb_rating, rating, "{parent}");
            // The series page is fine either way.
            assert_eq!(record.series_imdb_rating(), "9.5");
            assert!(scan.omdb_problem().is_none());
        }
    }

    #[test]
    fn tmdb_identifies_a_movie_and_omdb_adds_imdbs_data() {
        let (tmdb_base, tmdb_seen) = serve(tmdb_movie_routes(true));
        let (omdb_base, omdb_seen) =
            serve(vec![("GET", "i=tt0133093", 200, OMDB_MATRIX.to_string())]);
        let mut lookup = lookup_with_tmdb(
            "key",
            &omdb_base,
            "",
            "http://127.0.0.1:9",
            "token",
            &tmdb_base,
        );
        let (record, info) = found(lookup.resolve(
            &ParsedMediaFilename {
                title: "The Matrix".into(),
                year: Some("1999".into()),
                ..ParsedMediaFilename::default()
            },
            facts("The.Matrix.1999.mkv"),
            100,
        ));
        assert!(info.is_none());
        let AxonCatalogRecord::Movie {
            title,
            year,
            imdb_id,
            imdb_url,
            details,
            tmdb_id,
            omdb_pending,
            last_lookup_unix_secs,
            ..
        } = &record
        else {
            panic!("a movie")
        };
        assert_eq!((title.as_str(), year.as_str()), ("The Matrix", "1999"));
        assert_eq!(imdb_id, "tt0133093");
        assert_eq!(imdb_url, "https://www.imdb.com/title/tt0133093/");
        assert_eq!(tmdb_id, "603");
        assert!(!omdb_pending);
        assert_eq!(*last_lookup_unix_secs, 100);
        // TMDB's plot, runtime, and poster; IMDb's rating, genres, and director.
        assert_eq!(details.plot, "TMDB plot");
        assert_eq!(details.runtime, "136 min");
        assert_eq!(
            details.poster_url,
            "https://image.tmdb.org/t/p/w342/matrix.jpg"
        );
        assert_eq!(details.imdb_rating, "8.7");
        assert_eq!(details.genre, "Action, Sci-Fi");
        assert_eq!(details.director, "Lana Wachowski, Lilly Wachowski");
        assert!(record.has_match());
        assert_eq!(record.primary_link().1, "IMDb");
        assert_eq!(record.info_link(), (imdb_url.clone(), "Open on IMDb"));
        // IMDb's director was to hand, so TMDB's credits were not asked for.
        assert_eq!(tmdb_seen.lock().unwrap().len(), 2);
        assert_eq!(omdb_seen.lock().unwrap().len(), 1);
        assert!(lookup.tmdb_problem().is_none() && lookup.omdb_problem().is_none());
    }

    #[test]
    fn an_empty_genre_list_from_omdb_cannot_hide_a_tmdb_movie_genre() {
        let (tmdb_base, _tmdb) = serve(tmdb_movie_routes(false));
        let reply = OMDB_MATRIX.replace("Action, Sci-Fi", r"N/A, , n/a, \\N, Unsorted");
        let (omdb_base, _omdb) = serve(vec![("GET", "i=tt0133093", 200, reply)]);
        let mut lookup = lookup_with_tmdb("key", &omdb_base, "", &tmdb_base, "token", &tmdb_base);
        let (record, _) =
            found(lookup.resolve(&parsed("The Matrix", None, None), facts("m.mkv"), 5));
        assert_eq!(record.details().genre, "Action, Sci-Fi");
        assert_eq!(crate::Core::shelf::shelf_of(&record), "Sci-Fi");
    }

    #[test]
    fn without_omdb_a_tmdb_movie_has_tmdbs_genres_and_directors() {
        let (tmdb_base, tmdb_seen) = serve(tmdb_movie_routes(true));
        let mut lookup = lookup_with_tmdb(
            "",
            "http://127.0.0.1:9",
            "",
            "http://127.0.0.1:9",
            "token",
            &tmdb_base,
        );
        let (record, _) =
            found(lookup.resolve(&parsed("The Matrix", None, None), facts("m.mkv"), 5));
        assert!(
            matches!(&record, AxonCatalogRecord::Movie { details, tmdb_id, omdb_pending: false, .. }
            if details.genre == "Action, Sci-Fi" && details.director == "Lana Wachowski, Lilly Wachowski"
                && details.imdb_rating.is_empty() && tmdb_id == "603"),
            "{record:?}"
        );
        assert_eq!(tmdb_seen.lock().unwrap().len(), 3);
    }

    #[test]
    fn when_omdb_is_out_of_requests_tmdbs_movie_waits_for_its_imdb_data() {
        let (tmdb_base, _server_tmdb_base) = serve(tmdb_movie_routes(true));
        let (omdb_base, _server_omdb_base) = serve(vec![(
            "GET",
            "i=tt0133093",
            401,
            r#"{"Response":"False","Error":"Request limit reached!"}"#.to_string(),
        )]);
        let mut lookup = lookup_with_tmdb(
            "key",
            &omdb_base,
            "",
            "http://127.0.0.1:9",
            "token",
            &tmdb_base,
        );
        let (record, _) =
            found(lookup.resolve(&parsed("The Matrix", None, None), facts("m.mkv"), 5));
        assert!(record.is_omdb_pending());
        assert!(record.has_match());
        assert!(matches!(&record, AxonCatalogRecord::Movie { details, .. }
            if details.imdb_rating.is_empty() && details.director == "Lana Wachowski, Lilly Wachowski"));
        assert!(lookup.omdb_problem().is_some());
    }

    #[test]
    fn a_movie_tmdb_does_not_know_goes_to_omdb() {
        let (tmdb_base, _server_tmdb_base) = serve(vec![(
            "GET",
            "/3/search/movie",
            200,
            r#"{"results":[]}"#.to_string(),
        )]);
        let (omdb_base, _server_omdb_base) = serve(vec![(
            "GET",
            "t=Birthday",
            200,
            r#"{"Title":"Birthday","Year":"2008","imdbID":"tt1234567","Type":"movie","Runtime":"90 min","Response":"True"}"#
                .to_string(),
        )]);
        let mut lookup = lookup_with_tmdb(
            "key",
            &omdb_base,
            "",
            "http://127.0.0.1:9",
            "token",
            &tmdb_base,
        );
        let (record, _) = found(lookup.resolve(&parsed("Birthday", None, None), facts("b.mkv"), 5));
        assert!(
            matches!(&record, AxonCatalogRecord::Movie { imdb_id, tmdb_id, .. }
            if imdb_id == "tt1234567" && tmdb_id.is_empty())
        );
    }

    #[test]
    fn a_refused_tmdb_token_is_given_up_and_what_omdb_cannot_identify_waits() {
        let (tmdb_base, tmdb_seen) = serve(vec![(
            "GET",
            "/3/search/movie",
            401,
            r#"{"status_code":7,"status_message":"Invalid API key","success":false}"#.to_string(),
        )]);
        let not_found = || r#"{"Response":"False","Error":"Movie not found!"}"#.to_string();
        let (omdb_base, _server_omdb_base) = serve(vec![
            ("GET", "t=Home+Video", 200, not_found()),
            ("GET", "s=Home+Video", 200, not_found()),
            ("GET", "t=Other+Video", 200, not_found()),
            ("GET", "s=Other+Video", 200, not_found()),
        ]);
        let mut lookup = lookup_with_tmdb(
            "key",
            &omdb_base,
            "",
            "http://127.0.0.1:9",
            "secret-token",
            &tmdb_base,
        );
        for title in ["Home Video", "Other Video"] {
            assert_eq!(
                lookup.resolve(&parsed(title, None, None), facts("h.mkv"), 5),
                Looked::Later,
                "TMDB may know {title} once its token is fixed"
            );
        }
        assert_eq!(tmdb_seen.lock().unwrap().len(), 1, "TMDB is given up");
        assert!(
            lookup
                .tmdb_problem()
                .is_some_and(|p| p.contains("refused") && !p.contains("secret-token"))
        );
    }

    /// `The.Daily.Show.2024.03.15.Guest.mkv`, as the reader of names gives it.
    fn of_a_day(day: u32, title: Option<&str>) -> ParsedMediaFilename {
        ParsedMediaFilename {
            episode_title: title.map(str::to_owned),
            ..parsed("The Daily Show", None, Some(day))
        }
    }

    fn position(looked: Looked) -> (bool, Option<(Option<u32>, u32)>, String) {
        let (record, _) = found(looked);
        let AxonCatalogRecord::TvSeriesEpisode { episode_name, .. } = &record else {
            panic!("expected an episode, got {record:?}");
        };
        (
            record.has_match(),
            record.episode_numbers(),
            episode_name.clone(),
        )
    }

    fn daily_tvdb() -> Vec<(&'static str, &'static str, u16, String)> {
        let mut routes = tvdb_routes(
            r#"
            {"id":1,"seasonNumber":0,"number":7,"name":"Extended","aired":"2024-03-14"},
            {"id":2,"seasonNumber":0,"number":8,"name":"Best of","aired":"2024-03-16"},
            {"id":3,"seasonNumber":28,"number":90,"name":"Old","aired":"2023-12-14"},
            {"id":4,"seasonNumber":29,"number":31,"name":"March 14, 2024","aired":"2024-03-14"},
            {"id":5,"seasonNumber":29,"number":32,"name":"A Guest","aired":"2024-03-15","overview":"TVDb plot"},
            {"id":6,"seasonNumber":29,"number":33,"name":"First Half","aired":"2024-03-18"},
            {"id":7,"seasonNumber":29,"number":34,"name":"Second Half","aired":"2024-03-18"}"#,
        );
        for route in &mut routes {
            route.3 = route.3.replace("Breaking Bad", "The Daily Show");
        }
        routes
    }

    #[test]
    fn a_daily_shows_episode_is_found_by_the_day_it_aired() {
        let (base, _seen) = serve(daily_tvdb());
        let mut client = lookup("", "", "key", &base);
        for (day, title, expected) in [
            (20240315, None, Some((29, 32, "A Guest"))),
            (20240315, Some("Another Name"), Some((29, 32, "A Guest"))),
            // The episode comes before the special of that day, which counts alone.
            (20240314, None, Some((29, 31, "March 14, 2024"))),
            (20240316, None, Some((0, 8, "Best of"))),
            // Of two on one day the title says which.
            (20240318, Some("Second Half"), Some((29, 34, "Second Half"))),
            (20240318, None, None),
            // TVDb does not list the day: any show can have that name.
            (20240401, None, None),
        ] {
            let looked = client.resolve(&of_a_day(day, title), facts("a.mkv"), 9);
            let expected = match expected {
                Some((season, number, name)) => {
                    (true, Some((Some(season), number)), name.to_owned())
                }
                None => (
                    false,
                    Some((None, day)),
                    title.unwrap_or("Episode").to_owned(),
                ),
            };
            assert_eq!(position(looked), expected, "{day} {title:?}");
        }
        // In Fix Match the show has been chosen, and stays without the day's episode.
        let show = TvdbShowRef::Id(81189);
        for (day, numbers) in [(20240315, (Some(29), 32)), (20240401, (None, 20240401))] {
            let record = client
                .apply_tvdb_show(&show, &of_a_day(day, None), facts("a.mkv"), 9)
                .unwrap();
            assert!(record.is_manual_match() && record.has_match());
            assert_eq!(record.episode_numbers(), Some(numbers));
        }
    }

    #[test]
    fn tmdb_is_asked_for_the_season_of_the_day() {
        let show = |premieres: [&str; 3]| {
            format!(
                r#"{{"id":2224,"name":"The Daily Show","first_air_date":"1996-07-22","status":"Returning Series",
                "seasons":[{{"season_number":0,"episode_count":1,"air_date":"1999-01-01"}},
                {{"season_number":27,"episode_count":9,"air_date":"{}"}},
                {{"season_number":28,"episode_count":9,"air_date":"{}"}},
                {{"season_number":29,"episode_count":9,"air_date":"{}"}}]}}"#,
                premieres[0], premieres[1], premieres[2]
            )
        };
        let season = |number: u32, rows: &str| {
            format!(r#"{{"season_number":{number},"episodes":[{rows}]}}"#)
        };
        let routes = |premieres| {
            vec![
                (
                    "GET",
                    "/3/search/tv",
                    200,
                    r#"{"results":[{"id":2224,"name":"The Daily Show"}]}"#.to_string(),
                ),
                (
                    "GET",
                    "/3/tv/2224?append_to_response=external_ids",
                    200,
                    show(premieres),
                ),
                (
                    "GET",
                    "/3/tv/2224/season/29",
                    200,
                    season(
                        29,
                        r#"{"id":32,"episode_number":32,"name":"A Guest","air_date":"2024-03-15"}"#,
                    ),
                ),
                (
                    "GET",
                    "/3/tv/2224/season/28",
                    200,
                    season(
                        28,
                        r#"{"id":9,"episode_number":9,"name":"Late","air_date":"2024-01-05"}"#,
                    ),
                ),
                (
                    "GET",
                    "/3/tv/2224/season/27",
                    200,
                    season(
                        27,
                        r#"{"id":1,"episode_number":1,"name":"Old","air_date":"2021-09-13"}"#,
                    ),
                ),
                (
                    "GET",
                    "/3/tv/2224/season/0",
                    200,
                    season(
                        0,
                        r#"{"id":70,"episode_number":1,"name":"Special","air_date":"2024-03-16"}"#,
                    ),
                ),
            ]
        };
        let dated = ["2021-09-13", "2023-01-17", "2024-02-12"];
        for (premieres, folder, day, expected, seasons) in [
            (dated, None, 20240315, Some((29, 32)), vec!["29"]),
            // A season can go on after the next is said to have begun.
            (dated, None, 20240105, Some((28, 9)), vec!["28"]),
            (
                ["2021-09-13", "2023-01-17", "2024-01-02"],
                None,
                20240105,
                Some((28, 9)),
                vec!["29", "28"],
            ),
            (dated, None, 20240316, Some((0, 1)), vec!["29", "28", "0"]),
            // The folder can say it when TMDB dates nothing.
            (["", "", ""], Some(29), 20240315, Some((29, 32)), vec!["29"]),
            (["", "", ""], None, 20240315, None, vec!["0"]),
            (dated, Some(31), 20240315, Some((29, 32)), vec!["29"]),
        ] {
            let (base, seen) = serve(routes(premieres));
            let mut client = lookup_with_tmdb("", "", "", "", "token", &base);
            let file = ParsedMediaFilename {
                season: folder,
                ..of_a_day(day, None)
            };
            let looked = position(client.resolve(&file, facts("a.mkv"), 9));
            let numbers = expected.map_or((folder, day), |(season, n)| (Some(season), n));
            assert_eq!(
                (looked.0, looked.1),
                (expected.is_some(), Some(numbers)),
                "{folder:?} {day}"
            );
            let asked = || -> Vec<String> {
                seen.lock()
                    .unwrap()
                    .iter()
                    .filter_map(|r| r.target.split_once("/season/").map(|(_, n)| n.to_owned()))
                    .filter(|season| !season.contains("/episode/"))
                    .collect()
            };
            assert_eq!(asked(), seasons, "{folder:?} {day}");
            // Another file of the same day needs no request.
            position(client.resolve(&file, facts("b.mkv"), 9));
            assert_eq!(asked(), seasons, "{folder:?} {day}");
        }
    }

    #[test]
    fn a_day_tvdb_does_not_list_is_looked_for_on_tmdb() {
        let (tvdb, _tvdb_seen) = serve(daily_tvdb());
        let (tmdb, _tmdb_seen) = serve(vec![
            ("GET", "/3/search/tv", 200, r#"{"results":[{"id":2224,"name":"The Daily Show"}]}"#.to_string()),
            ("GET", "/3/tv/2224?append_to_response=external_ids", 200, r#"{"id":2224,"name":"The Daily Show","seasons":[
                {"season_number":29,"episode_count":9,"air_date":"2024-02-12"}]}"#.to_string()),
            ("GET", "/3/tv/2224/season/29", 200, r#"{"episodes":[{"id":40,"episode_number":40,"name":"April","air_date":"2024-04-01"}]}"#.to_string()),
        ]);
        let mut client = lookup_with_tmdb("", "", "key", &tvdb, "token", &tmdb);
        let looked = client.resolve(&of_a_day(20240401, None), facts("a.mkv"), 9);
        assert_eq!(
            position(looked),
            (true, Some((Some(29), 40)), "April".into())
        );
    }

    #[test]
    fn a_season_of_days_that_tmdb_contradicts_itself_about_is_read_once() {
        let (tmdb, seen) = serve(vec![
            (
                "GET",
                "/3/search/tv",
                200,
                r#"{"results":[{"id":2224,"name":"The Daily Show"}]}"#.to_string(),
            ),
            (
                "GET",
                "/3/tv/2224?append_to_response=external_ids",
                200,
                r#"{"id":2224,"name":"The Daily Show","seasons":[
                {"season_number":29,"episode_count":9,"air_date":"2024-02-12"}]}"#
                    .to_string(),
            ),
            (
                "GET",
                "/3/tv/2224/season/29",
                200,
                r#"{"episodes":[{"id":40,"episode_number":40},{"id":40,"episode_number":41}]}"#
                    .to_string(),
            ),
        ]);
        let mut client = lookup_with_tmdb("", "", "", "", "token", &tmdb);
        for (day, file) in [(20240401, "a.mkv"), (20240402, "b.mkv")] {
            let looked = position(client.resolve(&of_a_day(day, None), facts(file), 9));
            assert_eq!((looked.0, looked.1), (false, Some((None, day))));
        }
        assert_eq!(seen.lock().unwrap().len(), 3);
        assert!(client.tmdb_problem().is_none());
    }

    #[test]
    fn omdb_alone_finds_the_day_by_halving_the_seasons() {
        let season = |number: u32| {
            let year = 1995 + number;
            format!(
                r#"{{"Season":"{number}","seriesID":"tt0115147","totalSeasons":"29","Episodes":[
                {{"Episode":"1","Title":"First","Released":"{year}-01-08","imdbID":"tt90{number:05}"}},
                {{"Episode":"2","Title":"Middle","Released":"{year}-06-01","imdbID":"tt91{number:05}"}},
                {{"Episode":"3","Title":"Last","Released":"{year}-12-14","imdbID":"tt92{number:05}"}}],"Response":"True"}}"#
            )
        };
        let mut routes = vec![(
            "GET",
            "t=The",
            200,
            r#"{"Title":"The Daily Show","Year":"1996–","Type":"series","imdbID":"tt0115147",
                "totalSeasons":"29","Response":"True"}"#
                .to_string(),
        )];
        for number in 1..=29u32 {
            let one: &'static str = format!("i=tt0115147&Season={number}&Episode=2").leak();
            let all: &'static str = format!("i=tt0115147&Season={number}").leak();
            routes.push(("GET", one, 200, format!(
                r#"{{"Title":"Middle","Season":"{number}","Episode":"2","imdbID":"tt91{number:05}","seriesID":"tt0115147",
                "imdbRating":"7.5","Type":"episode","Response":"True"}}"#
            )));
            routes.push(("GET", all, 200, season(number)));
        }
        // The server answers with the first route that fits, so the longer ones come first.
        routes.sort_by_key(|route| std::cmp::Reverse(route.1.len()));
        for (folder, day, expected) in [
            (None, 20180601, Some(23)),
            (None, 19960601, Some(1)),
            (None, 20240601, Some(29)),
            (Some(23), 20180601, Some(23)),
            (Some(22), 20180601, Some(23)),
            (Some(40), 20180601, None),
            (None, 20180602, None),
            (None, 20300101, None),
        ] {
            let (base, seen) = serve(routes.clone());
            let mut client = lookup("key", &base, "", "");
            let file = ParsedMediaFilename {
                season: folder,
                ..of_a_day(day, None)
            };
            let looked = position(client.resolve(&file, facts("a.mkv"), 9));
            let numbers = expected.map_or((folder, day), |season| (Some(season), 2));
            assert_eq!(
                (looked.0, looked.1),
                (expected.is_some(), Some(numbers)),
                "{folder:?} {day}"
            );
            let requests = seen.lock().unwrap().len();
            assert!(requests <= 8, "{folder:?} {day}: {requests} requests");
        }
    }

    fn tmdb_show_routes(
        with_imdb: bool,
        season: (&'static str, &'static str),
    ) -> Vec<(&'static str, &'static str, u16, String)> {
        let imdb = if with_imdb {
            r#","external_ids":{"imdb_id":"tt0903747"}"#
        } else {
            ""
        };
        vec![
            (
                "GET",
                "/3/search/tv",
                200,
                r#"{"results":[{"id":1396,"name":"Breaking Bad","first_air_date":"2008-01-20"}]}"#
                    .to_string(),
            ),
            (
                "GET",
                "/3/tv/1396?append_to_response=external_ids",
                200,
                format!(
                    r#"{{"id":1396,"name":"Breaking Bad","first_air_date":"2008-01-20",
                    "last_air_date":"2013-09-29","status":"Ended","poster_path":"/bb.jpg",
                    "overview":"TMDB series overview","genres":[{{"name":"Drama"}},{{"name":"Crime"}}],
                    "seasons":[{{"season_number":0,"episode_count":9}},{{"season_number":1,"episode_count":7}},
                               {{"season_number":2,"episode_count":13}}]{imdb}}}"#
                ),
            ),
            ("GET", season.0, 200, season.1.to_string()),
        ]
    }

    const TMDB_SEASON_ONE: &str = r#"{"episodes":[
        {"id":62085,"season_number":1,"episode_number":1,"name":"Pilot","overview":"TMDB plot","runtime":58,
         "crew":[{"job":"Director","name":"Vince Gilligan"}]},
        {"id":62086,"season_number":1,"episode_number":2,"name":"Cat's in the Bag...","runtime":48}]}"#;
    const TMDB_SEASON_TWO: &str = r#"{"episodes":[
        {"id":62092,"season_number":2,"episode_number":1,"name":"Seven Thirty-Seven","runtime":47,
         "crew":[{"job":"Director","name":"Bryan Cranston"}]}]}"#;

    #[test]
    fn a_show_tvdb_does_not_know_is_found_on_tmdb_and_omdb_adds_imdbs_data() {
        let (tvdb_base, _server_tvdb_base) = serve(vec![
            (
                "POST",
                "/v4/login",
                200,
                r#"{"status":"success","data":{"token":"t"}}"#.to_string(),
            ),
            (
                "GET",
                "/v4/search",
                200,
                r#"{"status":"success","data":[]}"#.to_string(),
            ),
        ]);
        let (tmdb_base, _server_tmdb_base) = serve(tmdb_show_routes(
            true,
            ("/3/tv/1396/season/1", TMDB_SEASON_ONE),
        ));
        let (omdb_base, _server_omdb_base) = serve(vec![
            ("GET", "Season=1&Episode=1", 200, OMDB_PILOT.to_string()),
            ("GET", "i=tt0903747", 200, OMDB_SERIES.to_string()),
        ]);
        let mut lookup = lookup_with_tmdb(
            "key", &omdb_base, "tvdb-key", &tvdb_base, "token", &tmdb_base,
        );
        let (record, info) = found(lookup.resolve(
            &parsed("Breaking Bad", Some(1), Some(1)),
            facts("BB.S01E01.mkv"),
            7,
        ));
        let AxonCatalogRecord::TvSeriesEpisode {
            show_name,
            year_display,
            series_imdb_id,
            episode_name,
            episode_imdb_id,
            details,
            series_tvdb_id,
            series_tmdb_id,
            episode_tmdb_id,
            omdb_pending,
            ..
        } = &record
        else {
            panic!("an episode")
        };
        assert_eq!(show_name, "Breaking Bad");
        assert_eq!(year_display, "2008 - 2013");
        assert_eq!(series_imdb_id, "tt0903747");
        assert_eq!(episode_name, "Pilot");
        assert_eq!(episode_imdb_id, "tt0959621");
        assert!(series_tvdb_id.is_empty());
        assert_eq!(
            (series_tmdb_id.as_str(), episode_tmdb_id.as_str()),
            ("1396", "62085")
        );
        assert!(!omdb_pending);
        // TMDB's plot, runtime, and poster; IMDb's rating, genres, and director.
        assert_eq!(details.plot, "TMDB plot");
        assert_eq!(details.runtime, "58 min");
        assert_eq!(details.poster_url, "https://image.tmdb.org/t/p/w342/bb.jpg");
        assert_eq!(details.imdb_rating, "9.0");
        assert_eq!(details.genre, "Crime, Drama, Thriller");
        assert_eq!(details.director, "Vince Gilligan");
        // What the show is about: TMDB's overview of it.
        assert_eq!(record.series_plot(), "TMDB series overview");
        let (group, info) = info.expect("series info");
        assert_eq!(group, "id:tt0903747");
        assert_eq!(info.plot, "TMDB series overview");
        // TVDb did not identify it: its info page opens IMDb's page for the episode (else
        // TMDB's), and Series Info the series' IMDb page.
        assert_eq!(record.primary_link().1, "IMDb");
        assert_eq!(
            record.info_link(),
            (record.primary_link().0, "Open on IMDb")
        );
        assert_eq!(
            models::series_info_link([&record]),
            (
                "https://www.imdb.com/title/tt0903747/".to_string(),
                "Series Info"
            )
        );
        let mut tmdb_only = record.clone();
        if let AxonCatalogRecord::TvSeriesEpisode {
            episode_imdb_id,
            episode_imdb_url,
            ..
        } = &mut tmdb_only
        {
            episode_imdb_id.clear();
            episode_imdb_url.clear();
        }
        let tmdb_episode = "https://www.themoviedb.org/tv/1396/season/1/episode/1".to_string();
        assert_eq!(tmdb_only.info_link(), (tmdb_episode, "Open on TMDB"));
    }

    #[test]
    fn with_only_a_tmdb_token_an_episode_without_a_season_is_the_shows_nth() {
        // The eighth episode is the first of season 2 (season 1 has seven; the specials do not
        // count). The show has no IMDb ID: it is grouped, and linked, by TMDB's.
        let (tmdb_base, tmdb_seen) = serve(tmdb_show_routes(
            false,
            ("/3/tv/1396/season/2", TMDB_SEASON_TWO),
        ));
        let mut lookup = lookup_with_tmdb(
            "",
            "http://127.0.0.1:9",
            "",
            "http://127.0.0.1:9",
            "token",
            &tmdb_base,
        );
        let (record, info) =
            found(lookup.resolve(&parsed("Breaking Bad", None, Some(8)), facts("e8.mkv"), 5));
        assert!(
            matches!(&record, AxonCatalogRecord::TvSeriesEpisode { episode_name, season_number: None, episode_number: 8, details, .. }
            if episode_name == "Seven Thirty-Seven" && details.director == "Bryan Cranston"
                && details.genre == "Drama, Crime"),
            "{record:?}"
        );
        assert!(record.has_match());
        assert_eq!(record.series_group_key().as_deref(), Some("tmdb:1396"));
        assert_eq!(info.unwrap().0, "tmdb:1396");
        // Without a season in the file, TMDB has no page for the episode, so its info page has
        // nothing to open (named for TVDb, looked to first); Series Info opens the show's TMDB
        // page.
        let show_page = "https://www.themoviedb.org/tv/1396".to_string();
        assert_eq!(record.info_link(), (String::new(), "Open on TVDb"));
        assert_eq!(
            models::series_info_link([&record]),
            (show_page, "Series Info")
        );
        assert_eq!(tmdb_seen.lock().unwrap().len(), 4);
    }

    #[test]
    fn a_season_tmdb_cannot_give_leaves_the_episode_for_later() {
        let (tmdb_base, _server_tmdb_base) = serve(vec![
            (
                "GET",
                "/3/search/tv",
                200,
                r#"{"results":[{"id":1396,"name":"Breaking Bad"}]}"#.to_string(),
            ),
            (
                "GET",
                "/3/tv/1396?append_to_response=external_ids",
                200,
                r#"{"id":1396,"name":"Breaking Bad","seasons":[{"season_number":1,"episode_count":7}]}"#
                    .to_string(),
            ),
            ("GET", "/3/tv/1396/season/1", 500, "{}".to_string()),
            ("GET", "/3/tv/1396/season/1", 502, "{}".to_string()),
            ("GET", "/3/tv/1396/season/1", 503, "{}".to_string()),
        ]);
        let mut lookup = lookup_with_tmdb(
            "",
            "http://127.0.0.1:9",
            "",
            "http://127.0.0.1:9",
            "token",
            &tmdb_base,
        );
        assert_eq!(
            lookup.resolve(&parsed("Breaking Bad", Some(1), Some(1)), facts("x.mkv"), 5),
            Looked::Later
        );
        assert!(
            lookup
                .tmdb_problem()
                .is_some_and(|p| p.contains("HTTP 503"))
        );
    }

    const TMDB_PILOT_BY_IMDB: &str = r#"{"movie_results":[],"tv_results":[],"tv_episode_results":[{"id":62085,"show_id":1396,"season_number":1,"episode_number":1}]}"#;

    fn fix_pilot_by_imdb(key: &str, known_parent: bool, reply: String) -> AxonCatalogRecord {
        let mut routes = tmdb_show_routes(known_parent, ("/3/tv/1396/season/1", TMDB_SEASON_ONE));
        routes.push(("GET", "/3/find/tt0959621", 200, TMDB_PILOT_BY_IMDB.into()));
        let (tmdb_base, _tmdb) = serve(routes);
        let (omdb_base, omdb) = serve(vec![
            ("GET", "i=tt0959621", 200, reply),
            ("GET", "i=tt0903747", 200, OMDB_SERIES.into()),
        ]);
        let mut lookup = lookup_with_tmdb(key, &omdb_base, "", NOWHERE, "token", &tmdb_base);
        let record = lookup
            .apply_imdb_via_tmdb(
                "tt0959621",
                &parsed("BB", Some(3), Some(9)),
                facts("BB.S03E09.mkv"),
                5,
            )
            .unwrap()
            .unwrap();
        let calls = omdb.lock().unwrap();
        if key.is_empty() {
            assert!(calls.is_empty());
        } else {
            assert_eq!(calls.len(), if known_parent { 2 } else { 1 });
            assert!(calls.iter().any(|r| r.target.contains("i=tt0959621")));
            assert!(
                calls
                    .iter()
                    .all(|r| !r.target.contains("Season=") && !r.target.contains("Episode="))
            );
        }
        assert!(matches!(&record, AxonCatalogRecord::TvSeriesEpisode {
            episode_tmdb_id, episode_imdb_id, episode_name, manual_match: true, ..
        } if episode_tmdb_id == "62085" && episode_imdb_id == "tt0959621" && episode_name == "Pilot"));
        assert_eq!(record.episode_numbers(), Some((Some(1), 1)));
        record
    }

    #[test]
    fn fixing_a_tmdb_episode_without_a_series_page_checks_its_own_imdb_id() {
        let mut routes = tmdb_show_routes(false, ("/3/tv/1396/season/1", TMDB_SEASON_ONE));
        routes.push((
            "GET",
            "/3/tv/1396/season/1/episode/1/external_ids",
            200,
            r#"{"id":62085,"imdb_id":"tt0959621"}"#.into(),
        ));
        let (tmdb, _tmdb) = serve(routes);
        let (omdb, log) = serve(vec![("GET", "i=tt0959621", 200, OMDB_PILOT.into())]);
        let mut client = lookup_with_tmdb("key", &omdb, "", NOWHERE, "token", &tmdb);
        let row = client
            .apply_tmdb(
                &TmdbRef::Show {
                    id: 1396,
                    episode: Some((1, 1)),
                },
                &parsed("BB", Some(3), Some(9)),
                facts("BB.S03E09.mkv"),
                5,
            )
            .unwrap();
        assert!(row.is_manual_match());
        assert_eq!(row.title_imdb_id(), "tt0959621");
        assert_eq!(row.episode_numbers(), Some((Some(1), 1)));
        assert_eq!(row.details().imdb_rating, "9.0");
        assert!(row.series_imdb_rating().is_empty());
        assert_eq!(log.lock().unwrap().len(), 1);
    }

    #[test]
    fn fix_match_uses_the_selected_imdb_episode_when_providers_number_it_differently() {
        let reply = OMDB_PILOT.replace(
            r#""Season":"1","Episode":"1""#,
            r#""Season":"0","Episode":"4""#,
        );
        for known_parent in [true, false] {
            let record = fix_pilot_by_imdb("key", known_parent, reply.clone());
            assert_eq!(record.details().imdb_rating, "9.0");
            assert_eq!(record.details().genre, "Crime, Drama, Thriller");
            assert_eq!(record.details().plot, "TMDB plot");
            assert_eq!(
                record.series_imdb_rating(),
                if known_parent { "9.5" } else { "" }
            );
            assert!(matches!(
                record,
                AxonCatalogRecord::TvSeriesEpisode {
                    omdb_pending: false,
                    ..
                }
            ));
        }
        let offline = fix_pilot_by_imdb("", true, reply);
        assert!(offline.details().imdb_rating.is_empty());
        assert!(matches!(
            offline,
            AxonCatalogRecord::TvSeriesEpisode {
                omdb_pending: false,
                ..
            }
        ));
    }

    #[test]
    fn fix_match_rejects_other_titles_and_series_scores_for_a_selected_imdb_episode() {
        for reply in [
            OMDB_PILOT.replace("tt0959621", "tt0959622"),
            OMDB_PILOT.replace("tt0903747", "tt0903748"),
            OMDB_PILOT.replace(r#""Type":"episode""#, r#""Type":"movie""#),
        ] {
            let record = fix_pilot_by_imdb("key", true, reply);
            assert!(record.details().imdb_rating.is_empty());
            assert_eq!(record.details().genre, "Crime, Drama, Thriller");
            assert_eq!(record.series_imdb_rating(), "9.5");
            assert!(!record.is_omdb_pending(), "OMDb has answered");
        }
        let unrated = fix_pilot_by_imdb("key", true, OMDB_PILOT.replace("9.0", "N/A"));
        assert!(unrated.details().imdb_rating.is_empty());
        assert_eq!(unrated.series_imdb_rating(), "9.5");
    }

    #[test]
    fn fix_match_with_tmdb_titles_and_imdb_ids_is_manual() {
        let mut routes = tmdb_movie_routes(true);
        routes.extend(tmdb_show_routes(
            true,
            ("/3/tv/1396/season/1", TMDB_SEASON_ONE),
        ));
        routes.push((
            "GET",
            "/3/find/tt0959621",
            200,
            TMDB_PILOT_BY_IMDB.to_string(),
        ));
        routes.push((
            "GET",
            "/3/find/tt0000001",
            200,
            r#"{"movie_results":[],"tv_results":[],"tv_episode_results":[]}"#.to_string(),
        ));
        let (tmdb_base, _server_tmdb_base) = serve(routes);
        let mut lookup = lookup_with_tmdb(
            "",
            "http://127.0.0.1:9",
            "",
            "http://127.0.0.1:9",
            "token",
            &tmdb_base,
        );
        // A movie, by its TMDB ID, whatever the file is named.
        let movie = lookup
            .apply_tmdb(
                &TmdbRef::Movie(603),
                &parsed("Wrong Name", None, None),
                facts("w.mkv"),
                5,
            )
            .expect("matched");
        assert!(movie.is_manual_match());
        assert!(
            matches!(&movie, AxonCatalogRecord::Movie { title, tmdb_id, .. } if title == "The Matrix" && tmdb_id == "603")
        );
        // One episode, named by its address: its own numbers, not the file's.
        let episode = lookup
            .apply_tmdb(
                &TmdbRef::Show {
                    id: 1396,
                    episode: Some((1, 2)),
                },
                &parsed("BB", Some(3), Some(9)),
                facts("x.mkv"),
                5,
            )
            .expect("matched");
        assert!(
            matches!(&episode, AxonCatalogRecord::TvSeriesEpisode { episode_name, season_number: Some(1), episode_number: 2, manual_match: true, .. }
            if episode_name == "Cat's in the Bag...")
        );
        // `tmdb:1396` on an episode file is the show; the file's numbers pick the episode.
        let either = lookup
            .apply_tmdb(
                &TmdbRef::Either(1396),
                &parsed("BB", Some(1), Some(1)),
                facts("x.mkv"),
                5,
            )
            .expect("matched");
        assert!(
            matches!(&either, AxonCatalogRecord::TvSeriesEpisode { episode_name, .. } if episode_name == "Pilot")
        );
        let err = lookup
            .apply_tmdb(
                &TmdbRef::Show {
                    id: 1396,
                    episode: None,
                },
                &parsed("BB", None, None),
                facts("x.mkv"),
                5,
            )
            .unwrap_err();
        assert!(err.contains("no episode number"), "{err}");
        // An IMDb episode ID, found on TMDB.
        let by_imdb = lookup
            .apply_imdb_via_tmdb(
                "tt0959621",
                &parsed("BB", Some(5), Some(5)),
                facts("x.mkv"),
                5,
            )
            .expect("asked")
            .expect("known to TMDB");
        assert!(
            matches!(&by_imdb, AxonCatalogRecord::TvSeriesEpisode { episode_name, season_number: Some(1), episode_number: 1, manual_match: true, .. }
            if episode_name == "Pilot")
        );
        // An ID TMDB does not know is left to OMDb.
        assert!(
            lookup
                .apply_imdb_via_tmdb("tt0000001", &parsed("BB", None, None), facts("x.mkv"), 5)
                .expect("asked")
                .is_none()
        );
    }

    /// An episode of Breaking Bad catalogued with the series' IDs given.
    fn identified(tvdb: &str, tmdb: &str, imdb: &str) -> AxonCatalogRecord {
        let mut record =
            unmatched_record(&parsed("Breaking Bad", Some(1), Some(1)), facts("e.mkv"), 5);
        if let AxonCatalogRecord::TvSeriesEpisode {
            series_tvdb_id,
            series_tmdb_id,
            series_imdb_id,
            ..
        } = &mut record
        {
            *series_tvdb_id = tvdb.into();
            *series_tmdb_id = tmdb.into();
            *series_imdb_id = imdb.into();
        }
        record
    }

    #[test]
    fn native_cross_references_preserve_a_score_with_an_empty_or_placeholder_field() {
        for tvdb in [false, true] {
            for placeholder in ["", "  ", " N/A ", "n/a"] {
                let mut record = identified("15", "41", "tt1000001");
                if let AxonCatalogRecord::TvSeriesEpisode {
                    episode_tvdb_id,
                    episode_tmdb_id,
                    episode_imdb_id,
                    ..
                } = &mut record
                {
                    let native = if tvdb {
                        episode_tvdb_id
                    } else {
                        episode_tmdb_id
                    };
                    *native = "16".into();
                    *episode_imdb_id = placeholder.into();
                }
                record.set_title_imdb_rating("7.4");
                record.set_imdb_rated_unix_secs(20);
                let request = NativeEpisode::from_record(&record).unwrap();
                assert!(request.apply_to(&mut record, Some("tt1000002"), 30));
                assert_eq!(record.title_imdb_id(), "tt1000002");
                assert_eq!(record.details().imdb_rating, "7.4");
                assert_eq!(record.imdb_listed_unix_secs(), 30);
                assert_eq!(record.imdb_rated_unix_secs(), 0);
                assert!(NativeEpisode::from_record(&record).is_none());
            }
        }
    }

    #[test]
    fn a_late_native_cross_reference_respects_an_imported_id_or_page() {
        let mut record = identified("15", "", "tt1000001");
        if let AxonCatalogRecord::TvSeriesEpisode {
            episode_tvdb_id, ..
        } = &mut record
        {
            *episode_tvdb_id = "16".into();
        }
        let request = NativeEpisode::from_record(&record).unwrap();
        for (field, page) in [
            (" TT1000003 ", ""),
            ("TT1000003", "https://www.imdb.com/title/tt1000003/"),
            ("", "https://www.imdb.com/title/tt1000003/"),
            ("TT1000002", "https://www.imdb.com/title/tt1000003/"),
            ("", "https://example.org/title/tt1000003/"),
        ] {
            let mut live = record.clone();
            if let AxonCatalogRecord::TvSeriesEpisode {
                episode_imdb_id,
                episode_imdb_url,
                ..
            } = &mut live
            {
                *episode_imdb_id = field.into();
                *episode_imdb_url = page.into();
            }
            live.set_title_imdb_rating("7.4");
            live.set_imdb_rated_unix_secs(20);
            let before = live.clone();
            if !field.is_empty() {
                assert!(NativeEpisode::from_record(&live).is_none());
            }
            assert!(!request.apply_to(&mut live, Some("tt1000002"), 30));
            assert_eq!(live, before);
        }
    }

    #[test]
    fn stale_tvdb_backfill_cannot_relabel_a_rematched_record() {
        let mut record = identified("15", "", "tt1000001");
        if let AxonCatalogRecord::TvSeriesEpisode {
            episode_tvdb_id, ..
        } = &mut record
        {
            *episode_tvdb_id = "16".into();
        }
        let request = NativeEpisode::from_record(&record).unwrap();
        let mut retitled = record.clone();
        if let AxonCatalogRecord::TvSeriesEpisode { episode_name, .. } = &mut retitled {
            *episode_name = "Corrected title".into();
        }
        assert!(!request.apply_to(&mut retitled, Some("tt1000002"), 100));
        let mut pinned = record.clone();
        pinned.set_manual_match(true);
        assert!(!request.apply_to(&mut pinned, Some("tt1000002"), 100));
        let mut linked = record.clone();
        assert!(linked.set_episode_imdb_id("tt1000003"));
        assert!(!request.apply_to(&mut linked, Some("tt1000002"), 100));
        assert_eq!(linked.title_imdb_id(), "tt1000003");
        if let AxonCatalogRecord::TvSeriesEpisode {
            episode_imdb_id, ..
        } = &mut linked
        {
            episode_imdb_id.clear();
        }
        assert!(!request.apply_to(&mut linked, Some("tt1000002"), 100));
        assert!(request.apply_to(&mut linked, Some("tt1000003"), 100));
        let mut alternate = record.clone();
        if let AxonCatalogRecord::TvSeriesEpisode {
            series_imdb_url, ..
        } = &mut alternate
        {
            *series_imdb_url = "https://www.imdb.com/title/tt1000002/".into();
        }
        assert!(!request.apply_to(&mut alternate, Some("tt1000002"), 100));
        assert_eq!(alternate.title_imdb_id(), "");
        for change_show in [true, false] {
            let mut edited = record.clone();
            if let AxonCatalogRecord::TvSeriesEpisode {
                series_tvdb_id,
                episode_number,
                ..
            } = &mut edited
            {
                if change_show {
                    *series_tvdb_id = "99".into();
                } else {
                    *episode_number += 1;
                }
            }
            assert!(!request.apply_to(&mut edited, Some("tt1000002"), 100));
            assert_eq!(edited.title_imdb_id(), "");
        }
        assert!(request.apply_to(&mut record, Some("tt1000002"), 100));
        assert_eq!(record.title_imdb_id(), "tt1000002");
    }

    #[test]
    fn a_series_link_keeps_only_the_verified_imdb_id() {
        let (base, _server) = serve(vec![(
            "GET",
            "/3/find/tt1000001",
            200,
            r#"{"movie_results":[],"tv_results":[{"id":41}],"tv_episode_results":[]}"#.into(),
        )]);
        let mut lookup = lookup_with_tmdb("", &base, "", &base, "token", &base);
        lookup
            .imdb_show("https://www.imdb.com/title/tt1000001/?ref_=unused")
            .unwrap();
        assert_eq!(lookup.confirmed_series, Some((41, "tt1000001".into())));
    }

    /// The three clients, each with its key (empty for none) at its base.
    fn clients(
        (omdb_key, omdb_base): (&str, &str),
        (tvdb_key, tvdb_base): (&str, &str),
        (tmdb_token, tmdb_base): (&str, &str),
    ) -> (OmdbClient, TvdbClient, TmdbClient) {
        (
            OmdbClient::with_endpoint(omdb_key.into(), None, format!("{omdb_base}/"), true),
            TvdbClient::with_endpoint(
                TvdbCredentials::new(tvdb_key, ""),
                None,
                format!("{tvdb_base}/v4"),
                true,
            ),
            TmdbClient::with_endpoint(
                TmdbToken::new(tmdb_token),
                None,
                format!("{tmdb_base}/3"),
                true,
            ),
        )
    }

    const NOWHERE: &str = "http://127.0.0.1:9";

    /// TVDb's answer for Breaking Bad without an overview.
    fn tvdb_without_overview() -> Vec<(&'static str, &'static str, u16, String)> {
        vec![
            (
                "POST",
                "/v4/login",
                200,
                r#"{"status":"success","data":{"token":"t"}}"#.to_string(),
            ),
            (
                "GET",
                "/v4/series/81189/extended",
                200,
                r#"{"status":"success","data":{
                "id":81189,"name":"Breaking Bad","overview":null}}"#
                    .to_string(),
            ),
        ]
    }

    #[test]
    fn series_refresh_skips_conflicting_provider_ids_and_ignores_zero() {
        let empty = identified("0", "0", "");
        let a = identified("1", "25", "tt1000001");
        let b = identified("2", "25", "tt1000001");
        let ask = SeriesAsk::with_clients(
            [&empty, &a, &b],
            clients(("key", NOWHERE), ("key", NOWHERE), ("token", NOWHERE)),
            true,
            true,
        )
        .unwrap();
        assert!(ask.tvdb.is_none());
        assert_eq!(ask.tmdb.as_ref().unwrap().1, 25);
        assert_eq!(ask.omdb.as_ref().unwrap().1, "tt1000001");
    }

    #[test]
    fn verified_series_overview_survives_an_empty_native_plot() {
        let parsed = parsed("Show", Some(1), Some(1));
        let mut imdb = OmdbEnrichment::default();
        imdb.series_details.plot = " Series plot ".into();
        imdb.details.plot = "Episode plot".into();
        let series = TvdbSeries {
            id: 1,
            name: "Show".into(),
            year_display: "2020".into(),
            imdb_id: "tt1000001".into(),
            poster_url: String::new(),
            genres: vec![],
            overview: String::new(),
            episodes: Default::default(),
        };
        let first = tvdb_episode_record(
            &series,
            None,
            1,
            imdb.clone(),
            false,
            &parsed,
            facts("a.mkv"),
            1,
        );
        let show = TmdbShow {
            id: 2,
            name: series.name,
            year_display: series.year_display,
            imdb_id: series.imdb_id,
            poster_url: String::new(),
            genres: vec![],
            overview: " ".into(),
            seasons: vec![],
            premieres: vec![],
        };
        let second = tmdb_episode_record(
            &show,
            None,
            (Some(1), 1),
            imdb,
            false,
            &parsed,
            facts("b.mkv"),
            1,
        );
        assert_eq!(first.series_plot(), "Series plot");
        assert_eq!(second.series_plot(), "Series plot");
    }

    #[test]
    fn what_a_series_is_about_is_asked_of_the_services_that_identified_it_in_turn() {
        let episode = identified("81189", "", "tt0903747");

        // TVDb identified it: TVDb's overview, asked for without the show's episodes.
        let (tvdb_base, tvdb_seen) = serve(tvdb_routes(EPISODES));
        let ask = SeriesAsk::with_clients(
            [&episode],
            clients(("", NOWHERE), ("tvdb-key", &tvdb_base), ("", NOWHERE)),
            true,
            false,
        )
        .expect("TVDb can be asked");
        assert_eq!(ask.ask().unwrap().plot, "Series overview");
        assert!(
            tvdb_seen
                .lock()
                .unwrap()
                .iter()
                .all(|seen| !seen.target.contains("/episodes/"))
        );

        // TVDb has nothing for it: OMDb, by the series' IMDb ID, next.
        let (tvdb_base, _server_tvdb_base) = serve(tvdb_without_overview());
        let (omdb_base, _server_omdb_base) =
            serve(vec![("GET", "i=tt0903747", 200, OMDB_SERIES.to_string())]);
        let ask = SeriesAsk::with_clients(
            [&episode],
            clients(
                ("omdb-key", &omdb_base),
                ("tvdb-key", &tvdb_base),
                ("", NOWHERE),
            ),
            true,
            false,
        )
        .expect("TVDb and OMDb can be asked");
        assert_eq!(
            ask.ask(),
            Ok(SeriesFound {
                plot: "OMDb series plot".into(),
                imdb_rating: String::new(),
            })
        );

        // TMDB identified it: TMDB's overview.
        let (tmdb_base, _server_tmdb_base) = serve(tmdb_show_routes(
            false,
            ("/3/tv/1396/season/1", TMDB_SEASON_ONE),
        ));
        let ask = SeriesAsk::with_clients(
            [&identified("", "1396", "")],
            clients(("", NOWHERE), ("", NOWHERE), ("token", &tmdb_base)),
            true,
            false,
        )
        .expect("TMDB can be asked");
        assert_eq!(ask.ask().unwrap().plot, "TMDB series overview");

        // No key for the services that identified it, or no service identified it: nothing
        // to ask.
        assert!(
            SeriesAsk::with_clients(
                [&episode],
                clients(("", NOWHERE), ("", NOWHERE), ("token", NOWHERE)),
                true,
                true
            )
            .is_none()
        );
        let unmatched =
            unmatched_record(&parsed("Home Video", Some(1), Some(1)), facts("h.mkv"), 5);
        assert!(
            SeriesAsk::with_clients(
                [&unmatched],
                clients(
                    ("omdb-key", NOWHERE),
                    ("tvdb-key", NOWHERE),
                    ("token", NOWHERE)
                ),
                true,
                true
            )
            .is_none()
        );

        // A service that cannot be reached: why, without its key.
        let ask = SeriesAsk::with_clients(
            [&episode],
            clients(("", NOWHERE), ("secret-tvdb-key", NOWHERE), ("", NOWHERE)),
            true,
            false,
        )
        .expect("TVDb can be asked");
        let err = ask.ask().unwrap_err();
        assert!(!err.is_empty() && !err.contains("secret-tvdb-key"), "{err}");
    }

    #[test]
    fn a_series_imdb_rating_is_asked_of_omdb_with_its_plot_or_alone() {
        let episode = identified("81189", "", "tt0903747");

        // Both wanted: the plot from TVDb, the rating from OMDb.
        let (tvdb_base, _server_tvdb_base) = serve(tvdb_routes(EPISODES));
        let (omdb_base, omdb_seen) =
            serve(vec![("GET", "i=tt0903747", 200, OMDB_SERIES.to_string())]);
        let ask = SeriesAsk::with_clients(
            [&episode],
            clients(
                ("omdb-key", &omdb_base),
                ("tvdb-key", &tvdb_base),
                ("", NOWHERE),
            ),
            true,
            true,
        )
        .expect("TVDb and OMDb can be asked");
        assert_eq!(
            ask.ask(),
            Ok(SeriesFound {
                plot: "Series overview".into(),
                imdb_rating: "9.5".into(),
            })
        );
        assert_eq!(omdb_seen.lock().unwrap().len(), 1);

        // TVDb has no plot: OMDb gives both in one request.
        let (tvdb_base, _server_tvdb_base) = serve(tvdb_without_overview());
        let (omdb_base, omdb_seen) =
            serve(vec![("GET", "i=tt0903747", 200, OMDB_SERIES.to_string())]);
        let ask = SeriesAsk::with_clients(
            [&episode],
            clients(
                ("omdb-key", &omdb_base),
                ("tvdb-key", &tvdb_base),
                ("", NOWHERE),
            ),
            true,
            true,
        )
        .unwrap();
        assert_eq!(
            ask.ask(),
            Ok(SeriesFound {
                plot: "OMDb series plot".into(),
                imdb_rating: "9.5".into(),
            })
        );
        assert_eq!(omdb_seen.lock().unwrap().len(), 1);

        // The plot is kept already: OMDb alone, for the rating (TVDb, though it has a key, is
        // not asked).
        let (omdb_base, _server_omdb_base) =
            serve(vec![("GET", "i=tt0903747", 200, OMDB_SERIES.to_string())]);
        let ask = SeriesAsk::with_clients(
            [&episode],
            clients(
                ("omdb-key", &omdb_base),
                ("tvdb-key", NOWHERE),
                ("", NOWHERE),
            ),
            false,
            true,
        )
        .expect("OMDb can be asked");
        assert_eq!(
            ask.ask(),
            Ok(SeriesFound {
                plot: String::new(),
                imdb_rating: "9.5".into(),
            })
        );

        // Only the rating wanted, with no OMDb key, or a series with no IMDb ID: nothing to ask.
        assert!(
            SeriesAsk::with_clients(
                [&episode],
                clients(("", NOWHERE), ("tvdb-key", NOWHERE), ("token", NOWHERE)),
                false,
                true
            )
            .is_none()
        );
        assert!(
            SeriesAsk::with_clients(
                [&identified("81189", "1396", "")],
                clients(
                    ("omdb-key", NOWHERE),
                    ("tvdb-key", NOWHERE),
                    ("token", NOWHERE)
                ),
                false,
                true
            )
            .is_none()
        );
    }

    #[test]
    fn partial_reply_uses_meaningful_provider_fields() {
        assert_eq!(
            first_of([" N/a ", "  Original synopsis "]),
            "Original synopsis"
        );
        assert_eq!(first_of(["n/a", " N/A "]), "");
        assert_eq!(first_of([" N/A Road ", "Second"]), "N/A Road");
        assert_eq!(first_of(["0", "12"]), "0");
    }
}
