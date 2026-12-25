//! OMDb returns Rotten Tomatoes and Metacritic scores with a movie lookup.
//! For movies identified without OMDb, a background pass requests scores by
//! IMDb ID when a library opens, after a scan and after Fix Match. A completed
//! check can return no scores. A failed request leaves that movie for the next
//! pass, and the pass goes on with the others. It ends when OMDb cannot be
//! reached, refuses the key or has reached its daily limit.

use std::hash::{BuildHasher, RandomState};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use crate::Core::{
    imdb_data::rating_id,
    models::{AxonCatalogRecord, AxonDirectoryCatalog, ExtendedDetails},
    omdb::{OmdbClient, OmdbError},
    replies::Failures,
};

/// A movie to ask OMDb about, with the state that made the request necessary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Asked {
    pub key: String,
    pub imdb_id: String,
    tmdb_id: String,
    checked_before: u64,
    lookup_before: u64,
    tomatoes_before: String,
    metacritic_before: String,
    manual_match: bool,
    omdb_pending: bool,
}

/// Providers can indicate missing data with whitespace or an N/A marker.
pub(crate) fn present(value: &str) -> Option<&str> {
    let value = value.trim();
    (!value.is_empty() && !value.eq_ignore_ascii_case("N/A")).then_some(value)
}

pub(crate) fn missing(value: &str) -> bool {
    present(value).is_none()
}

/// AXON imports can contain unrecognised scores. Only display a rating the
/// provider reader would accept, and allow a later lookup to fill that gap.
pub(crate) fn imdb_label(value: &str) -> &str {
    let value = value.trim();
    if crate::Core::imdb_data::tenths_of(value.as_bytes()).is_some() {
        value
    } else {
        ""
    }
}

const GENRE_RETRY_SECS: u64 = 7 * 24 * 60 * 60;

/// A single provider genre. Manual shelf choices are stored separately.
/// Reject control characters before trimming as they can occur at either end.
pub(crate) fn genre_placeholder(part: &str) -> bool {
    let name = part.trim();
    missing(name)
        || name.eq_ignore_ascii_case(crate::Core::shelf::UNSORTED_SHELF)
        || name.eq_ignore_ascii_case(r"\N")
        || part.chars().any(char::is_control)
}

pub(crate) fn genre_names(value: &str) -> impl Iterator<Item = &str> {
    value
        .split(',')
        .filter(|part| !genre_placeholder(part))
        .map(str::trim)
}

pub(crate) fn missing_genre(value: &str) -> bool {
    genre_names(value).next().is_none()
}

/// A completed score check can leave a matched movie without any usable
/// genre. Try its own IMDb ID at most weekly while it remains unsorted.
pub(crate) fn wanted_at(catalog: &AxonDirectoryCatalog, now: u64) -> Vec<Asked> {
    let mut wanted = Vec::new();
    crate::Core::parallel::select(
        catalog.entries.iter(),
        512,
        |(key, row)| target(key, row, now),
        |movie| wanted.push(movie),
    );
    wanted
}

pub(crate) fn target(key: &str, record: &AxonCatalogRecord, now: u64) -> Option<Asked> {
    let AxonCatalogRecord::Movie {
        omdb_pending,
        scores_checked_unix_secs,
        manual_match,
        tmdb_id,
        last_lookup_unix_secs,
        details,
        shelf_genre,
        ..
    } = record
    else {
        return None;
    };
    // An automatic match asks for scores during the scan. A manual match
    // keeps its identity and needs the request by ID.
    let due = if *omdb_pending {
        *manual_match
    } else {
        *scores_checked_unix_secs == 0
            || ((now < *scores_checked_unix_secs
                || now.saturating_sub(*scores_checked_unix_secs) >= GENRE_RETRY_SECS)
                && shelf_genre.trim().is_empty()
                && missing_genre(&details.genre))
    };
    if !due {
        return None;
    }
    // A saved page alone can name a film. A conflicting link cannot
    // corroborate an ID.
    let imdb_id = rating_id(record);
    (!imdb_id.is_empty()).then(|| Asked {
        key: key.to_owned(),
        imdb_id: imdb_id.into_owned(),
        tmdb_id: tmdb_id.clone(),
        checked_before: *scores_checked_unix_secs,
        lookup_before: *last_lookup_unix_secs,
        tomatoes_before: details.rotten_tomatoes.clone(),
        metacritic_before: details.metacritic.clone(),
        manual_match: *manual_match,
        omdb_pending: *omdb_pending,
    })
}

/// What OMDb answered.
#[derive(Debug, Default)]
pub struct Found {
    /// Each movie OMDb answered for, with its scores (none when OMDb does not know the movie, or
    /// contradicts itself about it), in the order asked.
    pub movies: Vec<(Asked, Option<ExtendedDetails>)>,
    /// Why a movie got no answer, if one did not: it is asked about at the next pass, with those
    /// the pass did not get to. Never holds the key.
    pub stopped: Option<String>,
    /// When OMDb was asked (Unix seconds).
    pub checked: u64,
}

// Do not let repeated scans or opening another library restart a failed
// pass immediately. A changed key can be tried without delay. Store only a
// process-local keyed fingerprint, never the credential or response URL.
#[derive(Default)]
struct RetryGate {
    fingerprint: RandomState,
    blocked: Option<(u64, Instant, Duration)>,
}

impl RetryGate {
    fn blocked(&self, key: u64, now: Instant) -> bool {
        self.blocked.is_some_and(|(previous, start, delay)| {
            key == previous && now.saturating_duration_since(start) < delay
        })
    }
}

pub fn ask(api_key: String, wanted: Vec<Asked>, now: u64, cancel: Arc<AtomicBool>) -> Found {
    static GATE: LazyLock<Mutex<RetryGate>> = LazyLock::new(Mutex::default);
    let key = {
        let gate = GATE.lock().unwrap_or_else(|e| e.into_inner());
        let key = gate.fingerprint.hash_one(api_key.trim());
        if gate.blocked(key, Instant::now()) {
            return Found {
                stopped: Some("OMDb checks are paused after an earlier failure".into()),
                ..Found::default()
            };
        }
        key
    };
    let mut client = OmdbClient::new(api_key, Some(cancel.clone()));
    collect(&mut client, wanted, now, Some(&cancel), |delay| {
        GATE.lock().unwrap_or_else(|e| e.into_inner()).blocked = Some((key, Instant::now(), delay));
    })
}

#[cfg(test)]
fn ask_with(client: &mut OmdbClient, wanted: Vec<Asked>, now: u64) -> Found {
    collect(client, wanted, now, None, |_| {})
}

fn collect(
    client: &mut OmdbClient,
    wanted: Vec<Asked>,
    now: u64,
    cancel: Option<&AtomicBool>,
    mut pause: impl FnMut(Duration),
) -> Found {
    let mut found = Found {
        checked: now,
        ..Found::default()
    };
    let mut failures = Failures::default();
    for asked in wanted {
        if cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
            break;
        }
        let scores = match client.title_details(&asked.imdb_id) {
            Ok(details) => details,
            Err(OmdbError::NotFound(_) | OmdbError::InvalidRecord(_)) => None,
            Err(err) => {
                found.stopped = Some(err.to_string());
                let ends = match &err {
                    OmdbError::Fatal(_) => {
                        pause(Duration::from_secs(60 * 60));
                        true
                    }
                    OmdbError::Transient(_) => {
                        let ends = failures.add(&asked.imdb_id);
                        if ends {
                            pause(Duration::from_secs(5 * 60));
                        }
                        ends
                    }
                    _ => true,
                };
                if ends {
                    break;
                }
                continue;
            }
        };
        failures.clear();
        found.movies.push((asked, scores));
    }
    found
}

/// Keeps OMDb's answers in the open library's records: each movie asked about, while it is still
/// that movie (a Fix Match meanwhile gives it another IMDb ID), gets its scores (or none) and
/// when OMDb was asked. Only keys accepted against the current catalogue need saving.
pub(crate) fn apply_changes<'a>(
    catalog: &mut AxonDirectoryCatalog,
    found: &'a Found,
) -> Vec<&'a str> {
    let mut changed = Vec::new();
    for (asked, scores) in &found.movies {
        let Some(record) = catalog.entries.get_mut(&asked.key) else {
            continue;
        };
        // A page-only correction can invalidate an outstanding request
        // without changing either the bare ID or the lookup timestamp.
        if rating_id(record) != asked.imdb_id.as_str() {
            continue;
        }
        let AxonCatalogRecord::Movie {
            tmdb_id,
            details,
            scores_checked_unix_secs,
            last_lookup_unix_secs,
            manual_match,
            omdb_pending,
            ..
        } = record
        else {
            continue;
        };
        // A clock rollback can put the original stamp in the future. Comparing
        // it with the snapshot also protects a newer answer in the same second.
        if *tmdb_id != asked.tmdb_id
            || *scores_checked_unix_secs != asked.checked_before
            || *last_lookup_unix_secs != asked.lookup_before
            || *manual_match != asked.manual_match
            || *omdb_pending != asked.omdb_pending
        {
            continue;
        }
        if let Some(own) = scores {
            // An edit or rescan can change just one score without changing the
            // movie or its timestamps. Apply only the fields still as requested.
            let repairing_genre = asked.checked_before != 0 && !asked.omdb_pending;
            if details.rotten_tomatoes == asked.tomatoes_before
                && !own.rotten_tomatoes.is_empty()
                && (!repairing_genre
                    || crate::Core::omdb::tomatoes_score(&details.rotten_tomatoes).is_none())
            {
                details.rotten_tomatoes.clone_from(&own.rotten_tomatoes);
            }
            if details.metacritic == asked.metacritic_before
                && !own.metacritic.is_empty()
                && (!repairing_genre
                    || crate::Core::omdb::score_out_of_100(&details.metacritic).is_none())
            {
                details.metacritic.clone_from(&own.metacritic);
            }
            // Movies identified before an OMDb key was set are already matched.
            // This may be their only by-ID lookup. Fill gaps without replacing
            // a rating from IMDb's daily file or details from the original match.
            if imdb_label(&details.imdb_rating).is_empty()
                && !imdb_label(&own.imdb_rating).is_empty()
            {
                details.imdb_rating.clone_from(&own.imdb_rating);
            }
            if missing_genre(&details.genre) && !missing_genre(&own.genre) {
                details.genre.clone_from(&own.genre);
            }
            for (existing, additional) in [
                (&mut details.director, &own.director),
                (&mut details.plot, &own.plot),
                (&mut details.runtime, &own.runtime),
                (&mut details.poster_url, &own.poster_url),
            ] {
                if missing(existing) && !missing(additional) {
                    existing.clone_from(additional);
                }
            }
        }
        if *manual_match {
            *omdb_pending = false;
        }
        // Zero is reserved for an unanswered request.
        *scores_checked_unix_secs = found.checked.max(1);
        changed.push(asked.key.as_str());
    }
    changed
}

#[cfg(test)]
fn apply(catalog: &mut AxonDirectoryCatalog, found: &Found) -> bool {
    !apply_changes(catalog, found).is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Core::{
        models::{ExtendedDetails, FileFingerprint},
        omdb,
        test_server::serve,
    };

    const NOW: u64 = 1_796_400_000;

    fn movie(imdb_id: &str, omdb_pending: bool, checked: u64) -> AxonCatalogRecord {
        AxonCatalogRecord::Movie {
            title: "A Movie".into(),
            year: "1999".into(),
            imdb_id: imdb_id.into(),
            imdb_url: String::new(),
            raw_filename: "a.mkv".into(),
            file_path: "/lib/a.mkv".into(),
            watched: false,
            fingerprint: FileFingerprint::default(),
            details: ExtendedDetails::default(),
            manual_match: false,
            last_lookup_unix_secs: 1,
            shelf_genre: String::new(),
            tmdb_id: String::new(),
            omdb_pending,
            imdb_rated_unix_secs: 0,
            collection: String::new(),
            collection_tmdb_id: String::new(),
            collection_checked_unix_secs: 0,
            scores_checked_unix_secs: checked,
            added_unix_secs: 0,
        }
    }

    fn library(movies: Vec<(&str, AxonCatalogRecord)>) -> AxonDirectoryCatalog {
        let mut catalog = AxonDirectoryCatalog::default();
        for (key, record) in movies {
            catalog.entries.insert(key.to_string(), record);
        }
        catalog
    }

    fn asked(key: &str, imdb_id: &str) -> Asked {
        Asked {
            key: key.into(),
            imdb_id: imdb_id.into(),
            tmdb_id: String::new(),
            checked_before: 0,
            lookup_before: 1,
            tomatoes_before: String::new(),
            metacritic_before: String::new(),
            manual_match: false,
            omdb_pending: false,
        }
    }

    #[test]
    fn shared_metadata_checks_match_separate_passes_for_every_provider_combination() {
        use crate::Core::{
            collections, imdb_data,
            metadata::{MetadataChecks, MetadataPlan},
        };
        crate::Core::resources::worker_limit();
        let mut catalog = AxonDirectoryCatalog::default();
        let path = std::path::Path::new("Fern.S02E03.mkv");
        let mut episode = omdb::unmatched_record(
            &crate::Core::parser::parse_video_path(path, None),
            omdb::FileFacts::new(path, FileFingerprint::default()),
            0,
        );
        let AxonCatalogRecord::TvSeriesEpisode { series_imdb_id, .. } = &mut episode else {
            panic!()
        };
        *series_imdb_id = "tt41492493".into();
        catalog.entries.insert("A.mkv".into(), episode.clone());
        catalog.entries.insert("Z.mkv".into(), episode);
        for i in 0..crate::Core::parallel::ROW_BATCH + 13 {
            let prior = [0, NOW, NOW + 5, NOW - GENRE_RETRY_SECS][i % 4];
            let mut row = movie("tt0133093", i % 11 == 2, prior);
            let AxonCatalogRecord::Movie {
                imdb_id,
                imdb_url,
                collection_checked_unix_secs,
                imdb_rated_unix_secs,
                manual_match,
                shelf_genre,
                ..
            } = &mut row
            else {
                unreachable!()
            };
            *collection_checked_unix_secs =
                [NOW, 0, NOW - collections::SERIES_STANDS_SECS, NOW + 4][i % 4];
            *imdb_rated_unix_secs = prior;
            *manual_match = i % 7 == 3;
            if i % 13 == 1 {
                *shelf_genre = "Drama".into();
            }
            if i % 17 == 4 {
                *imdb_url = omdb::imdb_title_url("tt0111161");
            }
            if i % 19 == 5 {
                imdb_id.clear();
            }
            catalog.entries.insert(format!("Film.{i:05}.mkv"), row);
        }
        let ratings = imdb_data::wanted(&catalog, NOW);
        let collections = collections::wanted(&catalog, NOW);
        let scores = wanted_at(&catalog, NOW);
        assert!(ratings.ratings && !collections.is_empty() && !scores.is_empty());
        assert!(collections.len() < catalog.entries.len() && scores.len() < catalog.entries.len());
        for mask in 0..8 {
            let checks = MetadataChecks {
                ratings: mask & 1 != 0,
                collections: mask & 2 != 0,
                scores: mask & 4 != 0,
            };
            let plan = checks.plan(&catalog, NOW);
            if checks.ratings {
                assert_eq!(plan.ratings, ratings);
            } else {
                assert!(plan.ratings.is_empty());
            }
            if checks.collections {
                assert_eq!(plan.collections, collections);
            } else {
                assert!(plan.collections.is_empty());
            }
            if checks.scores {
                assert_eq!(plan.scores, scores);
            } else {
                assert!(plan.scores.is_empty());
            }
            assert_eq!(checks.plan(&catalog, 0), MetadataPlan::default());
        }
    }

    #[test]
    fn only_accepted_replies_queue_edits_when_other_movies_move_or_change() {
        use crate::Core::collections;
        let mut catalog = library(vec![
            ("a.mkv", movie("tt0111161", false, 0)),
            ("b.mkv", movie("tt0133093", false, 0)),
            ("c.mkv", movie("tt1234567", false, 0)),
            ("d.mkv", movie("tt7654321", false, 0)),
        ]);
        let scores = Found {
            checked: NOW,
            movies: wanted_at(&catalog, NOW)
                .into_iter()
                .map(|a| (a, None))
                .collect(),
            stopped: None,
        };
        let series = collections::Found {
            checked: NOW,
            movies: collections::wanted(&catalog, NOW)
                .into_iter()
                .map(|a| (a, None))
                .collect(),
            stopped: None,
        };
        assert_eq!(scores.movies.len(), 4);
        assert_eq!(series.movies.len(), 4);
        catalog.entries.remove("b.mkv");
        let replacement = movie("tt9999999", false, 0);
        catalog.entries.insert("c.mkv".into(), replacement.clone());
        assert_eq!(apply_changes(&mut catalog, &scores), ["a.mkv", "d.mkv"]);
        assert_eq!(
            collections::apply_changes(&mut catalog, &series),
            (false, vec!["a.mkv", "d.mkv"])
        );
        assert_eq!(catalog.entries["c.mkv"], replacement);
        assert!(!catalog.entries.contains_key("b.mkv"));
        assert!(apply_changes(&mut catalog, &scores).is_empty());
        assert!(
            collections::apply_changes(&mut catalog, &series)
                .1
                .is_empty()
        );
    }

    #[test]
    fn recently_checked_movies_and_unidentified_movies_are_not_due() {
        let catalog = library(vec![
            ("a.mkv", movie("tt0133093", false, 0)),
            // Asked already.
            ("b.mkv", movie("tt0000002", false, NOW - 1)),
            // Its lookup asks OMDb, and gets them then.
            ("c.mkv", movie("tt0000003", true, 0)),
            // Nothing to ask by.
            ("d.mkv", movie("  ", false, 0)),
        ]);
        assert_eq!(wanted_at(&catalog, NOW), [asked("a.mkv", "tt0133093")]);
    }

    #[test]
    fn a_matched_unsorted_movie_gets_its_genre_by_id_without_changing_an_edit() {
        let checked = NOW - GENRE_RETRY_SECS;
        let mut film = movie("tt0133093", false, checked);
        film.set_manual_match(true);
        if let AxonCatalogRecord::Movie { details, .. } = &mut film {
            details.genre = " N/A, ,n/a ".into();
            details.metacritic = "72".into();
            details.rotten_tomatoes = "82%".into();
        }
        let mut shelved = film.clone();
        shelved.set_shelf_genre("Classics".into());
        let mut catalog = library(vec![
            ("first", film.clone()),
            ("second", film.clone()),
            ("third", film),
            ("shelved", shelved),
        ]);
        assert!(wanted_at(&catalog, NOW - 1).is_empty());
        let requests = wanted_at(&catalog, NOW);
        assert_eq!(requests.len(), 3);
        assert_eq!(
            crate::Core::shelf::shelf_of(&catalog.entries["first"]),
            "Unsorted"
        );
        let (base, seen) = serve(vec![("GET", "i=tt0133093", 200,
            r#"{"Title":"The Matrix","Type":"movie","imdbID":"tt0133093","Genre":"Action","Metascore":"73","Ratings":[{"Source":"Rotten Tomatoes","Value":"83%"}],"Response":"True"}"#.to_string())]);
        let mut client = OmdbClient::with_endpoint("key".into(), None, format!("{base}/"), true);
        let found = ask_with(&mut client, requests, NOW);
        assert_eq!(seen.lock().unwrap().len(), 1);
        catalog
            .entries
            .get_mut("second")
            .unwrap()
            .set_shelf_genre("Family".into());
        if let Some(AxonCatalogRecord::Movie { details, .. }) = catalog.entries.get_mut("third") {
            details.genre = "Mystery".into();
        }
        assert!(apply(&mut catalog, &found));
        for (name, expected) in [
            ("first", "Action"),
            ("second", "Family"),
            ("third", "Mystery"),
            ("shelved", "Classics"),
        ] {
            let row = &catalog.entries[name];
            assert_eq!(crate::Core::shelf::shelf_of(row), expected);
            assert_eq!(row.details().metacritic, "72");
            assert_eq!(row.details().rotten_tomatoes, "82%");
            assert!(row.is_manual_match());
        }
        assert!(wanted_at(&catalog, NOW + GENRE_RETRY_SECS).is_empty());
    }

    #[test]
    fn an_empty_genre_answer_waits_a_week_and_a_quota_error_stops_the_pass() {
        let mut catalog = library(vec![("a", movie("tt0133093", false, 0))]);
        let reply = Found {
            checked: NOW,
            movies: vec![(asked("a", "tt0133093"), None)],
            ..Default::default()
        };
        assert!(apply(&mut catalog, &reply));
        assert!(wanted_at(&catalog, NOW + GENRE_RETRY_SECS - 1).is_empty());
        let again = NOW + GENRE_RETRY_SECS;
        catalog
            .entries
            .insert("b".into(), movie("tt0133094", false, 0));
        for message in ["Invalid API key!", "Request limit reached!"] {
            let (base, seen) = serve(vec![(
                "GET",
                "i=tt0133093",
                200,
                format!(r#"{{"Response":"False","Error":"{message}"}}"#),
            )]);
            let mut client =
                OmdbClient::with_endpoint("key".into(), None, format!("{base}/"), true);
            let start = Instant::now();
            let mut gate = RetryGate::default();
            let key = gate.fingerprint.hash_one("key");
            let found = collect(
                &mut client,
                wanted_at(&catalog, again),
                again,
                None,
                |delay| {
                    gate.blocked = Some((key, start, delay));
                },
            );
            assert_eq!(seen.lock().unwrap().len(), 1);
            assert!(found.stopped.is_some() && found.movies.is_empty());
            assert!(!apply(&mut catalog, &found));
            assert!(gate.blocked(key, start + Duration::from_secs(3599)));
            assert!(!gate.blocked(key, start + Duration::from_secs(3600)));
            assert!(!gate.blocked(gate.fingerprint.hash_one("changed"), start));
        }
    }

    #[test]
    fn omdbs_scores_are_kept_and_a_pass_stops_where_omdb_does() {
        let (base, _server_base) = serve(vec![
            ("GET", "i=tt0133093", 200,
             r#"{"Title":"The Matrix","Year":"1999","Type":"movie","imdbID":"tt0133093","Ratings":[{"Source":"Internet Movie Database","Value":"8.7/10"},{"Source":"Rotten Tomatoes","Value":"83%"},{"Source":"Metacritic","Value":"73/100"}],"Metascore":"73","Response":"True"}"#.to_string()),
            ("GET", "i=tt0000002", 200,
             r#"{"Response":"False","Error":"Incorrect IMDb ID."}"#.to_string()),
            ("GET", "i=tt0000003", 200,
             r#"{"Response":"False","Error":"Request limit reached!"}"#.to_string()),
        ]);
        let mut client = OmdbClient::with_endpoint("key".into(), None, format!("{base}/"), true);
        let mut catalog = library(vec![
            ("a.mkv", movie("tt0133093", false, 0)),
            ("b.mkv", movie("tt0000002", false, 0)),
            ("c.mkv", movie("tt0000003", false, 0)),
            ("d.mkv", movie("tt0000004", false, 0)),
        ]);
        let found = ask_with(&mut client, wanted_at(&catalog, NOW), NOW);
        assert_eq!(found.movies.len(), 2);
        let stopped = found.stopped.clone().expect("stopped");
        assert!(stopped.contains("Request limit reached"), "{stopped}");
        assert!(!stopped.contains("key"), "{stopped}");
        assert!(apply(&mut catalog, &found));
        let scores = |key: &str| match &catalog.entries[key] {
            AxonCatalogRecord::Movie {
                details,
                scores_checked_unix_secs,
                ..
            } => (
                details.rotten_tomatoes.clone(),
                details.metacritic.clone(),
                *scores_checked_unix_secs,
            ),
            AxonCatalogRecord::TvSeriesEpisode { .. } => unreachable!(),
        };
        assert_eq!(scores("a.mkv"), ("83%".into(), "73".into(), NOW));
        // OMDb does not know it: asked, and none.
        assert_eq!(scores("b.mkv"), (String::new(), String::new(), NOW));
        // Not answered: asked at the next pass.
        assert_eq!(scores("c.mkv"), (String::new(), String::new(), 0));
        assert_eq!(
            wanted_at(&catalog, NOW),
            [asked("c.mkv", "tt0000003"), asked("d.mkv", "tt0000004")]
        );
    }

    #[test]
    fn a_movie_that_omdb_calls_something_else_does_not_hold_the_others_up() {
        let mut catalog = library(vec![
            ("Band of Brothers/Part 1.mkv", movie("tt0185906", false, 0)),
            ("Odd.mkv", movie("tt0000001", false, 0)),
            ("The Matrix (1999).mkv", movie("tt0133093", false, 0)),
            ("Up (2009).mkv", movie("tt1049413", false, 0)),
        ]);
        let (base, seen) = serve(vec![
            ("GET", "i=tt0185906", 200,
             r#"{"Title":"Band of Brothers","Type":"series","imdbID":"tt0185906","imdbRating":"9.4","Metascore":"86","Response":"True"}"#.into()),
            // A page of another title is of no use, and is no outage either.
            ("GET", "i=tt0000001", 200,
             r#"{"Title":"Another","Type":"movie","imdbID":"tt0000002","Metascore":"12","Response":"True"}"#.into()),
            ("GET", "i=tt0133093", 200,
             r#"{"Title":"The Matrix","Type":"movie","imdbID":"tt0133093","Metascore":"73","Response":"True"}"#.into()),
            ("GET", "i=tt1049413", 200,
             r#"{"Title":"Up","Type":"movie","imdbID":"tt1049413","Metascore":"88","Response":"True"}"#.into()),
        ]);
        let mut client = OmdbClient::with_endpoint("key".into(), None, format!("{base}/"), true);
        let found = collect(&mut client, wanted_at(&catalog, NOW), NOW, None, |_| {
            panic!("nothing failed")
        });
        assert!(found.stopped.is_none());
        assert!(apply(&mut catalog, &found));
        for (key, score) in [
            ("Band of Brothers/Part 1.mkv", "86"),
            ("Odd.mkv", ""),
            ("The Matrix (1999).mkv", "73"),
            ("Up (2009).mkv", "88"),
        ] {
            assert_eq!(catalog.entries[key].details().metacritic, score, "{key}");
        }
        assert!(
            wanted_at(&catalog, NOW).is_empty(),
            "none is asked about again"
        );
        assert_eq!(seen.lock().unwrap().len(), 4);
    }

    #[test]
    fn one_movie_without_an_answer_waits_alone_but_an_outage_ends_the_pass() {
        let films = |ids: &[&str]| {
            library(
                ids.iter()
                    .map(|&id| (id, movie(id, false, 0)))
                    .collect::<Vec<_>>(),
            )
        };
        let catalog = films(&["tt0000001", "tt0133093"]);
        let mut routes = vec![("GET", "i=tt0000001", 500, "{}".into()); 3];
        routes.push(("GET", "i=tt0133093", 200,
             r#"{"Title":"The Matrix","Type":"movie","imdbID":"tt0133093","Metascore":"73","Response":"True"}"#.into()));
        let (base, _server) = serve(routes);
        let mut client = OmdbClient::with_endpoint("key".into(), None, format!("{base}/"), true);
        let mut pauses = 0;
        let found = collect(&mut client, wanted_at(&catalog, NOW), NOW, None, |_| {
            pauses += 1;
        });
        assert_eq!(found.movies.len(), 1);
        assert_eq!(found.movies[0].0.key, "tt0133093");
        assert!(found.stopped.is_some_and(|why| why.contains("HTTP 500")));
        assert_eq!(pauses, 0);

        let catalog = films(&["tt0000001", "tt0000002", "tt0000003", "tt0000004"]);
        let (base, seen) = serve(vec![("GET", "i=tt000000", 503, "{}".into()); 12]);
        let mut client = OmdbClient::with_endpoint("key".into(), None, format!("{base}/"), true);
        let found = collect(&mut client, wanted_at(&catalog, NOW), NOW, None, |delay| {
            assert_eq!(delay, Duration::from_secs(300));
            pauses += 1;
        });
        assert!(found.movies.is_empty() && found.stopped.is_some());
        assert_eq!(pauses, 1);
        assert!(
            seen.lock()
                .unwrap()
                .iter()
                .all(|r| !r.target.contains("tt0000004"))
        );
    }

    #[test]
    fn a_malformed_saved_rating_cannot_block_a_valid_omdb_answer() {
        let mut film = movie("tt0133093", false, 0);
        film.set_title_imdb_rating("11.0");
        let mut catalog = library(vec![("a.mkv", film)]);
        let request = wanted_at(&catalog, NOW).pop().unwrap();
        let found = Found {
            movies: vec![(
                request,
                Some(ExtendedDetails {
                    imdb_rating: "8.7".into(),
                    ..Default::default()
                }),
            )],
            checked: NOW,
            ..Found::default()
        };
        assert!(apply(&mut catalog, &found));
        assert_eq!(catalog.entries["a.mkv"].details().imdb_rating, "8.7");
        assert!(wanted_at(&catalog, NOW).is_empty());
    }

    #[test]
    fn a_later_omdb_key_fills_movie_gaps_without_replacing_known_details() {
        let mut first = movie("tt0133093", false, 0);
        let AxonCatalogRecord::Movie {
            tmdb_id, details, ..
        } = &mut first
        else {
            unreachable!()
        };
        *tmdb_id = "603".into();
        details.plot = "Original plot".into();
        let mut second = first.clone();
        second.set_title_imdb_rating("8.8");
        second.set_imdb_rated_unix_secs(NOW);
        second.set_manual_match(true);
        let mut catalog = library(vec![("a.mkv", first), ("b.mkv", second)]);
        let (base, seen) = serve(vec![("GET", "i=tt0133093", 200,
            r#"{"Title":"The Matrix","Type":"movie","imdbID":"tt0133093","imdbRating":"8.7","Director":"Director","Plot":"New plot","Metascore":"73","Response":"True"}"#.to_string())]);
        let mut client = OmdbClient::with_endpoint("key".into(), None, format!("{base}/"), true);
        let found = ask_with(&mut client, wanted_at(&catalog, NOW), NOW);
        assert!(apply(&mut catalog, &found));
        assert_eq!(seen.lock().unwrap().len(), 1);
        assert_eq!(catalog.entries["a.mkv"].details().imdb_rating, "8.7");
        assert_eq!(catalog.entries["b.mkv"].details().imdb_rating, "8.8");
        for movie in catalog.entries.values() {
            assert_eq!(movie.details().director, "Director");
            assert_eq!(movie.details().plot, "Original plot");
            assert_eq!(movie.details().metacritic, "73");
        }
        assert!(wanted_at(&catalog, NOW).is_empty());
    }

    #[test]
    fn a_same_second_check_fills_missing_details_without_repeating_the_request() {
        let mut record = movie("tt0133093", false, 0);
        if let AxonCatalogRecord::Movie {
            tmdb_id, details, ..
        } = &mut record
        {
            *tmdb_id = "603".into();
            details.rotten_tomatoes = " N/A ".into();
            details.metacritic = " ".into();
            details.director = "n/a".into();
            details.genre = " ".into();
            details.plot = "Known plot".into();
        }
        let mut catalog = library(vec![("a.mkv", record)]);
        let request = wanted_at(&catalog, NOW).pop().unwrap();
        let found = Found {
            checked: 1,
            movies: vec![(
                request,
                Some(ExtendedDetails {
                    director: "Director".into(),
                    genre: "Action".into(),
                    plot: "Other plot".into(),
                    ..Default::default()
                }),
            )],
            ..Found::default()
        };
        assert!(apply(&mut catalog, &found));
        let details = catalog.entries["a.mkv"].details();
        assert_eq!(details.director, "Director");
        assert_eq!(details.genre, "Action");
        assert_eq!(details.plot, "Known plot");
        assert!(matches!(
            catalog.entries["a.mkv"],
            AxonCatalogRecord::Movie {
                scores_checked_unix_secs: 1,
                last_lookup_unix_secs: 1,
                ..
            }
        ));
        assert!(wanted_at(&catalog, NOW).is_empty());
    }

    #[test]
    fn movie_scores_use_the_verified_page_or_id_without_rewriting_either() {
        let link = "https://www.imdb.com/title/tt0133093/";
        let film = |id: &str, page: &str| {
            let mut row = movie(id, false, 0);
            if let AxonCatalogRecord::Movie { imdb_url, .. } = &mut row {
                *imdb_url = page.into();
            }
            row
        };
        let mut catalog = library(vec![
            ("a", film("", link)),
            ("b", film(" TT0133093 ", "")),
            ("c", film("N/A", link)),
            ("disputed", film("tt0000002", link)),
            (
                "invalid",
                film("tt0133093", "https://example.org/title/tt0133093/"),
            ),
        ]);
        let before = catalog.clone();
        let requests = wanted_at(&catalog, NOW);
        assert_eq!(requests, ["a", "b", "c"].map(|key| asked(key, "tt0133093")));
        let (base, seen) = serve(vec![("GET", "i=tt0133093", 200,
            r#"{"Title":"The Matrix","Year":"1999","Type":"movie","imdbID":"tt0133093","Genre":"Sci-Fi","imdbRating":"8.7","Metascore":"73","Response":"True"}"#.into())]);
        let mut client = OmdbClient::with_endpoint("key".into(), None, format!("{base}/"), true);
        let reply = ask_with(&mut client, requests, NOW);
        assert!(reply.stopped.is_none());
        assert_eq!(seen.lock().unwrap().len(), 1);
        assert!(apply(&mut catalog, &reply));
        for key in ["a", "b", "c"] {
            let mut expected = before.entries[key].clone();
            if let AxonCatalogRecord::Movie {
                details,
                scores_checked_unix_secs,
                ..
            } = &mut expected
            {
                details.imdb_rating = "8.7".into();
                details.genre = "Sci-Fi".into();
                details.metacritic = "73".into();
                *scores_checked_unix_secs = NOW;
            }
            assert_eq!(catalog.entries[key], expected);
        }
        for key in ["invalid", "disputed"] {
            assert_eq!(catalog.entries[key], before.entries[key]);
        }
        assert!(wanted_at(&catalog, NOW).is_empty());
    }

    #[test]
    fn a_conflicting_movie_page_during_a_score_check_leaves_the_retry_due() {
        let mut catalog = library(vec![("film", movie("tt0133093", false, 0))]);
        let request = wanted_at(&catalog, NOW).pop().unwrap();
        let reply = Found {
            checked: NOW,
            movies: vec![(
                request.clone(),
                Some(ExtendedDetails {
                    metacritic: "73".into(),
                    genre: "Sci-Fi".into(),
                    ..Default::default()
                }),
            )],
            ..Default::default()
        };
        if let AxonCatalogRecord::Movie { imdb_url, .. } = catalog.entries.get_mut("film").unwrap()
        {
            *imdb_url = "https://www.imdb.com/title/tt0000002/".into();
        }
        let before = catalog.entries["film"].clone();
        assert!(!apply(&mut catalog, &reply));
        assert_eq!(catalog.entries["film"], before);
        assert!(wanted_at(&catalog, NOW).is_empty());
        if let AxonCatalogRecord::Movie { imdb_url, .. } = catalog.entries.get_mut("film").unwrap()
        {
            *imdb_url = "https://www.imdb.com/title/tt0133093/".into();
        }
        assert_eq!(wanted_at(&catalog, NOW), [request]);
    }

    #[test]
    fn a_late_critic_reply_only_updates_unchanged_fields() {
        let mut catalog = library(vec![("a.mkv", movie("tt0133093", false, 0))]);
        let asked = wanted_at(&catalog, NOW).pop().unwrap();
        let AxonCatalogRecord::Movie { details, .. } = catalog.entries.get_mut("a.mkv").unwrap()
        else {
            unreachable!()
        };
        details.rotten_tomatoes = "95%".into();
        let found = Found {
            movies: vec![(
                asked,
                Some(ExtendedDetails {
                    rotten_tomatoes: "83%".into(),
                    metacritic: "73".into(),
                    ..Default::default()
                }),
            )],
            checked: NOW,
            ..Found::default()
        };
        assert!(apply(&mut catalog, &found));
        let details = catalog.entries["a.mkv"].details();
        assert_eq!(details.rotten_tomatoes, "95%");
        assert_eq!(details.metacritic, "73");
        assert!(wanted_at(&catalog, NOW).is_empty());
    }

    #[test]
    fn a_movie_matched_to_another_title_meanwhile_keeps_its_own() {
        let mut catalog = library(vec![("a.mkv", movie("tt0000009", false, 0))]);
        let found = Found {
            movies: vec![(
                asked("a.mkv", "tt0133093"),
                Some(ExtendedDetails {
                    rotten_tomatoes: "83%".into(),
                    metacritic: "73".into(),
                    ..Default::default()
                }),
            )],
            stopped: None,
            checked: NOW,
        };
        assert!(!apply(&mut catalog, &found));
        assert_eq!(wanted_at(&catalog, NOW), [asked("a.mkv", "tt0000009")]);
    }

    #[test]
    fn future_check_does_not_block_an_unsorted_movie_after_clock_correction() {
        let film = movie("tt0133093", false, NOW + GENRE_RETRY_SECS);
        let mut shelved = film.clone();
        shelved.set_shelf_genre("Family".into());
        let mut catalog = library(vec![("film", film), ("shelved", shelved)]);
        let mut requests = wanted_at(&catalog, NOW);
        assert_eq!(requests.len(), 1);
        let request = requests.pop().unwrap();
        assert_eq!(request.key, "film");
        assert!(apply(
            &mut catalog,
            &Found {
                checked: NOW,
                movies: vec![(request, None)],
                ..Default::default()
            }
        ));
        assert!(wanted_at(&catalog, NOW + GENRE_RETRY_SECS - 1).is_empty());
        assert_eq!(wanted_at(&catalog, NOW + GENRE_RETRY_SECS).len(), 1);
    }

    #[test]
    fn genre_retry_repairs_only_unusable_critic_scores() {
        for (rt, mc, expected_rt, expected_mc) in [
            ("101%", "-1", "82%", "67"),
            ("90", "73/100", "82%", "67"),
            ("0%", "100", "0%", "100"),
            (" 100% ", " 0 ", " 100% ", " 0 "),
            ("bad", "71", "82%", "71"),
            ("70%", "999", "70%", "67"),
        ] {
            let mut film = movie("tt0133093", false, NOW - GENRE_RETRY_SECS);
            if let AxonCatalogRecord::Movie { details, .. } = &mut film {
                details.rotten_tomatoes = rt.into();
                details.metacritic = mc.into();
            }
            let mut catalog = library(vec![("film", film)]);
            let request = wanted_at(&catalog, NOW).pop().unwrap();
            let response = ExtendedDetails {
                genre: "Action".into(),
                rotten_tomatoes: "82%".into(),
                metacritic: "67".into(),
                ..Default::default()
            };
            assert!(apply(
                &mut catalog,
                &Found {
                    checked: NOW,
                    movies: vec![(request, Some(response))],
                    ..Default::default()
                }
            ));
            let d = catalog.entries["film"].details();
            assert_eq!(d.rotten_tomatoes, expected_rt);
            assert_eq!(d.metacritic, expected_mc);
            assert!(wanted_at(&catalog, NOW + GENRE_RETRY_SECS).is_empty());
        }
    }
}
