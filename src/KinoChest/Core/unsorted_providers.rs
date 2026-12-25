//! Recover only movie genres, using the identities already in the catalogue.
//! No title or filename searches, record changes or score updates happen here.

use crate::Core::{
    imdb_data::{title_id, unsorted::needs_genre, verified_identity},
    models::{AxonCatalogRecord, AxonDirectoryCatalog, native_id},
    omdb::{IdLookupError, OmdbClient, OmdbError},
    replies::Failures,
    tmdb::{TmdbClient, TmdbError, TmdbFound, TmdbToken},
};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// Preserve provider order, including any less common genre names.
pub(crate) fn clean_genres(value: &str) -> String {
    let mut genres: Vec<&str> = Vec::new();
    for name in crate::Core::scores::genre_names(value) {
        if !genres
            .iter()
            .any(|g| crate::Core::shelf::same_genre(g, name))
        {
            genres.push(name);
        }
    }
    genres.join(", ")
}

/// Genres keyed by file, whether a service failed, and files whose identity
/// evidence blocks any further automatic repair during this pass.
type Outcome = (BTreeMap<String, String>, bool, BTreeSet<String>);

pub(crate) fn lookup(
    catalog: &AxonDirectoryCatalog,
    tmdb: TmdbToken,
    omdb: String,
    cancel: Arc<AtomicBool>,
) -> Outcome {
    let movies = tmdb
        .is_set()
        .then(|| TmdbClient::new(tmdb, Some(cancel.clone())));
    let titles = (!omdb.trim().is_empty()).then(|| OmdbClient::new(omdb, Some(cancel.clone())));
    collect(catalog, movies, titles, &cancel)
}

/// The clients cache individual movie hits and misses. Cache the extra IMDb
/// mappings and conflicts here as several files can share one provider ID.
#[derive(Default)]
struct Mappings {
    by_imdb: HashMap<String, Result<Option<u64>, TmdbError>>,
    invalid_movies: HashSet<u64>,
}

impl Mappings {
    fn genres(
        &mut self,
        client: &mut TmdbClient,
        native: Option<u64>,
        imdb: Option<&str>,
    ) -> Result<String, TmdbError> {
        let id = if let Some(id) = native {
            id
        } else if let Some(imdb) = imdb {
            let found = self.by_imdb.entry(imdb.to_owned()).or_insert_with(|| {
                match client.find_imdb(imdb)? {
                    TmdbFound::Movie { id, .. } => Ok(Some(id)),
                    // A miniseries or a special can be kept as a movie. TMDB then has no movie
                    // to take the genre from.
                    TmdbFound::Nothing | TmdbFound::Show { .. } | TmdbFound::Episode { .. } => {
                        Ok(None)
                    }
                }
            });
            let Some(id) = found.clone()? else {
                return Ok(String::new());
            };
            id
        } else {
            return Ok(String::new());
        };
        if self.invalid_movies.contains(&id) {
            return Err(TmdbError::InvalidRecord("Invalid movie details".into()));
        }
        let movie = match client.movie(id) {
            Ok(Some(movie)) => movie,
            Ok(None) => return Ok(String::new()),
            Err(err @ TmdbError::InvalidRecord(_)) => {
                self.invalid_movies.insert(id);
                return Err(err);
            }
            Err(err) => return Err(err),
        };
        if imdb.is_some_and(|saved| !movie.imdb_id.is_empty() && movie.imdb_id != saved) {
            return Err(TmdbError::InvalidRecord("Conflicting movie IDs".into()));
        }
        Ok(clean_genres(&movie.genres.join(", ")))
    }
}

fn collect(
    catalog: &AxonDirectoryCatalog,
    mut tmdb: Option<TmdbClient>,
    mut omdb: Option<OmdbClient>,
    cancel: &AtomicBool,
) -> Outcome {
    let mut answers = BTreeMap::new();
    let mut failed = false;
    let mut conflicts = BTreeSet::new();
    let mut mappings = Mappings::default();
    let mut uncertain = HashSet::new();
    let mut tmdb_failures = Failures::default();
    let mut omdb_failures = Failures::default();
    for (key, record) in &catalog.entries {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        if !needs_genre(record) {
            continue;
        }
        let AxonCatalogRecord::Movie {
            imdb_id,
            imdb_url,
            tmdb_id,
            ..
        } = record
        else {
            continue;
        };
        let Some(verified) = verified_identity(imdb_id, imdb_url) else {
            conflicts.insert(key.clone());
            continue;
        };
        let native = native_id(tmdb_id);
        if (native.is_none() && !crate::Core::scores::missing(tmdb_id))
            || verified.is_some_and(|id| uncertain.contains(&id))
        {
            conflicts.insert(key.clone());
            continue;
        }
        let imdb = verified.map(title_id);
        if let Some(client) = &mut tmdb {
            match mappings.genres(client, native, imdb.as_deref()) {
                Ok(genre) if !genre.is_empty() => {
                    tmdb_failures.clear();
                    answers.insert(key.clone(), genre);
                    continue;
                }
                Ok(_) | Err(TmdbError::NotFound(_)) => tmdb_failures.clear(),
                Err(TmdbError::Cancelled) => break,
                Err(TmdbError::InvalidRecord(_)) => {
                    tmdb_failures.clear();
                    failed = true;
                    conflicts.insert(key.clone());
                    continue;
                }
                Err(TmdbError::Fatal(_)) => {
                    failed = true;
                    tmdb = None;
                }
                Err(TmdbError::Transient(_)) => {
                    failed = true;
                    let film = native.map(|id| id.to_string()).or_else(|| imdb.clone());
                    if tmdb_failures.add(film.as_deref().unwrap_or(key)) {
                        tmdb = None;
                    }
                }
            }
        }
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        if let (Some(client), Some(id), Some(number)) = (&mut omdb, imdb, verified) {
            match client.movie_genre(&id) {
                Ok(Some(raw)) => {
                    omdb_failures.clear();
                    let genre = clean_genres(&raw);
                    if !genre.is_empty() {
                        answers.insert(key.clone(), genre);
                    }
                }
                Ok(None) | Err(IdLookupError::Request(OmdbError::NotFound(_))) => {
                    omdb_failures.clear();
                }
                Err(IdLookupError::Request(OmdbError::Cancelled)) => break,
                Err(IdLookupError::Conflict(_)) => {
                    omdb_failures.clear();
                    uncertain.insert(number);
                    conflicts.insert(key.clone());
                    failed = true;
                }
                Err(IdLookupError::Request(err)) => {
                    failed = true;
                    if matches!(err, OmdbError::Fatal(_)) || omdb_failures.add(&id) {
                        omdb = None;
                    }
                }
            }
        }
    }
    (answers, failed, conflicts)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Core::{
        omdb::{FileFacts, unmatched_record},
        test_server::serve,
    };

    fn movie(native: &str, id: &str, page: &str) -> AxonCatalogRecord {
        let facts = FileFacts {
            raw_filename: "Film.mkv".into(),
            file_path: "/lib/Film.mkv".into(),
            fingerprint: Default::default(),
        };
        let mut record = unmatched_record(&Default::default(), facts, 42);
        if let AxonCatalogRecord::Movie {
            tmdb_id,
            imdb_id,
            imdb_url,
            ..
        } = &mut record
        {
            *tmdb_id = native.into();
            *imdb_id = id.into();
            *imdb_url = page.into();
        }
        record
    }

    fn library(rows: &[AxonCatalogRecord]) -> AxonDirectoryCatalog {
        let mut catalog = AxonDirectoryCatalog::default();
        for (i, row) in rows.iter().enumerate() {
            catalog.entries.insert(format!("{i}.mkv"), row.clone());
        }
        catalog
    }

    fn tmdb(base: &str) -> Option<TmdbClient> {
        Some(TmdbClient::with_endpoint(
            TmdbToken::new("test"),
            None,
            format!("{base}/3"),
            true,
        ))
    }

    fn omdb(base: &str) -> Option<OmdbClient> {
        Some(OmdbClient::with_endpoint(
            "test".into(),
            None,
            format!("{base}/"),
            true,
        ))
    }

    #[test]
    fn exact_ids_only_and_one_request_per_movie_even_with_multiple_copies() {
        let (base, seen) = serve(vec![
            (
                "GET",
                "/3/movie/42",
                200,
                r#"{"id":42,"title":"Film","genres":[{"name":"Science Fiction"},{"name":"N/A"}]}"#
                    .into(),
            ),
            (
                "GET",
                "/3/find/tt1000001",
                200,
                r#"{"movie_results":[{"id":81}],"tv_results":[],"tv_episode_results":[]}"#.into(),
            ),
            (
                "GET",
                "/3/movie/81",
                200,
                r#"{"id":81,"title":"Film B","imdb_id":"tt1000001","genres":[{"name":"Drama"}]}"#
                    .into(),
            ),
        ]);
        let row = movie("42", "", "");
        let page = movie("", "", "https://www.imdb.com/title/tt1000001/");
        let mut chosen = movie("43", "", "");
        chosen.set_shelf_genre("My shelf".into());
        let mut sorted = movie("44", "", "");
        if let AxonCatalogRecord::Movie { details, .. } = &mut sorted {
            details.genre = "Thriller".into();
        }
        let catalog = library(&[
            row.clone(),
            row,
            page.clone(),
            page,
            chosen,
            sorted,
            movie("", "", ""),
        ]);
        let (genres, failed, conflicts) =
            collect(&catalog, tmdb(&base), omdb(&base), &AtomicBool::new(false));
        assert!(!failed && conflicts.is_empty());
        assert_eq!(
            genres.values().map(String::as_str).collect::<Vec<_>>(),
            ["Sci-Fi", "Sci-Fi", "Drama", "Drama"]
        );
        assert_eq!(seen.lock().unwrap().len(), 3);
    }

    #[test]
    fn page_only_omdb_lookup_keeps_usable_genres_and_ignores_scores() {
        let (base, seen) = serve(vec![("GET", "i=tt1000002", 200,
            r#"{"Response":"True","Type":"movie","Title":"Film","imdbID":"tt1000002","Genre":"N/A, , Comedy, comedy, \\N, Unsorted, Music","imdbRating":"9.2"}"#.into())]);
        let page = movie("", "", "https://www.imdb.com/title/tt1000002/");
        let catalog = library(&[page, movie("", "tt1000002", "")]);
        let (genres, failed, conflicts) =
            collect(&catalog, None, omdb(&base), &AtomicBool::new(false));
        assert!(!failed && conflicts.is_empty());
        assert_eq!(genres.len(), 2);
        assert!(genres.values().all(|g| g == "Comedy, Music"));
        assert_eq!(seen.lock().unwrap().len(), 1);
    }

    #[test]
    fn stored_and_returned_identity_conflicts_block_fallbacks() {
        let (base, seen) = serve(vec![(
            "GET",
            "/3/movie/41",
            200,
            r#"{"id":41,"title":"Other","imdb_id":"tt1000003","genres":[{"name":"Drama"}]}"#.into(),
        )]);
        let catalog = library(&[
            movie("40", "tt1000001", "https://www.imdb.com/title/tt1000002/"),
            movie("41", "tt1000002", ""),
            movie("invalid", "tt1000005", ""),
        ]);
        let (genres, failed, conflicts) =
            collect(&catalog, tmdb(&base), omdb(&base), &AtomicBool::new(false));
        assert!(failed && genres.is_empty());
        assert_eq!(conflicts, catalog.entries.keys().cloned().collect());
        assert_eq!(seen.lock().unwrap().len(), 1);
    }

    #[test]
    fn a_miniseries_or_a_special_kept_as_a_movie_gets_its_own_genre() {
        let (base, seen) = serve(vec![
            (
                "GET",
                "/3/find/tt1000004",
                200,
                r#"{"movie_results":[],"tv_results":[{"id":51}],"tv_episode_results":[]}"#.into(),
            ),
            ("GET","i=tt1000004",200,r#"{"Response":"True","Type":"series","Title":"Show","imdbID":"tt1000004","Genre":"Drama"}"#.into()),
            (
                "GET",
                "/3/find/tt1000005",
                200,
                r#"{"movie_results":[],"tv_results":[],"tv_episode_results":[{"id":61,"show_id":62,"season_number":0,"episode_number":1}]}"#.into(),
            ),
            ("GET","i=tt1000005",200,r#"{"Response":"True","Type":"episode","Title":"Special","imdbID":"tt1000005","Genre":"Comedy"}"#.into()),
        ]);
        let catalog = library(&[movie("", "tt1000004", ""), movie("", "tt1000005", "")]);
        let (genres, failed, conflicts) =
            collect(&catalog, tmdb(&base), omdb(&base), &AtomicBool::new(false));
        assert!(!failed && conflicts.is_empty());
        assert_eq!(
            genres,
            BTreeMap::from([
                ("0.mkv".into(), "Drama".into()),
                ("1.mkv".into(), "Comedy".into())
            ])
        );
        assert_eq!(seen.lock().unwrap().len(), 4);
    }

    #[test]
    fn one_movie_that_fails_does_not_end_the_asking_for_the_others() {
        let mut routes = vec![("GET", "i=tt1000002", 503, "{}".into()); 3];
        routes.push(("GET","i=tt1000003",200,r#"{"Response":"True","Type":"movie","Title":"Film","imdbID":"tt1000003","Genre":"Drama"}"#.into()));
        let (base, _seen) = serve(routes);
        let catalog = library(&[movie("", "tt1000002", ""), movie("", "tt1000003", "")]);
        let (genres, failed, conflicts) =
            collect(&catalog, None, omdb(&base), &AtomicBool::new(false));
        assert!(failed && conflicts.is_empty());
        assert_eq!(genres, BTreeMap::from([("1.mkv".into(), "Drama".into())]));
    }

    #[test]
    fn stop_a_refused_service_but_allow_the_other_to_fill_the_gap() {
        let (base, seen) = serve(vec![
            ("GET","/3/movie/42",401,"{}".into()),
            ("GET","i=tt1000002",200,r#"{"Response":"True","Type":"movie","Title":"Film","imdbID":"tt1000002","Genre":"Drama"}"#.into()),
        ]);
        let catalog = library(&[movie("42", "tt1000002", ""), movie("43", "", "")]);
        let (genres, failed, conflicts) =
            collect(&catalog, tmdb(&base), omdb(&base), &AtomicBool::new(false));
        assert!(failed && conflicts.is_empty());
        assert_eq!(genres, BTreeMap::from([("0.mkv".into(), "Drama".into())]));
        assert_eq!(seen.lock().unwrap().len(), 2);
    }

    #[test]
    fn reject_control_characters_in_provider_genres() {
        assert_eq!(
            clean_genres("Crime, F\0ilm, Science\nFiction, \tMusic, Drama"),
            "Crime, Drama"
        );
    }

    #[test]
    fn a_genre_repeated_in_other_letter_cases_is_kept_once_as_first_spelled() {
        for genre in ["Drama", "Science Fiction", "Ação", "Комедия"] {
            let mut listed = vec![genre.to_owned()];
            listed.extend(crate::Core::shelf::case_variants(genre));
            assert_eq!(clean_genres(&listed.join(", ")), genre, "{listed:?}");
        }
        assert_eq!(
            clean_genres("Ação, Ac\u{327}a\u{303}o, Drama"),
            "Ação, Drama"
        );
        assert_eq!(clean_genres("Comedy, Comedies"), "Comedy, Comedies");
    }

    #[test]
    fn server_failure_keeps_movie_ids_available_for_the_imdb_file() {
        let ids = ["tt1000002", "tt1000003", "tt1000004", "tt1000005"];
        let (base, seen) = serve(vec![("GET", "i=tt100000", 503, "{}".into()); 12]);
        let catalog = library(&ids.map(|id| movie("", id, "")));
        let (genres, failed, conflicts) =
            collect(&catalog, None, omdb(&base), &AtomicBool::new(false));
        assert!(failed && conflicts.is_empty() && genres.is_empty());
        let calls = seen.lock().unwrap();
        assert!(!calls.is_empty());
        assert!(
            calls.iter().all(|call| !call.target.contains(ids[3])),
            "three movies without an answer end the asking"
        );
    }

    #[test]
    fn wrong_omdb_id_or_kind_blocks_all_copies_but_other_movies_can_continue() {
        let (base, seen) = serve(vec![
            ("GET","i=tt1000002",200,r#"{"Response":"True","Type":"movie","Title":"Other","imdbID":"tt1000003","Genre":"Drama"}"#.into()),
            ("GET","i=tt1000004",200,r#"{"Response":"True","Type":"game","Title":"Game","imdbID":"tt1000004","Genre":"Drama"}"#.into()),
            ("GET","i=tt1000005",200,r#"{"Response":"True","Type":"movie","Title":"Film","imdbID":"tt1000005","Genre":"Comedy"}"#.into()),
        ]);
        let first = movie("", "tt1000002", "");
        let catalog = library(&[
            first.clone(),
            first,
            movie("", "tt1000004", ""),
            movie("", "tt1000005", ""),
        ]);
        let (genres, failed, conflicts) =
            collect(&catalog, None, omdb(&base), &AtomicBool::new(false));
        assert!(failed);
        assert_eq!(
            conflicts,
            BTreeSet::from(["0.mkv".into(), "1.mkv".into(), "2.mkv".into()])
        );
        assert_eq!(genres, BTreeMap::from([("3.mkv".into(), "Comedy".into())]));
        assert_eq!(seen.lock().unwrap().len(), 3);
    }

    #[test]
    fn disabled_or_cancelled_lookups_do_not_make_requests() {
        let catalog = library(&[movie("42", "tt1000002", "")]);
        assert_eq!(
            lookup(
                &catalog,
                TmdbToken::default(),
                String::new(),
                Arc::new(AtomicBool::new(false))
            ),
            Outcome::default()
        );
        let (base, seen) = serve(vec![]);
        assert_eq!(
            collect(&catalog, tmdb(&base), omdb(&base), &AtomicBool::new(true)),
            Outcome::default()
        );
        assert!(seen.lock().unwrap().is_empty());
    }
}
