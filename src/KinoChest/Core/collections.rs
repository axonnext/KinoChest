//! A movie's series: the collection TMDB puts it in ("Pines of the North Collection"), so a
//! sort by title keeps a series' movies together, in release order, where its first title
//! alphabetically would be (see `shelf::compare_places`). A movie TMDB identifies gets its series
//! with its lookup; any other movie with a TMDB or an IMDb ID is asked about in the background,
//! by a pass when a library opens, after a scan, and after Fix Match, and every movie is asked
//! again a month after it last was, so a series a new sequel starts is found. Needs TMDB's token,
//! which goes only in the request's header (see `tmdb`).

use crate::Core::{
    imdb_data::valid_title_id,
    models::{AxonCatalogRecord, AxonDirectoryCatalog, native_id},
    parallel,
    replies::Failures,
    tmdb::{TmdbClient, TmdbCollection, TmdbError, TmdbFound, TmdbToken},
};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// How long what TMDB said of a movie's series stands before it is asked again.
pub const SERIES_STANDS_SECS: u64 = 30 * 24 * 60 * 60;

/// A movie to ask TMDB about: its catalog key, and the IDs it is asked about by (its TMDB ID when
/// TMDB identified it, else its IMDb ID, which TMDB finds it by).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Asked {
    checked_before: u64,
    collection_id_before: String,
    collection_name_before: String,
    pub key: String,
    pub tmdb_id: Option<u64>,
    pub imdb_id: String,
}

/// The movies of the open library whose series is due to be asked `now` (never asked, asked a
/// month ago or more, or asked at a time still to come, the clock having been put back), each
/// with a TMDB or an IMDb ID to ask by, in catalog order.
pub fn wanted(catalog: &AxonDirectoryCatalog, now: u64) -> Vec<Asked> {
    let mut wanted = Vec::new();
    parallel::select(
        catalog.entries.iter(),
        512,
        |(key, row)| target(key, row, now),
        |movie| wanted.push(movie),
    );
    wanted
}

pub(crate) fn target(key: &str, record: &AxonCatalogRecord, now: u64) -> Option<Asked> {
    let AxonCatalogRecord::Movie { collection, .. } = record else {
        return None;
    };
    let checked = record.collection_checked_unix_secs();
    if checked != 0 && checked <= now && now - checked < SERIES_STANDS_SECS {
        return None;
    }
    let tmdb_id = record.movie_tmdb_id().filter(|id| *id > 0);
    let imdb_id = record.title_imdb_id().trim();
    (tmdb_id.is_some() || valid_title_id(imdb_id)).then(|| Asked {
        key: key.to_owned(),
        checked_before: checked,
        collection_id_before: record.collection_tmdb_id().to_string(),
        collection_name_before: collection.clone(),
        tmdb_id,
        imdb_id: imdb_id.to_string(),
    })
}

/// What TMDB answered.
#[derive(Debug, Default)]
pub struct Found {
    /// Each movie TMDB answered for, with the series it is in (`None`: in none, or TMDB does not
    /// know the movie), in the order asked.
    pub movies: Vec<(Asked, Option<TmdbCollection>)>,
    /// Why a movie was left due or the pass stopped early. Never holds the token.
    pub stopped: Option<String>,
    /// When TMDB was asked (Unix seconds).
    pub checked: u64,
}

/// Asks TMDB for each movie's collection. A movie with a bad record, or without an answer, stays
/// due. The pass ends when it is cancelled, the token is refused, or TMDB cannot be reached.
pub fn ask(token: TmdbToken, wanted: Vec<Asked>, now: u64, cancel: Arc<AtomicBool>) -> Found {
    collect(
        &mut TmdbClient::new(token, Some(cancel.clone())),
        wanted,
        now,
        Some(&cancel),
    )
}

#[cfg(test)]
fn ask_with(client: &mut TmdbClient, wanted: Vec<Asked>, now: u64) -> Found {
    collect(client, wanted, now, None)
}

fn collect(
    client: &mut TmdbClient,
    wanted: Vec<Asked>,
    now: u64,
    cancel: Option<&AtomicBool>,
) -> Found {
    let mut found = Found {
        checked: now,
        ..Found::default()
    };
    // Movie details are cached by TMDB ID. Cache the IMDb lookup as well so
    // multiple copies of the same film do not spend another lookup each.
    let mut by_imdb = HashMap::new();
    let mut failures = Failures::default();
    for asked in wanted {
        if cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
            break;
        }
        match series_of(client, &asked, &mut by_imdb) {
            Ok(SeriesReply::Answered(series)) => {
                failures.clear();
                found.movies.push((asked, series));
            }
            Ok(SeriesReply::Conflict) | Err(TmdbError::InvalidRecord(_)) => {
                failures.clear();
                // Preserve the saved grouping and retry on the next pass. Other
                // movies can still be updated even if this mapping stays wrong.
                found.stopped =
                    Some("TMDB returned incomplete or conflicting collection details".into());
            }
            Err(err) => {
                found.stopped = Some(err.to_string());
                let film = asked
                    .tmdb_id
                    .map_or_else(|| asked.imdb_id.clone(), |id| id.to_string());
                if !matches!(err, TmdbError::Transient(_)) || failures.add(&film) {
                    break;
                }
            }
        }
    }
    found
}

enum SeriesReply {
    Answered(Option<TmdbCollection>),
    Conflict,
}

/// Only an identified movie with an explicit null collection can dissolve a
/// saved grouping. A missing movie leaves that grouping due for another pass.
fn missing_movie(asked: &Asked) -> SeriesReply {
    if !asked.collection_id_before.trim().is_empty()
        || !asked.collection_name_before.trim().is_empty()
    {
        SeriesReply::Conflict
    } else {
        SeriesReply::Answered(None)
    }
}

/// A retired TMDB ID can still have a current movie under its IMDb ID. Only
/// try that route when there is no stored ID or the old one returned 404.
fn series_of(
    client: &mut TmdbClient,
    asked: &Asked,
    by_imdb: &mut HashMap<String, TmdbFound>,
) -> Result<SeriesReply, TmdbError> {
    let direct = match asked.tmdb_id {
        Some(id) => client.movie(id)?,
        None => None,
    };
    let movie = match direct {
        Some(movie) => movie,
        None if !valid_title_id(&asked.imdb_id) => return Ok(missing_movie(asked)),
        None => {
            use std::collections::hash_map::Entry;
            let hit = match by_imdb.entry(asked.imdb_id.clone()) {
                Entry::Occupied(entry) => entry.into_mut(),
                Entry::Vacant(entry) => entry.insert(client.find_imdb(&asked.imdb_id)?),
            };
            let id = match hit {
                TmdbFound::Movie { id, .. } => *id,
                TmdbFound::Nothing => return Ok(missing_movie(asked)),
                _ => return Ok(SeriesReply::Conflict),
            };
            let Some(movie) = client.movie(id)? else {
                // A positive cross-reference followed by a missing movie
                // cannot settle membership.
                return Ok(SeriesReply::Conflict);
            };
            // When changing the native ID used for this lookup, require
            // the replacement's details to confirm the same IMDb title.
            if asked.tmdb_id.is_some() && movie.imdb_id != asked.imdb_id {
                return Ok(SeriesReply::Conflict);
            }
            movie
        }
    };
    if (valid_title_id(&asked.imdb_id)
        && !movie.imdb_id.is_empty()
        && movie.imdb_id != asked.imdb_id)
        || !movie.collection_checked
    {
        return Ok(SeriesReply::Conflict);
    }
    Ok(SeriesReply::Answered(movie.collection.clone()))
}

/// Keeps TMDB's answers in the open library's records: each movie asked about, while it is still
/// that movie (a Fix Match meanwhile gives it other IDs), gets its series (or none) and when TMDB
/// was asked. Returns whether a series changed (which moves movies in a sort by title), and
/// which records changed. Skipped replies must never add stale keys to a save.
pub(crate) fn apply_changes<'a>(
    catalog: &mut AxonDirectoryCatalog,
    found: &'a Found,
) -> (bool, Vec<&'a str>) {
    const GRAIN: usize = 128;
    let mut moved = false;
    let mut changed = Vec::new();
    let mut note = |asked: &'a Asked, (series_changed, any_changed): (bool, bool)| {
        moved |= series_changed;
        if any_changed {
            changed.push(asked.key.as_str());
        }
    };
    let replies = &found.movies;
    // Direct lookups avoid walking a large library for a handful of replies.
    // Repeated keys must see any edits made by earlier replies in this pass.
    if replies.len() < 2 * GRAIN
        || replies.len() < catalog.entries.len().div_ceil(4)
        || !replies.windows(2).all(|pair| pair[0].0.key < pair[1].0.key)
    {
        for (asked, series) in replies {
            if let Some(row) = catalog.entries.get_mut(&asked.key) {
                note(
                    asked,
                    apply_reply(row, asked, series.as_ref(), found.checked),
                );
            }
        }
        return (moved, changed);
    }

    // Both sides are in key order. Match in one walk, lending each live row
    // to at most one worker. Only the caller collects keys for the next save.
    let mut rows = catalog.entries.iter_mut().peekable();
    let mut batch = Vec::new();
    for window in replies.chunks(parallel::ROW_BATCH) {
        let parallel = window.len() >= 2 * GRAIN && crate::Core::resources::local_limit() > 1;
        for (asked, series) in window {
            while rows.next_if(|(key, _)| *key < &asked.key).is_some() {}
            let Some((_, row)) = rows.next_if(|(key, _)| *key == &asked.key) else {
                continue;
            };
            if parallel {
                batch.push((asked, series.as_ref(), row, (false, false)));
            } else {
                note(
                    asked,
                    apply_reply(row, asked, series.as_ref(), found.checked),
                );
            }
        }
        parallel::for_each_mut(&mut batch, GRAIN, |(asked, series, row, change)| {
            *change = apply_reply(row, asked, *series, found.checked);
        });
        for (asked, _, _, change) in batch.drain(..) {
            note(asked, change);
        }
    }
    (moved, changed)
}

fn apply_reply(
    record: &mut AxonCatalogRecord,
    asked: &Asked,
    series: Option<&TmdbCollection>,
    checked: u64,
) -> (bool, bool) {
    let AxonCatalogRecord::Movie { collection, .. } = &*record else {
        return (false, false);
    };
    // A clock correction can make a more recent edit look months older.
    // Compare the saved values even if the two checks share a timestamp.
    if record.movie_tmdb_id().filter(|id| *id > 0) != asked.tmdb_id
        || record.title_imdb_id().trim() != asked.imdb_id
        || record.collection_checked_unix_secs() != asked.checked_before
        || record.collection_tmdb_id() != asked.collection_id_before
        || collection != &asked.collection_name_before
    {
        return (false, false);
    }
    let Some(series) = series else {
        return record.set_collection("", "", checked);
    };
    // TMDB can confirm membership without returning the collection's name.
    // A saved name still belongs to the same collection, never to a new one.
    let name = if !crate::Core::scores::missing(&series.name) {
        series.name.as_str()
    } else if native_id(&asked.collection_id_before) == Some(series.id) {
        &asked.collection_name_before
    } else {
        ""
    };
    record.set_collection(&series.id.to_string(), name, checked)
}

#[cfg(test)]
fn apply(catalog: &mut AxonDirectoryCatalog, found: &Found) -> (bool, bool) {
    let (moved, changed) = apply_changes(catalog, found);
    (moved, !changed.is_empty())
}

#[cfg(test)]
mod tests {
    #[test]
    fn placeholder_collection_names_preserve_the_known_name() {
        let mut library = catalog(vec![("a.mkv", movie("tt9000010101", "22", 0))]);
        library.entries.get_mut("a.mkv").unwrap().set_collection(
            "295",
            "Saved",
            NOW - SERIES_STANDS_SECS,
        );
        let request = wanted(&library, NOW).pop().unwrap();
        let found = Found {
            checked: NOW,
            movies: vec![(
                request,
                Some(TmdbCollection {
                    id: 295,
                    name: "N/A".into(),
                }),
            )],
            ..Default::default()
        };
        apply(&mut library, &found);
        assert!(
            matches!(&library.entries["a.mkv"],AxonCatalogRecord::Movie{collection,..} if collection=="Saved")
        );
    }

    use super::*;
    use crate::Core::{
        models::{ExtendedDetails, FileFingerprint},
        test_server::serve,
    };

    const NOW: u64 = 1_796_400_000;
    const DAY: u64 = 24 * 60 * 60;

    fn movie(imdb_id: &str, tmdb_id: &str, checked: u64) -> AxonCatalogRecord {
        AxonCatalogRecord::Movie {
            title: "A Movie".into(),
            year: "2003".into(),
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
            tmdb_id: tmdb_id.into(),
            omdb_pending: false,
            imdb_rated_unix_secs: 0,
            collection: String::new(),
            collection_tmdb_id: String::new(),
            collection_checked_unix_secs: checked,
            scores_checked_unix_secs: 0,
            added_unix_secs: 0,
        }
    }

    fn episode() -> AxonCatalogRecord {
        AxonCatalogRecord::TvSeriesEpisode {
            show_name: "A Show".into(),
            year_display: "2026".into(),
            series_imdb_id: "tt41492493".into(),
            series_imdb_url: String::new(),
            episode_name: "An Episode".into(),
            season_number: Some(1),
            episode_number: 1,
            episode_imdb_id: "tt50384055".into(),
            episode_imdb_url: String::new(),
            raw_filename: "e.mkv".into(),
            file_path: "/lib/e.mkv".into(),
            watched: false,
            fingerprint: FileFingerprint::default(),
            details: ExtendedDetails::default(),
            manual_match: false,
            last_lookup_unix_secs: 1,
            shelf_genre: String::new(),
            series_tvdb_id: String::new(),
            episode_tvdb_id: String::new(),
            omdb_pending: false,
            series_tmdb_id: String::new(),
            episode_tmdb_id: String::new(),
            series_plot: String::new(),
            series_imdb_rating: String::new(),
            imdb_rated_unix_secs: 0,
            imdb_listed_unix_secs: 0,
            added_unix_secs: 0,
        }
    }

    fn catalog(records: Vec<(&str, AxonCatalogRecord)>) -> AxonDirectoryCatalog {
        AxonDirectoryCatalog {
            series_links: Default::default(),
            root_identity: String::new(),
            library_root: "/lib".into(),
            entries: records
                .into_iter()
                .map(|(key, record)| (key.to_string(), record))
                .collect(),
        }
    }

    fn asked(key: &str, tmdb_id: Option<u64>, imdb_id: &str) -> Asked {
        Asked {
            checked_before: 0,
            collection_id_before: String::new(),
            collection_name_before: String::new(),
            key: key.into(),
            tmdb_id,
            imdb_id: imdb_id.into(),
        }
    }

    #[test]
    fn ordered_reply_windows_skip_stale_rows_and_save_in_request_order() {
        let _activity = crate::Core::resources::activity();
        let mut library = catalog(vec![]);
        let count = parallel::ROW_BATCH + 300;
        for i in 0..count {
            let mut record = movie("tt9000010101", "22", 0);
            record.set_collection("295", "Saved", 0);
            library.entries.insert(format!("{i:05}"), record);
        }
        let found = Found {
            checked: NOW,
            movies: wanted(&library, NOW)
                .into_iter()
                .enumerate()
                .map(|(i, asked)| {
                    let series = (i % 2 == 0).then(|| TmdbCollection {
                        id: 295,
                        name: "N/A".into(),
                    });
                    (asked, series)
                })
                .collect(),
            ..Default::default()
        };
        library.entries.remove("00000");
        library.entries.insert("00002".into(), episode());
        library.entries.insert("00002b".into(), movie("", "22", 0));
        library
            .entries
            .get_mut("00003")
            .unwrap()
            .set_collection("295", "Edited", 0);
        let late = format!("{:05}", parallel::ROW_BATCH);
        library
            .entries
            .insert(late.clone(), movie("tt9000010102", "58", 0));
        let expected: Vec<_> = found
            .movies
            .iter()
            .map(|(asked, _)| asked.key.as_str())
            .filter(|key| !matches!(*key, "00000" | "00002" | "00003") && *key != late)
            .collect();
        assert_eq!(apply_changes(&mut library, &found), (true, expected));
        assert_eq!(library.entries["00001"].collection_tmdb_id(), "");
        assert_eq!(library.entries["00002b"].collection_checked_unix_secs(), 0);
        assert_eq!(library.entries[&late].collection_checked_unix_secs(), 0);
        for (key, name) in [("00003", "Edited"), ("00004", "Saved")] {
            assert!(
                matches!(&library.entries[key], AxonCatalogRecord::Movie { collection, .. } if collection == name)
            );
        }
        assert_eq!(apply_changes(&mut library, &found), (false, vec![]));
    }

    #[test]
    fn unordered_repeated_replies_still_apply_in_request_order() {
        let mut library = catalog(vec![]);
        for i in 0..300 {
            library
                .entries
                .insert(format!("{i:03}"), movie("", "22", 0));
        }
        let mut found = Found {
            checked: NOW,
            movies: wanted(&library, NOW)
                .into_iter()
                .rev()
                .map(|asked| (asked, None))
                .collect(),
            ..Default::default()
        };
        let first = found.movies[0].0.clone();
        found.movies.push((
            first,
            Some(TmdbCollection {
                id: 295,
                name: "Late".into(),
            }),
        ));
        let (moved, keys) = apply_changes(&mut library, &found);
        assert!(!moved);
        assert_eq!(
            keys,
            library
                .entries
                .keys()
                .rev()
                .map(String::as_str)
                .collect::<Vec<_>>()
        );
        assert_eq!(library.entries["299"].collection_tmdb_id(), "");
    }

    #[test]
    fn the_movies_whose_series_is_due_are_asked_about() {
        let library = catalog(vec![
            // Never asked: by its TMDB ID, or by its IMDb ID when TMDB did not identify it.
            ("a.mkv", movie("tt9000010101", "22", 0)),
            ("b.mkv", movie("tt9000010102", "", 0)),
            // Asked within the month; asked a month ago; asked at a time still to come.
            ("c.mkv", movie("tt9000010103", "285", NOW - 29 * DAY)),
            ("d.mkv", movie("tt9000010104", "1865", NOW - 30 * DAY)),
            ("e.mkv", movie("tt9000010105", "166426", NOW + DAY)),
            // Nothing to ask by; and an episode, which is no movie.
            ("f.mkv", movie("", "", 0)),
            ("g.mkv", episode()),
        ]);
        assert_eq!(
            wanted(&library, NOW),
            vec![
                asked("a.mkv", Some(22), "tt9000010101"),
                asked("b.mkv", None, "tt9000010102"),
                Asked {
                    checked_before: NOW - 30 * DAY,
                    ..asked("d.mkv", Some(1865), "tt9000010104")
                },
                Asked {
                    checked_before: NOW + DAY,
                    ..asked("e.mkv", Some(166426), "tt9000010105")
                },
            ]
        );
    }

    const CURSE: &str = r#"{"id":22,"title":"Pines of the North: The Winter Crossing",
        "release_date":"2003-07-09","imdb_id":"tt9000010101",
        "belongs_to_collection":{"id":295,"name":"Pines of the North Collection",
        "poster_path":null,"backdrop_path":null}}"#;
    const CHEST: &str = r#"{"id":58,"title":"Pines of the North: Dawn's Hill",
        "release_date":"2006-07-06","imdb_id":"tt9000010102",
        "belongs_to_collection":{"id":295,"name":"Pines of the North Collection"}}"#;
    const ALONE: &str = r#"{"id":9001,"title":"Something Wild","release_date":"1961-12-20",
        "imdb_id":"tt0055464","belongs_to_collection":null}"#;

    fn client(base: &str) -> TmdbClient {
        TmdbClient::with_endpoint(
            TmdbToken::new("secret-tmdb-token"),
            None,
            format!("{base}/3"),
            true,
        )
    }

    #[test]
    fn tmdb_is_asked_by_a_movies_tmdb_id_or_finds_it_by_its_imdb_id() {
        let (base, seen) = serve(vec![
            ("GET", "/3/movie/22", 200, CURSE.to_string()),
            (
                "GET",
                "/3/find/tt9000010102",
                200,
                r#"{"movie_results":[{"id":58,"title":"Pines of the North: Dawn's Hill"}],
                   "tv_results":[],"tv_episode_results":[]}"#
                    .to_string(),
            ),
            ("GET", "/3/movie/58", 200, CHEST.to_string()),
            ("GET", "/3/movie/9001", 200, ALONE.to_string()),
            (
                "GET",
                "/3/find/tt9999999",
                200,
                r#"{"movie_results":[],"tv_results":[],"tv_episode_results":[]}"#.to_string(),
            ),
        ]);
        let wanted = vec![
            asked("curse.mkv", Some(22), "tt9000010101"),
            asked("chest.mkv", None, "tt9000010102"),
            asked("wild.mkv", Some(9001), "tt0055464"),
            asked("unknown.mkv", None, "tt9999999"),
        ];
        let found = ask_with(&mut client(&base), wanted.clone(), NOW);
        let pines = TmdbCollection {
            id: 295,
            name: "Pines of the North Collection".into(),
        };
        assert_eq!(
            found.movies,
            vec![
                (wanted[0].clone(), Some(pines.clone())),
                (wanted[1].clone(), Some(pines)),
                (wanted[2].clone(), None),
                (wanted[3].clone(), None),
            ]
        );
        assert!(found.stopped.is_none());
        assert_eq!(found.checked, NOW);
        assert_eq!(seen.lock().unwrap().len(), 5);
    }

    #[test]
    fn a_retired_movie_id_can_rejoin_its_collection_through_imdb() {
        let mut library = catalog(vec![
            ("first.mkv", movie("tt9000010101", "21", 0)),
            ("copy.mkv", movie("tt9000010101", "0021", 0)),
            ("sequel.mkv", movie("tt9000010102", "58", NOW)),
        ]);
        library
            .entries
            .get_mut("copy.mkv")
            .unwrap()
            .set_collection("9", "Old", 0);
        library
            .entries
            .get_mut("sequel.mkv")
            .unwrap()
            .set_collection("295", "Series", NOW);
        let (base, seen) = serve(vec![
            ("GET", "/3/movie/21", 404, "{}".into()),
            (
                "GET",
                "/3/find/tt9000010101",
                200,
                r#"{"movie_results":[{"id":22}],"tv_results":[],"tv_episode_results":[]}"#.into(),
            ),
            ("GET", "/3/movie/22", 200, CURSE.into()),
        ]);
        let found = ask_with(&mut client(&base), wanted(&library, NOW), NOW);
        assert!(found.stopped.is_none());
        assert_eq!(
            seen.lock().unwrap().len(),
            3,
            "both copies reuse the same lookups"
        );
        assert_eq!(apply(&mut library, &found), (true, true));
        assert!(wanted(&library, NOW).is_empty());
        let order = crate::Core::shelf::movie_order(&library);
        for key in ["copy.mkv", "first.mkv", "sequel.mkv"] {
            assert_eq!(order[key].0, "295");
        }
    }

    #[test]
    fn an_unconfirmed_replacement_cannot_change_a_saved_collection() {
        for returned in ["tt9000010102", ""] {
            let mut library = catalog(vec![("film.mkv", movie("tt9000010101", "21", 0))]);
            library
                .entries
                .get_mut("film.mkv")
                .unwrap()
                .set_collection("9", "Saved", 0);
            let (base, seen) = serve(vec![
                ("GET", "/3/movie/21", 404, "{}".into()),
                (
                    "GET",
                    "/3/find/tt9000010101",
                    200,
                    r#"{"movie_results":[{"id":22}],"tv_results":[],"tv_episode_results":[]}"#
                        .into(),
                ),
                (
                    "GET",
                    "/3/movie/22",
                    200,
                    CURSE.replace("tt9000010101", returned),
                ),
            ]);
            let found = ask_with(&mut client(&base), wanted(&library, NOW), NOW);
            assert_eq!(seen.lock().unwrap().len(), 3);
            assert!(found.stopped.is_some());
            assert_eq!(apply(&mut library, &found), (false, false));
            assert_eq!(library.entries["film.mkv"].collection_tmdb_id(), "9");
            assert_eq!(wanted(&library, NOW).len(), 1);
        }
    }

    #[test]
    fn a_missing_movie_cannot_dissolve_a_saved_collection() {
        let mut library = catalog(vec![
            ("a.mkv", movie("tt9000010101", "22", 0)),
            ("b.mkv", movie("tt9000010102", "", 0)),
            ("c.mkv", movie("tt0055464", "9001", 0)),
        ]);
        let previous = NOW - SERIES_STANDS_SECS;
        for record in library.entries.values_mut() {
            record.set_collection("295", "Saved grouping", previous);
        }
        let (base, _server) = serve(vec![
            ("GET", "/3/movie/22", 404, "{}".into()),
            (
                "GET",
                "/3/find/tt9000010102",
                200,
                r#"{"movie_results":[],"tv_results":[],"tv_episode_results":[]}"#.into(),
            ),
            ("GET", "/3/movie/9001", 200, ALONE.into()),
        ]);
        let found = ask_with(&mut client(&base), wanted(&library, NOW), NOW);
        assert!(found.stopped.is_some());
        assert_eq!(apply(&mut library, &found), (true, true));
        for key in ["a.mkv", "b.mkv"] {
            assert_eq!(library.entries[key].collection_tmdb_id(), "295");
            assert_eq!(
                library.entries[key].collection_checked_unix_secs(),
                previous
            );
        }
        assert_eq!(wanted(&library, NOW).len(), 2);
        // The last movie still exists and explicitly has no collection.
        assert_eq!(library.entries["c.mkv"].collection_tmdb_id(), "");
        assert_eq!(library.entries["c.mkv"].collection_checked_unix_secs(), NOW);
    }

    #[test]
    fn a_collection_reply_without_a_name_keeps_only_the_same_collections_name() {
        let mut library = catalog(vec![
            ("a.mkv", movie("tt9000010101", "22", 0)),
            ("b.mkv", movie("tt9000010102", "58", 0)),
            ("c.mkv", movie("tt9000010103", "285", 0)),
        ]);
        for (key, record) in &mut library.entries {
            let id = if key == "c.mkv" { " 00295 " } else { "295" };
            record.set_collection(id, "Saved", NOW - SERIES_STANDS_SECS);
        }
        let mut found = Found {
            checked: NOW,
            ..Found::default()
        };
        for (request, id) in wanted(&library, NOW).into_iter().zip([295, 296, 295]) {
            found.movies.push((
                request,
                Some(TmdbCollection {
                    id,
                    name: String::new(),
                }),
            ));
        }
        assert_eq!(apply(&mut library, &found), (true, true));
        for (key, expected) in [("a.mkv", "Saved"), ("b.mkv", ""), ("c.mkv", "Saved")] {
            let AxonCatalogRecord::Movie { collection, .. } = &library.entries[key] else {
                unreachable!()
            };
            assert_eq!(collection, expected);
        }
        assert!(wanted(&library, NOW).is_empty());
    }

    #[test]
    fn one_unusable_result_cannot_block_later_movies() {
        let mut library = catalog(vec![
            ("a.mkv", movie("tt0000001", "", 0)),
            ("b.mkv", movie("tt0000002", "", 0)),
            ("c.mkv", movie("", "3", 0)),
            ("d.mkv", movie("", "4", 0)),
            ("e.mkv", movie("tt9000010101", "22", 0)),
        ]);
        for record in library.entries.values_mut() {
            record.set_collection("9", "Saved", 0);
        }
        let (base, seen) = serve(vec![
            (
                "GET",
                "/3/find/tt0000001",
                200,
                r#"{"movie_results":[{"id":1},{"id":2}],"tv_results":[],"tv_episode_results":[]}"#
                    .into(),
            ),
            (
                "GET",
                "/3/find/tt0000002",
                200,
                r#"{"movie_results":[{"id":"invalid"}],"tv_results":[],"tv_episode_results":[]}"#
                    .into(),
            ),
            (
                "GET",
                "/3/movie/3",
                200,
                r#"{"id":30,"title":"Another movie"}"#.into(),
            ),
            (
                "GET",
                "/3/movie/4",
                200,
                r#"{"id":4,"belongs_to_collection":null}"#.into(),
            ),
            ("GET", "/3/movie/22", 200, CURSE.into()),
        ]);
        let found = ask_with(&mut client(&base), wanted(&library, NOW), NOW);
        assert!(
            found.stopped.is_some(),
            "leave the conflicts due for the next pass"
        );
        assert_eq!(seen.lock().unwrap().len(), 5);
        assert_eq!(found.movies.len(), 1);
        assert_eq!(apply(&mut library, &found), (true, true));
        for key in ["a.mkv", "b.mkv", "c.mkv", "d.mkv"] {
            assert_eq!(library.entries[key].collection_tmdb_id(), "9");
            assert_eq!(library.entries[key].collection_checked_unix_secs(), 0);
        }
        assert_eq!(library.entries["e.mkv"].collection_tmdb_id(), "295");
        assert_eq!(wanted(&library, NOW).len(), 4);
    }

    #[test]
    fn a_service_outage_still_stops_collection_requests_after_retries() {
        let (base, seen) = serve(vec![("GET", "/3/movie/", 503, "{}".into()); 12]);
        let requests = vec![
            asked("a.mkv", Some(22), "tt9000010101"),
            asked("b.mkv", Some(58), "tt9000010102"),
            asked("c.mkv", Some(59), "tt9000010103"),
            asked("d.mkv", Some(60), "tt9000010104"),
        ];
        let found = ask_with(&mut client(&base), requests, NOW);
        assert!(found.movies.is_empty());
        assert!(found.stopped.unwrap().contains("503"));
        let seen = seen.lock().unwrap();
        assert!(!seen.is_empty() && seen.iter().all(|r| !r.target.ends_with("/60")));
    }

    #[test]
    fn a_movie_that_tmdb_fails_for_does_not_keep_the_series_from_the_others() {
        let mut routes = vec![("GET", "/3/movie/21", 500, "{}".into()); 3];
        routes.push(("GET", "/3/movie/22", 200, CURSE.into()));
        let (base, _server) = serve(routes);
        let mut library = catalog(vec![
            ("a.mkv", movie("tt9000010100", "21", 0)),
            ("b.mkv", movie("tt9000010101", "22", 0)),
        ]);
        let found = ask_with(&mut client(&base), wanted(&library, NOW), NOW);
        assert!(
            found
                .stopped
                .as_ref()
                .is_some_and(|why| why.contains("500"))
        );
        assert_eq!(apply(&mut library, &found), (true, true));
        assert_eq!(library.entries["b.mkv"].collection_tmdb_id(), "295");
        let due = wanted(&library, NOW);
        assert_eq!(due.len(), 1, "only the movie without an answer");
        assert_eq!(due[0].key, "a.mkv");
    }

    #[test]
    fn a_tmdb_that_cannot_answer_stops_the_pass_and_says_why() {
        let (base, _server_base) = serve(vec![
            ("GET", "/3/movie/22", 200, CURSE.to_string()),
            (
                "GET",
                "/3/movie/58",
                401,
                r#"{"status_code":7,"status_message":"Invalid API key."}"#.to_string(),
            ),
        ]);
        let wanted = vec![
            asked("curse.mkv", Some(22), "tt9000010101"),
            asked("chest.mkv", Some(58), "tt9000010102"),
            asked("wild.mkv", Some(9001), "tt0055464"),
        ];
        let found = ask_with(&mut client(&base), wanted, NOW);
        assert_eq!(found.movies.len(), 1, "the rest wait for the next pass");
        let why = found.stopped.expect("it stopped");
        assert!(
            !why.is_empty() && !why.contains("secret-tmdb-token"),
            "{why}"
        );
    }

    #[test]
    fn late_collection_replies_preserve_edits_after_clock_corrections() {
        let mut library = catalog(vec![("a.mkv", movie("tt9000010101", "22", 0))]);
        let old = Found {
            movies: vec![(wanted(&library, NOW).pop().unwrap(), None)],
            checked: NOW,
            ..Found::default()
        };
        for checked in [NOW - SERIES_STANDS_SECS, 0] {
            library
                .entries
                .get_mut("a.mkv")
                .unwrap()
                .set_collection("295", "Saved", checked);
            assert_eq!(apply(&mut library, &old), (false, false));
            assert_eq!(library.entries["a.mkv"].collection_tmdb_id(), "295");
        }
        let movie = library.entries.get_mut("a.mkv").unwrap();
        movie.set_collection("", "Saved", 0);
        let pending = wanted(&library, NOW).pop().unwrap();
        assert!(matches!(missing_movie(&pending), SeriesReply::Conflict));
    }

    #[test]
    fn tmdbs_answers_are_kept_while_the_movie_is_the_one_asked_about() {
        let mut library = catalog(vec![
            ("curse.mkv", movie("tt9000010101", "22", 0)),
            ("chest.mkv", movie("tt9000010102", "", 0)),
            ("wild.mkv", movie("tt0055464", "9001", 0)),
            // Fix Matched to another movie meanwhile.
            ("fixed.mkv", movie("tt0000009", "9", 0)),
        ]);
        let pines = TmdbCollection {
            id: 295,
            name: "Pines of the North Collection".into(),
        };
        let found = Found {
            movies: vec![
                (
                    asked("curse.mkv", Some(22), "tt9000010101"),
                    Some(pines.clone()),
                ),
                (asked("chest.mkv", None, "tt9000010102"), Some(pines)),
                (asked("wild.mkv", Some(9001), "tt0055464"), None),
                (asked("fixed.mkv", Some(8), "tt0000008"), None),
                (asked("gone.mkv", Some(7), "tt0000007"), None),
            ],
            stopped: None,
            checked: NOW,
        };
        assert_eq!(apply(&mut library, &found), (true, true));
        let entries = &library.entries;
        assert_eq!(entries["curse.mkv"].collection_tmdb_id(), "295");
        assert_eq!(entries["chest.mkv"].collection_tmdb_id(), "295");
        assert_eq!(entries["chest.mkv"].collection_checked_unix_secs(), NOW);
        assert_eq!(entries["wild.mkv"].collection_tmdb_id(), "");
        assert_eq!(entries["wild.mkv"].collection_checked_unix_secs(), NOW);
        assert_eq!(entries["fixed.mkv"].collection_checked_unix_secs(), 0);
        if let AxonCatalogRecord::Movie { collection, .. } = &entries["curse.mkv"] {
            assert_eq!(collection, "Pines of the North Collection");
        }
        // Nothing is due now; the same answers again change nothing.
        assert_eq!(wanted(&library, NOW).len(), 1, "only the Fix Matched movie");
        assert_eq!(apply(&mut library, &found), (false, false));
        // Asked again a month on: the stamp moves, the series stays.
        let mut later = Found {
            checked: NOW + 30 * DAY,
            ..Found::default()
        };
        for request in wanted(&library, later.checked) {
            if let Some((_, series)) = found.movies.iter().find(|(old, _)| {
                old.key == request.key
                    && old.tmdb_id == request.tmdb_id
                    && old.imdb_id == request.imdb_id
            }) {
                later.movies.push((request, series.clone()));
            }
        }
        assert_eq!(apply(&mut library, &later), (false, true));
        assert_eq!(
            library.entries["curse.mkv"].collection_checked_unix_secs(),
            later.checked
        );
    }
}
