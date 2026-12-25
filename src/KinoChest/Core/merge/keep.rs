//! What a fresh record keeps of the one it replaces.
use super::*;
use crate::Core::air_date::AirDate;

fn keep_missing(field: &mut String, old: &str) {
    if scores::missing(field) && !scores::missing(old) {
        old.clone_into(field);
    }
}

// Match the shelf's treatment of comma-separated provider placeholders.
fn keep_known_genre(field: &mut String, old: &str) {
    if scores::missing_genre(field) && !scores::missing_genre(old) {
        old.clone_into(field);
    }
}

pub(super) fn keep_known_year(year: &mut String, old: &str) {
    if !models::known_year_display(year) && models::known_year_display(old) {
        old.clone_into(year);
    }
}

/// Require at least one shared, valid provider ID and no conflicting IDs.
/// Placeholder text or zero from a lookup cannot establish identity.
pub(super) fn same_identity<const N: usize>(
    imdb: Option<(&str, &str)>,
    native: [(&str, &str); N],
) -> bool {
    let mut shared = false;
    if let Some((new, old)) = imdb {
        let (new, old) = (new.trim(), old.trim());
        if imdb_data::valid_title_id(new) && imdb_data::valid_title_id(old) {
            if new != old {
                return false;
            }
            shared = true;
        }
    }
    for (new, old) in native {
        if let (Some(new), Some(old)) = (models::native_id(new), models::native_id(old)) {
            if new != old {
                return false;
            }
            shared = true;
        }
    }
    shared
}

fn same_shelf(fresh: &AxonCatalogRecord, current: &AxonCatalogRecord) -> bool {
    if fresh.series_group_key() == current.series_group_key() {
        return true;
    }
    match (fresh, current) {
        (
            AxonCatalogRecord::TvSeriesEpisode {
                series_imdb_id,
                series_tvdb_id,
                series_tmdb_id,
                ..
            },
            AxonCatalogRecord::TvSeriesEpisode {
                series_imdb_id: imdb,
                series_tvdb_id: tvdb,
                series_tmdb_id: tmdb,
                ..
            },
        ) => {
            // A catalogue import may identify the series only by its IMDb
            // page. A later bare ID can change the group key without changing
            // the show. Episode details still require their own identity.
            if (scores::missing(series_imdb_id) || scores::missing(imdb))
                && let (Some(Some(a)), Some(Some(b))) =
                    (series_identity(fresh), series_identity(current))
            {
                return a == b
                    && compatible_native_ids(series_tvdb_id, tvdb)
                    && compatible_native_ids(series_tmdb_id, tmdb);
            }
            same_identity(
                Some((series_imdb_id, imdb)),
                [(series_tvdb_id, tvdb), (series_tmdb_id, tmdb)],
            )
        }
        _ => false,
    }
}

/// A corrected local title or a first provider match can change the group key.
/// An explicit correction can renumber the same file. An existing destination shelf still wins.
fn can_carry_local_shelf(
    fresh: &AxonCatalogRecord,
    current: &AxonCatalogRecord,
    moved: bool,
) -> bool {
    if current.has_match()
        || current.fingerprint().is_unknown()
        || !(scanner::cached_file(*current.fingerprint(), *fresh.fingerprint())
            || (moved && current.fingerprint().can_move_to(*fresh.fingerprint())))
    {
        return false;
    }
    let (
        AxonCatalogRecord::TvSeriesEpisode { show_name, .. },
        AxonCatalogRecord::TvSeriesEpisode { show_name: old, .. },
    ) = (fresh, current)
    else {
        return false;
    };
    let year = current.start_year_num();
    if year != 0 && fresh.start_year_num() != 0 && year != fresh.start_year_num() {
        return false;
    }
    let same_title = !old.trim().is_empty()
        && shelf::search_key(old.trim()) == shelf::search_key(show_name.trim());
    // Only an explicit first match may overrule the filename's position.
    // A move, an automatic lookup or a different show cannot do that.
    // A daily show's file has the day for its number until a service knows better.
    let by_day = current
        .episode_numbers()
        .is_some_and(|(_, number)| AirDate::from_number(number).is_some());
    if fresh.episode_numbers() != current.episode_numbers() && !by_day {
        return !moved
            && fresh.is_manual_match()
            && fresh.has_match()
            && same_title
            && !scores::missing(old)
            && current.file_path() == fresh.file_path()
            && crate::Core::rematch::same_file(*current.fingerprint(), *fresh.fingerprint());
    }
    // The show's local title can be corrected in the filename, the folder
    // name, or both. A new provider identity still needs corroboration.
    if moved && (!fresh.has_match() || current.raw_filename() == fresh.raw_filename()) {
        return true;
    }
    if fresh.has_match() {
        return same_title;
    }
    if same_title && current.file_path() == fresh.file_path() {
        return true;
    }
    // A previous reader could use the file stem itself (e.g. S02E01) as
    // the title. A rescan now takes the show's name from its folder.
    current.file_path() == fresh.file_path()
        && current.raw_filename() == fresh.raw_filename()
        && std::path::Path::new(current.raw_filename())
            .file_stem()
            .and_then(|stem| stem.to_str())
            == Some(old.as_str())
}

/// An older movie can have just an IMDb title page. Only treat a URL as
/// evidence if it really is a title link. A conflicting page and stored ID
/// veto the transfer, even when the two movie rows share a native ID.
fn movie_imdb_identity(field: &str, url: &str) -> Result<Option<String>, ()> {
    let stored = omdb::provider_imdb_id(field);
    let page = url
        .split(['?', '#'])
        .next()
        .filter(|address| address.contains('/'))
        .and_then(omdb::normalize_imdb_id);
    match (stored, page) {
        (Some(a), Some(b)) if a != b => Err(()),
        (None, Some(_)) if !scores::missing(field) => Err(()),
        (stored, page) => Ok(stored.or(page)),
    }
}

// A rating saved before a clock correction can fill a missing value, but
// its future timestamp cannot establish that it supersedes a scan result.
fn newer_saved_rating(saved: u64, incoming: u64) -> bool {
    saved > incoming && saved <= crate::Core::unix_now()
}

/// A background enrichment can finish while the scan is waiting for an answer.
/// Keep newer data and fill gaps during outages only for the same movie.
fn keep_movie_details(fresh: &mut AxonCatalogRecord, current: &AxonCatalogRecord) {
    use crate::Core::scores::imdb_label;
    let (
        AxonCatalogRecord::Movie {
            imdb_id,
            imdb_url,
            tmdb_id,
            year,
            details,
            last_lookup_unix_secs,
            scores_checked_unix_secs,
            imdb_rated_unix_secs,
            collection,
            collection_tmdb_id,
            collection_checked_unix_secs,
            ..
        },
        AxonCatalogRecord::Movie {
            imdb_id: old_imdb,
            imdb_url: old_url,
            tmdb_id: old_tmdb,
            year: old_year,
            details: old,
            scores_checked_unix_secs: checked,
            imdb_rated_unix_secs: rated,
            collection: old_collection,
            collection_tmdb_id: old_collection_id,
            collection_checked_unix_secs: old_collection_checked,
            ..
        },
    ) = (&mut *fresh, current)
    else {
        return;
    };
    let (Ok(new_id), Ok(old_id)) = (
        movie_imdb_identity(imdb_id, imdb_url),
        movie_imdb_identity(old_imdb, old_url),
    ) else {
        return;
    };
    if !same_identity(
        new_id.as_deref().zip(old_id.as_deref()),
        [(tmdb_id, old_tmdb)],
    ) {
        return;
    }
    if let Some(verified) = old_id {
        keep_missing(imdb_id, &verified);
        keep_missing(imdb_url, old_url);
    }
    // An OMDb-only answer has no TMDB field. Keep the verified native ID
    // when the same IMDb title was returned. A TMDB answer with a zero
    // collection timestamp, however, still needs a membership check.
    let membership_due = !tmdb_id.trim().is_empty() && *collection_checked_unix_secs == 0;
    if tmdb_id.is_empty() && models::native_id(old_tmdb).is_some() {
        tmdb_id.clone_from(old_tmdb);
    }
    keep_known_year(year, old_year);
    // A successful score check says nothing about whether the provider
    // also returned a runtime, plot or poster for this same title.
    if imdb_label(&details.imdb_rating).is_empty() && !imdb_label(&old.imdb_rating).is_empty() {
        details.imdb_rating.clone_from(&old.imdb_rating);
    }
    keep_missing(&mut details.runtime, &old.runtime);
    keep_known_genre(&mut details.genre, &old.genre);
    keep_missing(&mut details.director, &old.director);
    keep_missing(&mut details.plot, &old.plot);
    keep_missing(&mut details.poster_url, &old.poster_url);
    let newer_scores = *checked > *scores_checked_unix_secs
        && (*scores_checked_unix_secs == 0 || *checked <= crate::Core::unix_now());
    keep_critic_scores(details, old, newer_scores);
    if newer_scores {
        *scores_checked_unix_secs = *checked;
    }
    if newer_saved_rating(*rated, *imdb_rated_unix_secs) && !imdb_label(&old.imdb_rating).is_empty()
    {
        details.imdb_rating.clone_from(&old.imdb_rating);
        *imdb_rated_unix_secs = *rated;
    }
    if membership_due && *old_collection_checked <= *last_lookup_unix_secs {
        // Retain the last known grouping without claiming the invalid reply
        // verified it. Restoring the old date could suppress retries for a month.
        collection.clone_from(old_collection);
        collection_tmdb_id.clone_from(old_collection_id);
        return;
    }
    if *old_collection_checked > *collection_checked_unix_secs
        && (*collection_checked_unix_secs == 0
            || *old_collection_checked <= crate::Core::unix_now())
    {
        collection.clone_from(old_collection);
        collection_tmdb_id.clone_from(old_collection_id);
        *collection_checked_unix_secs = *old_collection_checked;
    }
    // A full lookup, like the background collection check, can confirm
    // membership by ID without supplying a display name.
    if scores::missing(collection) {
        collection.clear();
        if let Some(id) = models::native_id(collection_tmdb_id)
            && models::native_id(old_collection_id) == Some(id)
        {
            keep_missing(collection, old_collection);
        }
    }
    fresh.keep_collection_of(current);
}

/// A successful reply for the same film or episode can omit either score.
fn keep_critic_scores(
    fresh: &mut models::ExtendedDetails,
    old: &models::ExtendedDetails,
    prefer_old: bool,
) {
    use crate::Core::omdb::score_out_of_100;
    let tomatoes = |value: &str| value.trim().strip_suffix('%').and_then(score_out_of_100);
    if tomatoes(&old.rotten_tomatoes).is_some()
        && (prefer_old || tomatoes(&fresh.rotten_tomatoes).is_none())
    {
        fresh.rotten_tomatoes.clone_from(&old.rotten_tomatoes);
    }
    if score_out_of_100(&old.metacritic).is_some()
        && (prefer_old || score_out_of_100(&fresh.metacritic).is_none())
    {
        fresh.metacritic.clone_from(&old.metacritic);
    }
}

/// One provider must identify both the show and the episode. A conflict
/// reported by the other provider makes that identity uncertain.
pub(super) fn same_native_episode(fresh: &AxonCatalogRecord, current: &AxonCatalogRecord) -> bool {
    let (
        AxonCatalogRecord::TvSeriesEpisode {
            series_tvdb_id,
            series_tmdb_id,
            episode_tvdb_id,
            episode_tmdb_id,
            ..
        },
        AxonCatalogRecord::TvSeriesEpisode {
            series_tvdb_id: old_show_tvdb,
            series_tmdb_id: old_show_tmdb,
            episode_tvdb_id: old_tvdb,
            episode_tmdb_id: old_tmdb,
            ..
        },
    ) = (fresh, current)
    else {
        return false;
    };
    let positive_pair = |new: &str, old: &str| {
        models::native_id(new).is_some_and(|id| Some(id) == models::native_id(old))
    };
    let native_match = (positive_pair(series_tvdb_id, old_show_tvdb)
        && positive_pair(episode_tvdb_id, old_tvdb))
        || (positive_pair(series_tmdb_id, old_show_tmdb)
            && positive_pair(episode_tmdb_id, old_tmdb));
    native_match
        && same_identity(
            None,
            [
                (series_tvdb_id, old_show_tvdb),
                (series_tmdb_id, old_show_tmdb),
            ],
        )
        && same_identity(
            None,
            [(episode_tvdb_id, old_tvdb), (episode_tmdb_id, old_tmdb)],
        )
}

// TVDb and TMDB can identify a series even when their season page omits
// this episode. The series reply is useful, but cannot undo an episode
// already identified for this unchanged file. Never apply this to a rename.
pub(super) fn keep_episode_on_series_reply(
    fresh: &mut AxonCatalogRecord,
    saved: &AxonCatalogRecord,
) {
    use crate::Core::models::native_id;
    use crate::Core::scores::{imdb_label, missing};
    let (Some(parent), Some(old_parent)) = (series_identity(fresh), series_identity(saved)) else {
        return;
    };
    let show = parent.or(old_parent);
    let Some(old_id) = episode_identity(saved, show) else {
        return;
    };
    if parent.zip(old_parent).is_some_and(|(a, b)| a != b)
        || episode_identity(fresh, show) != Some(None)
        || fresh.episode_numbers() != saved.episode_numbers()
        || fresh.raw_filename() != saved.raw_filename()
        || saved.fingerprint().is_unknown()
        || !scanner::cached_file(*saved.fingerprint(), *fresh.fingerprint())
        || fresh.is_manual_match()
        || saved.is_manual_match()
        || !imdb_label(&fresh.details().imdb_rating).is_empty()
    {
        return;
    }
    let (
        AxonCatalogRecord::TvSeriesEpisode {
            series_imdb_id,
            series_imdb_url,
            series_tvdb_id,
            series_tmdb_id,
            episode_name,
            episode_imdb_id,
            episode_imdb_url,
            episode_tvdb_id,
            episode_tmdb_id,
            season_number,
            episode_number,
            imdb_listed_unix_secs,
            imdb_rated_unix_secs,
            details,
            ..
        },
        AxonCatalogRecord::TvSeriesEpisode {
            series_imdb_id: old_show_id,
            series_imdb_url: old_show_url,
            series_tvdb_id: tvdb,
            series_tmdb_id: tmdb,
            episode_name: old_name,
            episode_imdb_id: old_field,
            episode_imdb_url: old_page,
            episode_tvdb_id: old_tvdb,
            episode_tmdb_id: old_tmdb,
            details: old_details,
            ..
        },
    ) = (fresh, saved)
    else {
        return;
    };
    if !missing(episode_tvdb_id)
        || !missing(episode_tmdb_id)
        || (old_id.is_none() && native_id(old_tvdb).is_none() && native_id(old_tmdb).is_none())
        || (episode_name != old_name
            && !imdb_data::episode_placeholder(episode_name, *season_number, *episode_number)
            && !lookup::same_season_title(episode_name, old_name)
            && !(old_id.is_some()
                && old_parent.is_some()
                && native_id(old_tvdb).is_some()
                && native_id(tvdb).is_some()
                && native_id(series_tvdb_id) == native_id(tvdb)
                && filename_show_agrees(saved)
                && interior_word_variant(old_name, episode_name)
                && lookup::rating_filename_title(saved)
                    .is_some_and(|file| lookup::same_season_title(&file, episode_name))))
    {
        return;
    }
    let mut shared = parent.is_some() && parent == old_parent;
    for (new, old) in [(&*series_tvdb_id, tvdb), (&*series_tmdb_id, tmdb)] {
        if (!missing(new) && native_id(new).is_none())
            || (!missing(old) && native_id(old).is_none())
        {
            return;
        }
        if let (Some(a), Some(b)) = (native_id(new), native_id(old)) {
            if a != b {
                return;
            }
            shared = true;
        }
    }
    if !shared {
        return;
    }
    if parent.is_none() {
        series_imdb_id.clone_from(old_show_id);
        series_imdb_url.clone_from(old_show_url);
    }
    keep_missing(series_tvdb_id, tvdb);
    keep_missing(series_tmdb_id, tmdb);
    episode_name.clone_from(old_name);
    episode_imdb_id.clone_from(old_field);
    episode_imdb_url.clone_from(old_page);
    episode_tvdb_id.clone_from(old_tvdb);
    episode_tmdb_id.clone_from(old_tmdb);
    *imdb_listed_unix_secs = saved.imdb_listed_unix_secs();
    // The earlier check covered only the episode if this reply supplied
    // the first IMDb series page. Leave the series due for its own score.
    *imdb_rated_unix_secs = if old_parent.is_none() && parent.is_some() {
        0
    } else {
        saved.imdb_rated_unix_secs()
    };
    let mut kept = old_details.clone();
    keep_missing(&mut kept.genre, &details.genre);
    if !missing(&details.poster_url) {
        kept.poster_url.clone_from(&details.poster_url);
    }
    *details = kept;
}

/// A partial provider reply can omit the show's IMDb ID as well as the
/// episode's. Restore the pair only for a corroborated native episode.
fn keep_episode_link(fresh: &mut AxonCatalogRecord, current: &AxonCatalogRecord) {
    if fresh.episode_numbers() != current.episode_numbers() || !same_native_episode(fresh, current)
    {
        return;
    }
    let (Some(series), Some(old_series)) = (series_identity(fresh), series_identity(current))
    else {
        return;
    };
    if series.zip(old_series).is_some_and(|(new, old)| new != old) {
        return;
    }
    // The first confirmed series link can arrive after the episode link.
    // Check both episode records against the newly known parent.
    let parent = series.or(old_series);
    let Some(episode) = episode_identity(fresh, parent) else {
        return;
    };
    if let Some(known) = old_series
        && scores::missing(fresh.series_imdb_id())
        && let AxonCatalogRecord::TvSeriesEpisode {
            series_imdb_id,
            series_imdb_url,
            ..
        } = fresh
    {
        *series_imdb_id = imdb_data::title_id(known);
        *series_imdb_url = omdb::imdb_title_url(series_imdb_id);
    }
    if episode.is_some() {
        return;
    }
    // A completed provider check can return an empty list of external
    // IDs. That does not revoke a verified link for the same native episode.
    let Some(saved) = episode_identity(current, parent) else {
        return;
    };
    if let Some(id) = saved {
        fresh.set_episode_imdb_id(&imdb_data::title_id(id));
    }
}

/// Missing IDs are compatible with a partial reply. Malformed IDs are not.
fn compatible_native_ids(new: &str, old: &str) -> bool {
    use crate::Core::models::native_id;
    use crate::Core::scores::missing;
    match (native_id(new), native_id(old)) {
        (Some(a), Some(b)) => a == b,
        (Some(_), None) => missing(old),
        (None, Some(_)) => missing(new),
        (None, None) => missing(new) && missing(old),
    }
}

/// A successful lookup via one service can omit the other service's IDs.
/// Only a complete IMDb or native pair can restore all episode details.
fn keep_episode_details(fresh: &mut AxonCatalogRecord, current: &AxonCatalogRecord) {
    if fresh.episode_numbers() != current.episode_numbers() {
        return;
    }
    // Validate each ID against its page before comparing records. A
    // conflicting page cannot be overridden by a matching native pair.
    let (Some(series), Some(saved_series)) = (series_identity(fresh), series_identity(current))
    else {
        return;
    };
    let parent = series.or(saved_series);
    let (Some(episode), Some(saved_episode)) = (
        episode_identity(fresh, parent),
        episode_identity(current, parent),
    ) else {
        return;
    };
    let same_imdb =
        series.is_some() && series == saved_series && episode.is_some() && episode == saved_episode;
    let conflict = series.zip(saved_series).is_some_and(|(a, b)| a != b)
        || episode.zip(saved_episode).is_some_and(|(a, b)| a != b);
    if conflict {
        return;
    }
    let full_match = same_imdb || same_native_episode(fresh, current);
    // While an episode awaits its first daily rating, the date of its
    // verified link keeps older rating tables from replacing its score.
    // Keep the latest valid check for the same page or the same unlinked
    // native episode. A first link must not inherit a negative check.
    if full_match
        && episode == saved_episode
        && newer_saved_rating(
            current.imdb_listed_unix_secs(),
            fresh.imdb_listed_unix_secs(),
        )
    {
        fresh.set_imdb_listed_unix_secs(current.imdb_listed_unix_secs());
    }
    let (
        AxonCatalogRecord::TvSeriesEpisode {
            series_tvdb_id,
            series_tmdb_id,
            episode_tvdb_id,
            episode_tmdb_id,
            episode_name,
            series_plot,
            details,
            ..
        },
        AxonCatalogRecord::TvSeriesEpisode {
            series_tvdb_id: old_show_tvdb,
            series_tmdb_id: old_show_tmdb,
            episode_tvdb_id: old_tvdb,
            episode_tmdb_id: old_tmdb,
            episode_name: old_name,
            series_plot: old_series_plot,
            details: old,
            ..
        },
    ) = (fresh, current)
    else {
        return;
    };
    // One lookup may lack the IMDb parent and the other a native episode
    // ID. The same verified IMDb episode on the same native show is enough
    // to fill its score alone. Leave the series check and all links alone.
    if !full_match {
        if series != saved_series
            && episode.is_some()
            && episode == saved_episode
            && same_identity(
                None,
                [
                    (series_tvdb_id, old_show_tvdb),
                    (series_tmdb_id, old_show_tmdb),
                ],
            )
            && compatible_native_ids(series_tvdb_id, old_show_tvdb)
            && compatible_native_ids(series_tmdb_id, old_show_tmdb)
            && compatible_native_ids(episode_tvdb_id, old_tvdb)
            && compatible_native_ids(episode_tmdb_id, old_tmdb)
            && scores::imdb_label(&details.imdb_rating).is_empty()
            && !scores::imdb_label(&old.imdb_rating).is_empty()
        {
            details.imdb_rating.clone_from(&old.imdb_rating);
        }
        return;
    }
    for (show, episode, old_show, old_episode) in [
        (series_tvdb_id, episode_tvdb_id, old_show_tvdb, old_tvdb),
        (series_tmdb_id, episode_tmdb_id, old_show_tmdb, old_tmdb),
    ] {
        let compatible = |new: &str, old: &str| {
            models::native_id(old)
                .is_some_and(|id| scores::missing(new) || models::native_id(new) == Some(id))
        };
        if compatible(show, old_show) && compatible(episode, old_episode) {
            keep_missing(show, old_show);
            keep_missing(episode, old_episode);
        }
    }
    // The lookup builders fall back to "Episode" and the show's synopsis
    // when neither service returns the episode's own title or description.
    if (scores::missing(episode_name) || episode_name == "Episode") && !scores::missing(old_name) {
        episode_name.clone_from(old_name);
    }
    if details.plot == *series_plot && old.plot != *old_series_plot && !scores::missing(&old.plot) {
        details.plot.clone_from(&old.plot);
    }
    // A verified native pair can already have a score when its first
    // IMDb episode link arrives. Fill only a gap. The old check may
    // have covered just the series, so leave the episode check due.
    if scores::imdb_label(&details.imdb_rating).is_empty()
        && !scores::imdb_label(&old.imdb_rating).is_empty()
        && (episode == saved_episode || saved_episode.is_none())
    {
        details.imdb_rating.clone_from(&old.imdb_rating);
    }
    keep_critic_scores(details, old, false);
    keep_missing(&mut details.runtime, &old.runtime);
    keep_known_genre(&mut details.genre, &old.genre);
    keep_missing(&mut details.director, &old.director);
    keep_missing(&mut details.plot, &old.plot);
}

/// Carry user edits from the live source record; a shelf chosen for a show belongs to that show.
pub fn keep_live_choices(fresh: &mut AxonCatalogRecord, current: &AxonCatalogRecord) {
    keep_choices(fresh, current, false, 0);
}

/// Fix Match for a whole show: its page is to say what the show chosen says. An IMDb title that the
/// show chosen does not confirm goes with the rest of the old match. What the user set stays.
pub fn keep_show_choices(fresh: &mut AxonCatalogRecord, current: &AxonCatalogRecord) {
    let old = series_identity(current);
    if old == Some(None) || old == series_identity(fresh) {
        keep_live_choices(fresh, current);
        return;
    }
    let genre = if same_shelf(fresh, current) {
        current.shelf_genre()
    } else {
        ""
    };
    fresh.set_shelf_genre(genre.to_owned());
    fresh.set_watched(current.is_watched());
    fresh.set_added_unix_secs(current.added_unix_secs());
}

// Only the title search finished. The episode ID and rating checks retain
// their own timestamps, including when we schedule a retry with zero.
pub(super) fn set_title_lookup_time(record: &mut AxonCatalogRecord, time: u64) {
    match record {
        AxonCatalogRecord::Movie {
            last_lookup_unix_secs,
            ..
        }
        | AxonCatalogRecord::TvSeriesEpisode {
            last_lookup_unix_secs,
            ..
        } => {
            *last_lookup_unix_secs = time;
        }
    }
}

pub(super) fn keep_choices(
    fresh: &mut AxonCatalogRecord,
    current: &AxonCatalogRecord,
    moved: bool,
    scan_started: u64,
) {
    fresh.set_watched(current.is_watched());
    fresh.set_added_unix_secs(current.added_unix_secs());
    if same_shelf(fresh, current) {
        fresh.set_shelf_genre(current.shelf_genre().to_owned());
        keep_episode_link(fresh, current);
        keep_episode_details(fresh, current);
        if let (
            AxonCatalogRecord::TvSeriesEpisode {
                year_display,
                series_plot,
                details,
                ..
            },
            AxonCatalogRecord::TvSeriesEpisode {
                year_display: year,
                series_plot: plot,
                details: old,
                ..
            },
        ) = (&mut *fresh, current)
        {
            keep_known_year(year_display, year);
            keep_missing(series_plot, plot);
            keep_missing(&mut details.poster_url, &old.poster_url);
        }
        // IMDb can rate the series before the episode has an ID of its
        // own. Keep the verified series rating independently. An episode
        // with a new ID must still be checked against the ratings file.
        if let (Some(series), Some(old_series)) = (series_identity(fresh), series_identity(current))
            && series == old_series
        {
            let episode = episode_identity(fresh, series);
            let same_episode =
                episode.flatten().is_some() && episode == episode_identity(current, series);
            let known_series = series.is_some();
            // OMDb can supply ratings before IMDb's first dataset check.
            // A partial response must not erase either known value.
            let newer =
                newer_saved_rating(current.imdb_rated_unix_secs(), fresh.imdb_rated_unix_secs());
            use crate::Core::scores::imdb_label;
            if same_episode && !imdb_label(&current.details().imdb_rating).is_empty() {
                // A rating accepted while a full lookup was in flight resets
                // its dataset date. Keep its own timestamp too, so replaying
                // this same scan cannot replace the later score.
                let lookup = current.last_lookup_unix_secs();
                let later = scan_started != 0
                    && known_series
                    && current.imdb_rated_unix_secs() == 0
                    && fresh.imdb_rated_unix_secs() == 0
                    && lookup > scan_started
                    && lookup > fresh.last_lookup_unix_secs()
                    && lookup <= crate::Core::unix_now()
                    && (moved
                        || scanner::cached_file(*current.fingerprint(), *fresh.fingerprint()));
                if later {
                    fresh.set_imdb_rating(current.details().imdb_rating.clone(), lookup);
                } else if newer || imdb_label(&fresh.details().imdb_rating).is_empty() {
                    fresh.set_title_imdb_rating(&current.details().imdb_rating);
                }
            }
            if (known_series || same_episode)
                && !imdb_label(current.series_imdb_rating()).is_empty()
                && (newer || imdb_label(fresh.series_imdb_rating()).is_empty())
            {
                fresh.set_series_imdb_rating(current.series_imdb_rating());
            }
            if newer && (same_episode || (known_series && episode == Some(None))) {
                fresh.set_imdb_rated_unix_secs(current.imdb_rated_unix_secs());
            }
        }
    } else if !current.shelf_genre().is_empty() && can_carry_local_shelf(fresh, current, moved) {
        fresh.set_shelf_genre(current.shelf_genre().to_owned());
    } else {
        fresh.set_shelf_genre(String::new());
    }
    keep_movie_details(fresh, current);
}
