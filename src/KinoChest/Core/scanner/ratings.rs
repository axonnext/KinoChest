//! The episode ratings and IDs a scan asks for, and who already has them.
use super::*;

/// An unverified episode score on a pinned match. Check the episode alone,
/// without performing a new title search or changing the chosen match.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EpisodeToRate {
    /// Empty only for a direct episode lookup with no saved IMDb parent.
    pub series_imdb_id: String,
    pub season: Option<u32>,
    pub episode: u32,
    pub expected_title: Option<String>,
    pub expected_id: Option<String>,
    /// A change to the score while OMDb was answering supersedes the request.
    pub previous_rating: String,
    /// A title match can establish a new IMDb link even if the provider
    /// supplied only a series ID. Reject it if the source changed meanwhile.
    pub(super) title_source: Option<Box<TitleSource>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct TitleSource {
    series_tvdb: Option<u64>,
    series_tmdb: Option<u64>,
    episode_tvdb: Option<u64>,
    episode_tmdb: Option<u64>,
    manual: bool,
    last_lookup: u64,
    listed: u64,
    rated: u64,
}

/// A saved IMDb page can be the only identifier in a catalogue record.
/// Never fall back to episode order if the page contradicts an ID field.
pub(crate) fn series_identity(record: &AxonCatalogRecord) -> Option<Option<u64>> {
    let AxonCatalogRecord::TvSeriesEpisode {
        series_imdb_id,
        series_imdb_url,
        ..
    } = record
    else {
        return None;
    };
    imdb_data::verified_identity(series_imdb_id, series_imdb_url)
}

pub(crate) fn episode_identity(
    record: &AxonCatalogRecord,
    series: Option<u64>,
) -> Option<Option<u64>> {
    let AxonCatalogRecord::TvSeriesEpisode {
        episode_imdb_id,
        episode_imdb_url,
        ..
    } = record
    else {
        return None;
    };
    let episode = imdb_data::verified_identity(episode_imdb_id, episode_imdb_url)?;
    (episode.is_none() || episode != series).then_some(episode)
}

/// An exact episode can be checked without a series. Malformed or contradictory
/// evidence is different from an absent parent and rules out the lookup.
pub(super) fn rating_identities(record: &AxonCatalogRecord) -> Option<(Option<u64>, Option<u64>)> {
    let series = series_identity(record)?;
    let episode = episode_identity(record, series)?;
    (series.is_some() || episode.is_some()).then_some((series, episode))
}

/// A dataset check can cover just the series. Retry missing episode scores
/// separately from the check for unverified pinned ratings.
pub fn episode_to_rate(record: &AxonCatalogRecord) -> Option<EpisodeToRate> {
    rating_request(record, || NativeEpisode::from_record(record).is_some())
}

// A snapshot already needs the native identity. Other callers only need to
// check for one when a pinned or imported episode lacks a confirmed score.
pub(super) fn rating_request(
    record: &AxonCatalogRecord,
    has_native: impl FnOnce() -> bool,
) -> Option<EpisodeToRate> {
    match record {
        AxonCatalogRecord::TvSeriesEpisode {
            season_number,
            episode_number,
            episode_name,
            series_tmdb_id,
            series_tvdb_id,
            details,
            last_lookup_unix_secs,
            episode_tmdb_id,
            episode_tvdb_id,
            ..
        } => {
            let missing = scores::imdb_label(&details.imdb_rating).is_empty();
            if !missing
                && (!record.is_manual_match()
                    || *last_lookup_unix_secs != 0
                    || record.imdb_rated_unix_secs() != 0)
            {
                return None;
            }
            let (series, episode) = rating_identities(record)?;
            // Without the parent, fill a missing rating only. Leave an
            // existing score alone, including a score saved in the catalogue.
            if series.is_none() && !missing {
                return None;
            }
            // Imports can have no lookup timestamp despite carrying a native
            // provider identity. That identity can supply an IMDb ID now.
            if missing
                && record.imdb_rated_unix_secs() == 0
                && episode.is_none()
                && (*last_lookup_unix_secs == 0 || record.is_manual_match())
                && !has_native()
            {
                return None;
            }
            // A saved name is evidence even without a TVDb or TMDB link.
            // Only a matching placeholder can use OMDb's number alone.
            // A verified episode page still wins over title and position.
            let native = [
                series_tmdb_id,
                series_tvdb_id,
                episode_tmdb_id,
                episode_tvdb_id,
            ]
            .into_iter()
            .any(|id| !scores::missing(id));
            let named = episode.is_none()
                && !imdb_data::episode_placeholder(episode_name, *season_number, *episode_number);
            if !native && named {
                let stem = lookup::episode_stem(episode_name);
                if !stem.chars().any(char::is_alphabetic) || !lookup::same_season_title(stem, stem)
                {
                    return None;
                }
            }
            let from_file = if episode.is_none() && !named {
                lookup::rating_filename_title(record)
            } else {
                None
            };
            let expected_title =
                from_file.or_else(|| (native || named).then(|| episode_name.clone()));
            let title_source = (expected_title.is_some() && episode.is_none()).then(|| {
                Box::new(TitleSource {
                    series_tvdb: models::native_id(series_tvdb_id),
                    series_tmdb: models::native_id(series_tmdb_id),
                    episode_tvdb: models::native_id(episode_tvdb_id),
                    episode_tmdb: models::native_id(episode_tmdb_id),
                    manual: record.is_manual_match(),
                    last_lookup: *last_lookup_unix_secs,
                    listed: record.imdb_listed_unix_secs(),
                    rated: record.imdb_rated_unix_secs(),
                })
            });
            Some(EpisodeToRate {
                series_imdb_id: series.map(imdb_data::title_id).unwrap_or_default(),
                season: *season_number,
                episode: *episode_number,
                expected_title,
                title_source,
                expected_id: episode.map(imdb_data::title_id),
                previous_rating: details.imdb_rating.clone(),
            })
        }
        _ => None,
    }
}

/// A score returned for a specific pinned episode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwnRatingFound {
    /// The episode's catalog key.
    pub key: String,
    pub fingerprint: FileFingerprint,
    /// What OMDb was asked about: the merge applies the rating only while the record is still
    /// that episode's, with the same unverified score.
    pub asked: EpisodeToRate,
    /// The actual ID used for this request, including one learned in this scan.
    pub queried_id: Option<String>,
    /// An ID returned by a number lookup is evidence for this score only.
    /// It cannot assign a link or replace a saved page.
    pub numbered_id: Option<String>,
    /// IMDb's rating for the episode itself; empty when it has none.
    pub rating: String,
    pub looked_up_at: u64,
}

impl OwnRatingFound {
    /// Recheck the identity after any native-provider cross-reference has
    /// been merged. A saved page and a verified ID are equally conclusive.
    pub(crate) fn matches_episode(&self, record: &AxonCatalogRecord) -> bool {
        self.queried_id.as_ref().is_none_or(|id| {
            rating_identities(record).is_some_and(|(series, episode)| {
                series.map(imdb_data::title_id).unwrap_or_default() == self.asked.series_imdb_id
                    && episode.is_some_and(|n| imdb_data::title_id(n) == *id)
            })
        })
    }
}

/// A direct provider cross-reference or a corroborated OMDb title match.
#[derive(Debug)]
pub(super) enum EpisodeIdSource {
    Native(NativeEpisode),
    Title(EpisodeToRate),
}

#[derive(Debug)]
pub struct EpisodeIdChecked {
    pub key: String,
    pub fingerprint: FileFingerprint,
    pub(super) asked: EpisodeIdSource,
    pub imdb_id: Option<String>,
    pub checked: u64,
}

impl EpisodeIdChecked {
    pub(crate) fn by_title(&self) -> bool {
        matches!(self.asked, EpisodeIdSource::Title(_))
    }

    pub(crate) fn apply_to(&self, record: &mut AxonCatalogRecord) -> bool {
        if *record.fingerprint() != self.fingerprint {
            return false;
        }
        match &self.asked {
            EpisodeIdSource::Native(asked) => {
                asked.apply_to(record, self.imdb_id.as_deref(), self.checked)
            }
            EpisodeIdSource::Title(asked) => {
                let Some(id) = self.imdb_id.as_deref() else {
                    return false;
                };
                if asked.title_source.is_none()
                    || id == asked.series_imdb_id
                    || episode_to_rate(record).as_ref() != Some(asked)
                    || !record.set_episode_imdb_id(id)
                {
                    return false;
                }
                record.set_imdb_listed_unix_secs(self.checked);
                true
            }
        }
    }
}
