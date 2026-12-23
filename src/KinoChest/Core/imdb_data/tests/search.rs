//! The searches for missing ratings and for matches, over small copies of IMDb's files.
use super::*;
use crate::Core::{lookup, omdb};

// These fixtures deliberately use the same name for a film and an episode.
// The shared title pass must keep their IDs and ratings independent.
pub(super) const SEARCH_FILM: &str =
    "tt9800015101\tmovie\tFirst Light\tFirst Light\t0\t2024\t\\N\t97\tDrama\n";

pub(super) fn search_library() -> AxonDirectoryCatalog {
    let mut film = movie("", "", 0);
    if let AxonCatalogRecord::Movie { title, .. } = &mut film {
        *title = "First Light".into();
    }
    catalog(vec![
        ("film", film),
        ("episode", missing_episode("First Light", 1, "")),
    ])
}

pub(super) struct SearchFixture(pub(super) std::path::PathBuf);

impl SearchFixture {
    pub(super) fn new() -> Self {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "kinochest-combined-{}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
            NEXT.fetch_add(1, Ordering::Relaxed),
        ));
        std::fs::create_dir(&dir).unwrap();
        let fixture = Self(dir);
        let header = std::str::from_utf8(HEADER).unwrap();
        for (file, rows) in [
            (EPISODES_FILE, EPISODES.to_string()),
            (BASICS, format!("{header}\n{MISSING_ROWS}{SEARCH_FILM}")),
            (RATINGS_FILE, format!("{RATINGS}tt9800015101\t7.8\t123\n")),
        ] {
            std::fs::write(fixture.0.join(file), gzipped(&rows)).unwrap();
        }
        fixture
    }

    pub(super) fn run(&self, library: &AxonDirectoryCatalog, scope: SearchScope) -> SearchResults {
        search_in(library, scope, NOW, &AtomicBool::new(false), &self.0).unwrap()
    }
}

impl Drop for SearchFixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn combined_search_separates_identically_named_movies_and_episodes_in_one_snapshot() {
    let fixture = SearchFixture::new();
    let mut library = search_library();
    let before = library.entries.clone();
    let found = fixture.run(&library, SearchScope::Both);
    assert_eq!(library.entries, before);
    let ratings = found.ratings.as_ref().unwrap();
    assert_eq!(ratings.taken(), NOW);
    assert_eq!(ratings.of("tt9800015101").as_deref(), Some("7.8"));
    assert_eq!(ratings.of("tt50370577").as_deref(), Some("7.1"));
    assert_eq!(found.movies.len(), 1);
    let proposal = &found.movies[0];
    assert_eq!(proposal.key, "film");
    assert!(proposal.detail().contains("IMDb 7.8"));
    assert_eq!(apply_missing(&mut library, &found.episodes), ["episode"]);
    assert_eq!(library.entries["episode"].title_imdb_id(), "tt50370577");
    assert_eq!(library.entries["episode"].details().imdb_rating, "7.1");
    assert_eq!(library.entries["episode"].series_imdb_rating(), "8.2");
    assert_eq!(library.entries["film"], before["film"]);
    let approved = proposal.accepted(&library, NOW).unwrap();
    assert!(approved.is_manual_match());
    assert_eq!(approved.title_imdb_id(), "tt9800015101");
    assert_eq!(approved.details().imdb_rating, "7.8");
    library.entries.insert(proposal.key.clone(), approved);
    assert!(apply_missing(&mut library, &found.episodes).is_empty());
    // With both gaps closed we should have no reason to open any file.
    std::fs::remove_dir_all(&fixture.0).unwrap();
    let repeat = fixture.run(&library, SearchScope::Both);
    assert!(repeat.movies.is_empty() && repeat.ratings.is_none());
    assert!(apply_missing(&mut library, &repeat.episodes).is_empty());
}

#[test]
fn unmatched_and_ratings_searches_skip_unneeded_files() {
    let mut library = search_library();
    let films = SearchFixture::new();
    std::fs::remove_file(films.0.join(EPISODES_FILE)).unwrap();
    let found = films.run(&library, SearchScope::Unmatched);
    assert_eq!(found.movies.len(), 1);
    assert!(apply_missing(&mut library, &found.episodes).is_empty());
    let episodes = SearchFixture::new();
    std::fs::remove_file(episodes.0.join(BASICS)).unwrap();
    library.entries.insert(
        "episode".into(),
        missing_episode("First Light", 1, "tt50370577"),
    );
    let found = episodes.run(&library, SearchScope::Episodes);
    assert!(found.movies.is_empty());
    assert_eq!(apply_missing(&mut library, &found.episodes), ["episode"]);
    assert!(!library.entries["film"].has_match());
}

#[test]
fn ambiguous_films_are_reviewable_but_not_applied_in_both_searches() {
    let fixture = SearchFixture::new();
    let mut library = search_library();
    let header = std::str::from_utf8(HEADER).unwrap();
    let conflicting_movie = SEARCH_FILM.replace("tt9800015101", "tt9800015102");
    let conflicting_titles = MISSING_ROWS.replace("Other Name", "First Light");
    let rows = format!("{header}\n{conflicting_titles}{SEARCH_FILM}{conflicting_movie}");
    std::fs::write(fixture.0.join(BASICS), gzipped(&rows)).unwrap();
    let before = library.entries.clone();
    for scope in [SearchScope::Unmatched, SearchScope::Both] {
        let found = fixture.run(&library, scope);
        assert_eq!(found.movies.len(), 2);
        assert!(
            found
                .movies
                .iter()
                .all(|s| s.key == "film" && s.evidence == movies::Evidence::Alternative)
        );
        assert_ne!(found.movies[0].page(), found.movies[1].page());
        assert!(apply_missing(&mut library, &found.episodes).is_empty());
        assert_eq!(library.entries, before);
    }
}

#[test]
fn cancellation_and_truncated_archives_never_publish_a_partial_search() {
    let library = search_library();
    let before = library.entries.clone();
    for file in [EPISODES_FILE, BASICS, RATINGS_FILE] {
        let fixture = SearchFixture::new();
        let path = fixture.0.join(file);
        let mut data = std::fs::read(&path).unwrap();
        // The uncompressed rows may all be readable despite the missing trailer.
        data.truncate(data.len() - 3);
        std::fs::write(path, data).unwrap();
        for cancelled in [true, false] {
            let cancel = AtomicBool::new(cancelled);
            let failure = search_in(&library, SearchScope::Both, NOW, &cancel, &fixture.0)
                .expect_err("a cancelled or incomplete input must yield no results");
            assert_eq!(failure.contains("cancel"), cancelled);
            assert_eq!(library.entries, before);
        }
    }
}

#[test]
fn imdb_progress_counts_compressed_bytes_and_resets_for_each_dataset() {
    use std::cell::RefCell;
    let http = client(true).unwrap();
    let active = AtomicBool::new(false);
    let mut body = gzipped(RATINGS);
    body.extend(gzipped(RATINGS));
    let size = body.len() as u64;
    let (base, server) = serve_bytes(vec![
        ("GET", EPISODES_FILE, 200, body.clone()),
        ("GET", BASICS, 200, body.clone()),
        ("GET", RATINGS_FILE, 200, body),
    ]);
    for (file, stage) in [
        (EPISODES_FILE, "Episode listings"),
        (BASICS, "Titles"),
        (RATINGS_FILE, "Ratings"),
    ] {
        let events = RefCell::new(Vec::new());
        let log = |p: Progress| events.borrow_mut().push((p.stage, p.received, p.total));
        let result = download_with_progress(&http, &base, file, &active, Some(&log), |reader| {
            let mut text = String::new();
            reader.read_to_string(&mut text)?;
            Ok(text)
        })
        .unwrap();
        assert_eq!(result, RATINGS.repeat(2));
        let seen = events.borrow();
        assert_eq!(seen.first(), Some(&(stage, 0, None)));
        assert_eq!(seen.last(), Some(&(stage, size, Some(size))));
        assert!(seen.iter().all(|e| e.0 == stage && e.1 <= size));
        assert!(seen.windows(2).all(|w| w[0].1 <= w[1].1));
    }
    let calls = server.lock().unwrap();
    assert_eq!(calls.len(), 3);
    for (request, file) in calls.iter().zip([EPISODES_FILE, BASICS, RATINGS_FILE]) {
        assert_eq!(request.method, "GET");
        assert_eq!(request.target, format!("/{file}"));
        assert!(request.authorization.is_empty() && request.body.is_empty());
    }
}

#[test]
fn cancelling_after_the_header_stops_a_metered_stream() {
    let (base, _server) = serve_bytes(vec![("GET", RATINGS_FILE, 200, gzipped(RATINGS))]);
    let cancel = AtomicBool::new(false);
    let result = download_with_progress(
        &client(true).unwrap(),
        &base,
        RATINGS_FILE,
        &cancel,
        Some(&|_| {}),
        |reader| {
            let mut text = String::new();
            reader.read_line(&mut text)?;
            assert!(text.starts_with("tconst"));
            cancel.store(true, Ordering::Relaxed);
            reader.read_to_string(&mut text)
        },
    );
    assert!(result.unwrap_err().contains("cancel"));
}

// These are synthetic records. The series deliberately shares a title and
// release year with the existing film fixture, but has its own two episodes.
pub(super) const TV_SHOW: &str =
    "tt9800024100\ttvSeries\tFirst Light\tFirst Light\t0\t2024\t\\N\t42\tDrama\n";
const TV_TITLES: &str = "tt9800024101\ttvEpisode\tThe Second Bridge\tThe Second Bridge\t0\t2024\t\\N\t44\tDrama\n\
     tt9800024102\ttvEpisode\tLinseed and Salt\tLinseed and Salt\t0\t2024\t\\N\t39\tDrama\n";
const TV_LISTINGS: &str = "tt9800024101\ttt9800024100\t1\t1\n\
     tt9800024102\ttt9800024100\t1\t2\n";

impl SearchFixture {
    fn with_tv(shows: &str, listings: &str) -> Self {
        let fixture = Self::new();
        let header = std::str::from_utf8(HEADER).unwrap();
        let basics = format!("{header}\n{MISSING_ROWS}{SEARCH_FILM}{TV_TITLES}{shows}");
        let scores = format!(
            "{RATINGS}tt9800015101\t7.8\t123\n\
             tt9800024100\t8.4\t110\n\
             tt9800024101\t7.3\t80\n\
             tt9800024102\t8.9\t75\n"
        );
        for (name, text) in [
            (BASICS, basics),
            (EPISODES_FILE, format!("{EPISODES}{listings}")),
            (RATINGS_FILE, scores),
        ] {
            std::fs::write(fixture.0.join(name), gzipped(&text)).unwrap();
        }
        fixture
    }
}

fn unmatched_tv(number: u32, year: Option<&str>) -> AxonCatalogRecord {
    use crate::Core::omdb::{FileFacts, unmatched_record};
    let parsed = crate::Core::parser::ParsedMediaFilename {
        title: "First Light".into(),
        year: year.map(str::to_owned),
        season: Some(1),
        episode: Some(number),
        episode_title: None,
    };
    let path = format!("/lib/First Light/First Light S01E{number:02}.mkv");
    let facts = FileFacts::new(
        std::path::Path::new(&path),
        FileFingerprint {
            size_bytes: 1_000_000 + u64::from(number),
            ..Default::default()
        },
    );
    unmatched_record(&parsed, facts, NOW - DAY)
}

#[test]
fn unmatched_tv_follows_the_same_episode_with_or_without_leading_zeroes() {
    use crate::Core::omdb::{FileFacts, unmatched_record};
    use crate::Core::parser::parse_video_path;
    use std::path::Path;

    let fixture = SearchFixture::with_tv(TV_SHOW, &TV_LISTINGS.replace("\t1\t1\n", "\t2\t5\n"));
    let root = Path::new("/tv");
    // Each spelling is tested on its own so duplicate files cannot supply evidence.
    for season in ["2", "02"] {
        for episode in ["5", "05"] {
            for code in [
                format!("S{season}E{episode}"),
                format!("s{season}e{episode}"),
                format!("{season}x{episode}"),
                format!("{season}X{episode}"),
            ] {
                let path = root
                    .join("First Light (2024)")
                    .join(format!("First.Light.{code}.The.Second.Bridge.1080p.mkv"));
                let parsed = parse_video_path(&path, Some(root));
                assert_eq!(parsed.title, "First Light", "{code}");
                assert_eq!(
                    (parsed.season, parsed.episode),
                    (Some(2), Some(5)),
                    "{code}"
                );
                assert_eq!(
                    parsed.episode_title.as_deref(),
                    Some("The Second Bridge"),
                    "{code}"
                );
                let facts = FileFacts::new(&path, FileFingerprint::default());
                let row = unmatched_record(&parsed, facts, NOW - DAY);
                let library = catalog(vec![("test", row)]);
                let found = fixture.run(&library, SearchScope::Unmatched);
                assert!(found.movies.is_empty(), "{code}");
                assert_eq!(found.television.len(), 1, "{code}");
                let saved = found.television[0].accepted(&library, NOW).unwrap();
                assert_eq!(saved.episode_numbers(), Some((Some(2), 5)), "{code}");
                assert_eq!(saved.series_imdb_id(), "tt9800024100", "{code}");
                assert_eq!(saved.title_imdb_id(), "tt9800024101", "{code}");
                assert_eq!(saved.details().imdb_rating, "7.3", "{code}");
                assert_eq!(saved.series_imdb_rating(), "8.4", "{code}");
            }
        }
    }
}

#[test]
fn unmatched_tv_only_reviews_each_episode_and_preserves_file_history() {
    let fixture = SearchFixture::with_tv(TV_SHOW, TV_LISTINGS);
    let mut first = unmatched_tv(1, Some("2024"));
    first.set_watched(true);
    first.set_added_unix_secs(100);
    first.set_shelf_genre("Mystery".into());
    let second = unmatched_tv(2, Some("2024"));
    let mut library = catalog(vec![("one", first.clone()), ("two", second.clone())]);
    let found = fixture.run(&library, SearchScope::Unmatched);
    assert!(found.movies.is_empty());
    assert_eq!(found.television.len(), 2);
    assert!(apply_missing(&mut library, &found.episodes).is_empty());
    let pick = found.television.iter().find(|s| s.key == "one").unwrap();
    assert_eq!(pick.page(), omdb::imdb_title_url("tt9800024101"));
    let selected = pick.accepted(&library, NOW).unwrap();
    assert_eq!(library.entries["one"], first);
    assert!(selected.is_manual_match() && selected.has_match() && selected.is_watched());
    assert_eq!(selected.episode_numbers(), Some((Some(1), 1)));
    assert_eq!(selected.series_imdb_id(), "tt9800024100");
    assert_eq!(selected.title_imdb_id(), "tt9800024101");
    assert_eq!(selected.series_imdb_rating(), "8.4");
    assert_eq!(selected.details().imdb_rating, "7.3");
    assert_eq!(selected.shelf_genre(), first.shelf_genre());
    assert_eq!(selected.added_unix_secs(), first.added_unix_secs());
    assert_eq!(selected.fingerprint(), first.fingerprint());
    assert_eq!(selected.file_path(), first.file_path());
    library.entries.insert(pick.key.clone(), selected);
    assert_eq!(library.entries["two"], second);
    assert!(pick.accepted(&library, NOW).is_none());
    let again = fixture.run(&library, SearchScope::Unmatched);
    assert_eq!(again.television.len(), 1);
    assert_eq!(again.television[0].key, "two");
    let other = again.television[0].accepted(&library, NOW).unwrap();
    assert_eq!(other.title_imdb_id(), "tt9800024102");
    assert_eq!(other.details().imdb_rating, "8.9");
}

#[test]
fn same_name_and_year_do_not_mix_tv_movies_or_automatic_episode_ratings() {
    let fixture = SearchFixture::with_tv(TV_SHOW, TV_LISTINGS);
    let mut library = search_library();
    let before = unmatched_tv(1, Some("2024"));
    library.entries.insert("new".into(), before.clone());
    for scope in [SearchScope::Unmatched, SearchScope::Both] {
        let mut preview = library.clone();
        let result = fixture.run(&preview, scope);
        assert_eq!(result.movies.len(), 1);
        assert_eq!(result.television.len(), 1);
        assert_eq!(result.movies[0].key, "film");
        assert_eq!(result.television[0].key, "new");
        let changed = apply_missing(&mut preview, &result.episodes);
        if scope == SearchScope::Both {
            assert_eq!(changed, ["episode"]);
            assert_eq!(preview.entries["episode"].details().imdb_rating, "7.1");
        } else {
            assert!(changed.is_empty());
        }
        let movie = result.movies[0].accepted(&preview, NOW).unwrap();
        let tv = result.television[0].accepted(&preview, NOW).unwrap();
        assert_eq!(movie.title_imdb_id(), "tt9800015101");
        assert_eq!(movie.details().imdb_rating, "7.8");
        assert_eq!(tv.title_imdb_id(), "tt9800024101");
        assert_eq!(tv.series_imdb_id(), "tt9800024100");
        assert_eq!(preview.entries["new"], before);
        assert!(!preview.entries["film"].has_match());
    }
    let only = fixture.run(&library, SearchScope::Episodes);
    assert!(only.movies.is_empty() && only.television.is_empty());
    assert_eq!(apply_missing(&mut library, &only.episodes), ["episode"]);
    assert_eq!(library.entries["new"], before);
}

#[test]
fn large_request_batches_keep_film_series_and_episode_targets_independent() {
    let fixture = SearchFixture::with_tv(TV_SHOW, TV_LISTINGS);
    let mut library = search_library();
    library
        .entries
        .insert("new".into(), unmatched_tv(1, Some("2024")));
    // Put the unrated episode in the first batch, with the identically
    // named film and series in the next. Already-rated entries stay untouched.
    let filler = movie("tt0000042", "6.5", NOW);
    for i in 0..crate::Core::parallel::ROW_BATCH {
        library.entries.insert(format!("extra/{i}"), filler.clone());
    }
    let results = fixture.run(&library, SearchScope::Both);
    assert_eq!(results.movies.len(), 1);
    assert_eq!(results.television.len(), 1);
    assert_eq!(results.movies[0].key, "film");
    assert_eq!(results.television[0].key, "new");
    assert_eq!(apply_missing(&mut library, &results.episodes), ["episode"]);
    assert_eq!(library.entries["episode"].title_imdb_id(), "tt50370577");
    assert_eq!(library.entries["extra/0"], filler);
}

#[test]
fn tv_year_disambiguates_remakes_and_a_tie_never_uses_file_order() {
    let other = TV_SHOW.replace("tt9800024100", "tt9800024200");
    let listings = format!("{TV_LISTINGS}tt9800024201\ttt9800024200\t1\t1\n");
    for year in ["2016", "2024"] {
        let remake = format!(
            "{}tt9800024201\ttvEpisode\tShoreline\tShoreline\t0\t{year}\t\\N\t43\tDrama\n",
            other.replace("2024", year)
        );
        for shows in [format!("{TV_SHOW}{remake}"), format!("{remake}{TV_SHOW}")] {
            let fixture = SearchFixture::with_tv(&shows, &listings);
            for local_year in [None, Some("2021"), Some("2024")] {
                let library = catalog(vec![("test", unmatched_tv(1, local_year))]);
                for scope in [SearchScope::Unmatched, SearchScope::Both] {
                    let result = fixture.run(&library, scope);
                    if local_year == Some("2021") {
                        assert!(result.television.is_empty());
                        continue;
                    }
                    let tied = local_year.is_none() || year == "2024";
                    let mut stale = library.clone();
                    stale
                        .entries
                        .get_mut("test")
                        .unwrap()
                        .set_manual_match(true);
                    let ids: Vec<_> = result
                        .television
                        .iter()
                        .map(|option| {
                            assert_eq!(option.is_alternative(), tied);
                            assert!(option.accepted(&stale, NOW).is_none());
                            let row = option.accepted(&library, NOW).unwrap();
                            (
                                row.series_imdb_id().to_owned(),
                                row.title_imdb_id().to_owned(),
                            )
                        })
                        .collect();
                    let mut expected = vec![("tt9800024100".to_owned(), "tt9800024101".to_owned())];
                    if tied {
                        expected.push(("tt9800024200".to_owned(), "tt9800024201".to_owned()));
                    }
                    assert_eq!(ids, expected, "{year}, {local_year:?}");
                    assert!(!library.entries["test"].has_match());
                }
            }
        }
    }

    let library = catalog(vec![("test", unmatched_tv(1, None))]);
    let shows = format!("{TV_SHOW}{other}");
    // An unlisted episode never becomes an option. A remaining option
    // for a non-unique series still needs an explicit review decision.
    let partial = SearchFixture::with_tv(&shows, TV_LISTINGS);
    let found = partial.run(&library, SearchScope::Unmatched);
    assert_eq!(found.television.len(), 1);
    assert!(found.television[0].is_alternative());
    // One episode ID claimed by two series cannot identify either.
    let reused = listings.replace("tt9800024201", "tt9800024101");
    let conflict = SearchFixture::with_tv(&shows, &reused);
    assert!(
        conflict
            .run(&library, SearchScope::Unmatched)
            .television
            .is_empty()
    );
    // Conflicting metadata for one production is never a second choice.
    let inconsistent = format!("{TV_SHOW}{}", TV_SHOW.replace("Drama", "Comedy"));
    let conflict = SearchFixture::with_tv(&inconsistent, TV_LISTINGS);
    assert!(
        conflict
            .run(&library, SearchScope::Unmatched)
            .television
            .is_empty()
    );
}

#[test]
fn mini_series_without_an_episode_score_never_borrows_the_series_rating() {
    let fixture = SearchFixture::with_tv(&TV_SHOW.replace("tvSeries", "tvMiniSeries"), TV_LISTINGS);
    let scores = format!("{RATINGS}tt9800024100\t8.4\t110\n");
    std::fs::write(fixture.0.join(RATINGS_FILE), gzipped(&scores)).unwrap();
    let library = catalog(vec![("new", unmatched_tv(1, Some("2024")))]);
    let found = fixture.run(&library, SearchScope::Unmatched);
    assert_eq!(found.television.len(), 1);
    let ep = found.television[0].accepted(&library, NOW).unwrap();
    assert_eq!(ep.series_imdb_rating(), "8.4");
    assert!(ep.details().imdb_rating.is_empty());
}

#[test]
fn a_series_name_alone_or_a_different_shows_listing_cannot_match_a_file() {
    let library = catalog(vec![("new", unmatched_tv(1, Some("2024")))]);
    let tie = format!("{TV_LISTINGS}tt9800024199\ttt9800024100\t1\t1\n");
    for (shows, listings) in [
        ("", TV_LISTINGS),
        (TV_SHOW, ""),
        (TV_SHOW, "tt9800024101\ttt9800024900\t1\t1\n"),
        (TV_SHOW, "tt9800024101\ttt9800024100\t2\t1\n"),
        (TV_SHOW, tie.as_str()),
    ] {
        let fixture = SearchFixture::with_tv(shows, listings);
        let result = fixture.run(&library, SearchScope::Unmatched);
        assert!(result.television.is_empty());
        assert!(result.movies.is_empty());
    }
}

#[test]
fn matched_reserved_and_changed_tv_files_cannot_receive_an_old_approval() {
    let fixture = SearchFixture::with_tv(TV_SHOW, TV_LISTINGS);
    let mut library = catalog(vec![("new", unmatched_tv(1, None))]);
    let found = fixture.run(&library, SearchScope::Unmatched);
    assert_eq!(found.television.len(), 1);
    let pick = &found.television[0];
    for field in ["manual", "series", "episode", "native", "watched"] {
        let mut updated = unmatched_tv(1, None);
        if let AxonCatalogRecord::TvSeriesEpisode {
            manual_match,
            series_imdb_id,
            episode_imdb_id,
            series_tvdb_id,
            watched,
            ..
        } = &mut updated
        {
            match field {
                "manual" => *manual_match = true,
                "series" => *series_imdb_id = "tt9800024200".into(),
                "episode" => *episode_imdb_id = "tt9800024201".into(),
                "native" => *series_tvdb_id = "825".into(),
                _ => *watched = true,
            }
        }
        library.entries.insert("new".into(), updated);
        assert!(pick.accepted(&library, NOW).is_none(), "{field}");
        if field != "watched" {
            assert!(
                fixture
                    .run(&library, SearchScope::Unmatched)
                    .television
                    .is_empty(),
                "{field}"
            );
        }
    }
    library.entries.clear();
    assert!(pick.accepted(&library, NOW).is_none());
}

#[test]
fn tv_checks_a_supplied_episode_name_and_accepts_an_original_series_title() {
    let alias = TV_SHOW.replace(
        "\tFirst Light\tFirst Light\t",
        "\tMorning Sky\tFirst Light\t",
    );
    let fixture = SearchFixture::with_tv(&alias, TV_LISTINGS);
    for (name, agrees) in [
        ("The Second Bridge", true),
        ("Linseed and Salt", false),
        ("Episode 1", true),
    ] {
        let mut row = unmatched_tv(1, Some("2024"));
        if let AxonCatalogRecord::TvSeriesEpisode { episode_name, .. } = &mut row {
            *episode_name = name.into();
        }
        let library = catalog(vec![("file", row)]);
        let found = fixture.run(&library, SearchScope::Unmatched);
        assert_eq!(found.television.len(), usize::from(agrees));
        if agrees {
            let proposed = &found.television[0];
            assert!(
                proposed
                    .title()
                    .contains("Morning Sky (2024) · S01E01 · The Second Bridge")
            );
            assert!(proposed.detail().contains("Episode 7.3   ·   Series 8.4"));
        }
    }
}

#[test]
fn unmatched_tv_number_fallback_requires_a_literal_placeholder_for_this_episode() {
    let fixture = SearchFixture::with_tv(TV_SHOW, TV_LISTINGS);
    for (name, allowed) in [
        ("", true),
        ("Episode", true),
        ("Episode 01", true),
        ("episode #01.01", true),
        ("Episode 99", false),
        ("Episode #2.1", false),
        ("Episode #1.2", false),
        ("The Episode", false),
        ("An Episode", false),
        ("Episode (1)", false),
    ] {
        let library = catalog(vec![("first", named_file(1, name, Some("2024")))]);
        for scope in [SearchScope::Unmatched, SearchScope::Both] {
            let found = fixture.run(&library, scope);
            assert_eq!(found.television.len(), usize::from(allowed), "{name:?}");
            assert_eq!(found.ratings.is_some(), allowed, "{name:?}");
            if let Some(pick) = found.television.first() {
                assert!(!pick.reason().contains("and title"));
                assert_eq!(
                    pick.accepted(&library, NOW).unwrap().title_imdb_id(),
                    "tt9800024101"
                );
            }
        }
    }
}

#[test]
fn unmatched_absolute_number_cannot_silently_acquire_a_season_from_its_label() {
    let fixture = SearchFixture::with_tv(TV_SHOW, TV_LISTINGS);
    for (name, allowed) in [
        ("Episode #02", true),
        ("Episode #1.2", false),
        ("Episode 1", false),
    ] {
        let mut row = named_file(2, name, Some("2024"));
        if let AxonCatalogRecord::TvSeriesEpisode { season_number, .. } = &mut row {
            *season_number = None;
        }
        let library = catalog(vec![("second", row)]);
        let found = fixture.run(&library, SearchScope::Unmatched);
        assert_eq!(found.television.len(), usize::from(allowed), "{name:?}");
        if let Some(pick) = found.television.first() {
            let saved = pick.accepted(&library, NOW).unwrap();
            assert_eq!(saved.episode_numbers(), Some((None, 2)));
            assert_eq!(saved.title_imdb_id(), "tt9800024102");
        }
    }
}

#[test]
fn conflicting_saved_episode_positions_block_only_the_affected_tv_proposal() {
    let fixture = SearchFixture::with_tv(TV_SHOW, TV_LISTINGS);
    let mut known = unmatched_tv(3, Some("2024"));
    if let AxonCatalogRecord::TvSeriesEpisode {
        series_imdb_id,
        episode_imdb_id,
        ..
    } = &mut known
    {
        *series_imdb_id = "tt9800024100".into();
        *episode_imdb_id = "tt9800024101".into();
    }
    let library = catalog(vec![
        ("known", known),
        ("first", unmatched_tv(1, Some("2024"))),
        ("second", unmatched_tv(2, Some("2024"))),
    ]);
    let found = fixture.run(&library, SearchScope::Unmatched);
    assert_eq!(found.television.len(), 1);
    assert_eq!(found.television[0].key, "second");
}

#[test]
fn bracketed_series_year_and_undated_productions_do_not_obscure_an_exact_match() {
    let undated = TV_SHOW
        .replace("tt9800024100", "tt9800024300")
        .replace("2024", r"\N");
    let fixture = SearchFixture::with_tv(&format!("{undated}{TV_SHOW}"), TV_LISTINGS);
    for (label, year, expected) in [
        ("First Light (2024)", Some("2024"), true),
        ("First Light [2024]", None, true),
        ("First Light (2024)", Some("2023"), false),
        ("First Light", None, false),
        ("First Light", Some("2024"), true),
        ("First Light 2024", Some("2024"), false),
    ] {
        let mut row = unmatched_tv(1, year);
        if let AxonCatalogRecord::TvSeriesEpisode { show_name, .. } = &mut row {
            *show_name = label.into();
        }
        let library = catalog(vec![("new", row)]);
        let found = fixture.run(&library, SearchScope::Unmatched);
        assert_eq!(
            found.television.len(),
            usize::from(expected),
            "{label} / {year:?}"
        );
    }
}

#[test]
fn adjacent_release_year_requires_a_unique_series_and_corroborating_episode_title() {
    let mut row = unmatched_tv(1, Some("2023"));
    let other = TV_SHOW
        .replace("tt9800024100", "tt9800024200")
        .replace("2024", "2022");
    let fixture = SearchFixture::with_tv(TV_SHOW, TV_LISTINGS);
    assert!(
        fixture
            .run(&catalog(vec![("new", row.clone())]), SearchScope::Unmatched)
            .television
            .is_empty()
    );
    if let AxonCatalogRecord::TvSeriesEpisode { episode_name, .. } = &mut row {
        *episode_name = "The Second Bridge".into();
    }
    let library = catalog(vec![("new", row)]);
    let found = fixture.run(&library, SearchScope::Unmatched);
    assert_eq!(found.television.len(), 1);
    assert!(found.television[0].reason().contains("Check year"));
    for extra in [
        other,
        TV_SHOW
            .replace("tt9800024100", "tt9800024200")
            .replace("2024", "2023"),
    ] {
        let tie = SearchFixture::with_tv(&format!("{TV_SHOW}{extra}"), TV_LISTINGS);
        assert!(
            tie.run(&library, SearchScope::Unmatched)
                .television
                .is_empty()
        );
    }
}

#[test]
fn placeholder_episode_title_keeps_the_library_name_without_claiming_title_evidence() {
    let fixture = SearchFixture::with_tv(TV_SHOW, TV_LISTINGS);
    let header = std::str::from_utf8(HEADER).unwrap();
    let data = format!(
        "{header}\n{TV_SHOW}{}",
        TV_TITLES.replace("The Second Bridge", "Episode #1.1")
    );
    std::fs::write(fixture.0.join(BASICS), gzipped(&data)).unwrap();
    let mut row = unmatched_tv(1, Some("2024"));
    if let AxonCatalogRecord::TvSeriesEpisode { episode_name, .. } = &mut row {
        *episode_name = "The Second Bridge".into();
    }
    let library = catalog(vec![("new", row)]);
    let found = fixture.run(&library, SearchScope::Unmatched);
    let pick = &found.television[0];
    assert!(pick.title().contains("The Second Bridge"));
    assert!(!pick.reason().contains("and title"));
}

#[test]
fn generic_episode_cannot_claim_another_listed_title_even_without_its_local_file() {
    let fixture = SearchFixture::with_tv(TV_SHOW, TV_LISTINGS);
    let titles = TV_TITLES
        .replace("Linseed and Salt", "Episode #1.2")
        .replace(
            "The Second Bridge\tThe Second Bridge",
            "New Paper\tDie Straße",
        );
    let data = format!(
        "{}\n{TV_SHOW}{titles}",
        std::str::from_utf8(HEADER).unwrap()
    );
    std::fs::write(fixture.0.join(BASICS), gzipped(&data)).unwrap();
    for (name, allowed) in [
        ("New Paper", false),
        ("DIE STRASSE", false),
        ("Unknown City", true),
    ] {
        for year in [None, Some("2024")] {
            let library = catalog(vec![("second", named_file(2, name, year))]);
            for scope in [SearchScope::Unmatched, SearchScope::Both] {
                let found = fixture.run(&library, scope);
                assert_eq!(
                    found.television.len(),
                    usize::from(allowed),
                    "{name}, {year:?}"
                );
                assert_eq!(found.ratings.is_some(), allowed);
            }
        }
    }
    // A title from a different season cannot veto a season-specific file.
    // For an absolute episode number it is part of the same numbering order.
    let listings = TV_LISTINGS.replace("\t1\t2\n", "\t2\t1\n");
    let titles = data.replace("Episode #1.2", "Episode #2.1");
    std::fs::write(fixture.0.join(BASICS), gzipped(&titles)).unwrap();
    std::fs::write(
        fixture.0.join(EPISODES_FILE),
        gzipped(&format!("{EPISODES}{listings}")),
    )
    .unwrap();
    for (season, number, allowed) in [(Some(2), 1, true), (None, 2, false)] {
        let mut row = named_file(number, "New Paper", Some("2024"));
        let AxonCatalogRecord::TvSeriesEpisode { season_number, .. } = &mut row else {
            unreachable!()
        };
        *season_number = season;
        let library = catalog(vec![("second", row)]);
        let found = fixture.run(&library, SearchScope::Unmatched);
        assert_eq!(found.television.len(), usize::from(allowed), "{season:?}");
    }
}

#[test]
fn generic_imdb_titles_must_agree_with_the_listing_even_for_absolute_files() {
    let listings = TV_LISTINGS.replace("\t1\t2\n", "\t2\t1\n");
    let fixture = SearchFixture::with_tv(TV_SHOW, &listings);
    let mut absolute = unmatched_tv(2, Some("2024"));
    let AxonCatalogRecord::TvSeriesEpisode { season_number, .. } = &mut absolute else {
        unreachable!()
    };
    *season_number = None;
    let library = catalog(vec![("second", absolute)]);
    for (primary, original, allowed) in [
        ("Episode #2.1", "Episode 1", true),
        ("Episode #1.2", "Episode 1", false),
        ("Episode #2.1", "Episode 2", false),
        ("Episode #2.1", r"\N", true),
    ] {
        let titles = TV_TITLES.replace(
            "Linseed and Salt\tLinseed and Salt",
            &format!("{primary}\t{original}"),
        );
        let data = format!(
            "{}\n{TV_SHOW}{titles}",
            std::str::from_utf8(HEADER).unwrap()
        );
        std::fs::write(fixture.0.join(BASICS), gzipped(&data)).unwrap();
        let found = fixture.run(&library, SearchScope::Unmatched);
        assert_eq!(
            found.television.len(),
            usize::from(allowed),
            "{primary} / {original}"
        );
        if let Some(pick) = found.television.first() {
            let row = pick.accepted(&library, NOW).unwrap();
            assert_eq!(row.episode_numbers(), Some((None, 2)));
            assert_eq!(row.title_imdb_id(), "tt9800024102");
        }
    }
}

#[test]
fn a_named_alias_cannot_override_a_conflicting_episode_number_in_the_other_title() {
    let listings = TV_LISTINGS.replace("\t1\t2\n", "\t2\t1\n");
    let fixture = SearchFixture::with_tv(TV_SHOW, &listings);
    let mut row = named_file(2, "Linseed and Salt", Some("2024"));
    if let AxonCatalogRecord::TvSeriesEpisode { season_number, .. } = &mut row {
        *season_number = None;
    }
    for (primary, original, allowed) in [
        ("Linseed and Salt", "Episode #02.01", true),
        ("Episode 1", "Linseed and Salt", true),
        ("Linseed and Salt", "Episode #1.2", false),
        ("Episode 2", "Linseed and Salt", false),
        ("Episode #3.1", "Linseed and Salt", false),
    ] {
        let titles = TV_TITLES.replace(
            "Linseed and Salt\tLinseed and Salt",
            &format!("{primary}\t{original}"),
        );
        let data = format!(
            "{}\n{TV_SHOW}{titles}",
            std::str::from_utf8(HEADER).unwrap()
        );
        std::fs::write(fixture.0.join(BASICS), gzipped(&data)).unwrap();
        let mut library = catalog(vec![("two", row.clone())]);
        let review = fixture.run(&library, SearchScope::Unmatched);
        assert_eq!(
            review.television.len(),
            usize::from(allowed),
            "{primary} / {original}"
        );
        if let AxonCatalogRecord::TvSeriesEpisode { series_imdb_id, .. } =
            library.entries.get_mut("two").unwrap()
        {
            *series_imdb_id = "tt9800024100".into();
        }
        let found = fixture.run(&library, SearchScope::Both);
        assert_eq!(
            apply_missing(&mut library, &found.episodes).len(),
            usize::from(allowed)
        );
        assert_eq!(
            rating_id(&library.entries["two"]),
            if allowed { "tt9800024102" } else { "" }
        );
    }
}

// Neither the algorithm nor this fixture relies on any real series identifiers.
fn named_file(number: u32, name: &str, year: Option<&str>) -> AxonCatalogRecord {
    let mut row = unmatched_tv(number, year);
    if let AxonCatalogRecord::TvSeriesEpisode { episode_name, .. } = &mut row {
        *episode_name = name.into();
    }
    row
}
fn spelling_fixture(extra: &str, competing: bool) -> SearchFixture {
    spelling_fixture_for(TV_SHOW, extra, competing)
}
pub(super) fn spelling_fixture_for(show: &str, extra: &str, competing: bool) -> SearchFixture {
    let mut list = format!("{TV_LISTINGS}tt9800024103\ttt9800024100\t1\t3\n");
    if competing {
        list.push_str("tt9800024104\ttt9800024100\t1\t4\n");
    }
    let fixture = SearchFixture::with_tv(show, &list);
    let data = format!(
        "{}\n{show}{TV_TITLES}tt9800024103\ttvEpisode\tHarbour\tHarbour\t0\t2024\t\\N\t42\tDrama\n{extra}",
        std::str::from_utf8(HEADER).unwrap()
    );
    std::fs::write(fixture.0.join(BASICS), gzipped(&data)).unwrap();
    fixture
}
pub(super) fn spelling_library() -> AxonDirectoryCatalog {
    catalog(vec![
        ("one", named_file(1, "The Second Bridge", Some("2024"))),
        ("two", named_file(2, "Linseed and Salt", Some("2024"))),
        ("three", named_file(3, "Harbor", Some("2024"))),
    ])
}
#[test]
fn a_conflicting_number_cannot_corroborate_another_episodes_spelling() {
    let fixture = spelling_fixture("", false);
    let titles = TV_TITLES.replace(
        "The Second Bridge\tThe Second Bridge",
        "The Second Bridge\tEpisode #1.2",
    );
    let data = format!(
        "{}\n{TV_SHOW}{titles}tt9800024103\ttvEpisode\tHarbour\tHarbour\t0\t2024\t\\N\t42\tDrama\n",
        std::str::from_utf8(HEADER).unwrap()
    );
    std::fs::write(fixture.0.join(BASICS), gzipped(&data)).unwrap();
    let found = fixture.run(&spelling_library(), SearchScope::Both);
    assert_eq!(found.television.len(), 1);
    assert_eq!(found.television[0].key, "two");
}

#[test]
fn a_partial_approval_keeps_spelling_evidence_when_imdb_uses_another_series_name() {
    let alias = TV_SHOW.replace(
        "\tFirst Light\tFirst Light\t",
        "\tMorning Sky\tFirst Light\t",
    );
    let fixture = spelling_fixture_for(&alias, "", false);
    let mut library = spelling_library();
    let pending = library.entries["three"].clone();
    let first = fixture.run(&library, SearchScope::Unmatched);
    assert_eq!(first.television.len(), 3);
    for pick in first.television.iter().filter(|pick| pick.key != "three") {
        let saved = pick.accepted(&library, NOW).unwrap();
        assert!(
            matches!(&saved, AxonCatalogRecord::TvSeriesEpisode { show_name, .. } if show_name == "Morning Sky")
        );
        library.entries.insert(pick.key.clone(), saved);
    }
    assert_eq!(library.entries["three"], pending);
    for scope in [SearchScope::Unmatched, SearchScope::Both] {
        let found = fixture.run(&library, scope);
        assert_eq!(found.television.len(), 1);
        let last = &found.television[0];
        assert_eq!(last.key, "three");
        assert!(last.reason().contains("Check spelling"));
        assert_eq!(
            last.accepted(&library, NOW + 1).unwrap().title_imdb_id(),
            "tt9800024103"
        );
    }
    for field in ["series", "episode", "year", "title"] {
        let mut changed = library.clone();
        let AxonCatalogRecord::TvSeriesEpisode {
            series_imdb_id,
            series_imdb_url,
            episode_imdb_id,
            episode_imdb_url,
            year_display,
            show_name,
            ..
        } = changed.entries.get_mut("one").unwrap()
        else {
            unreachable!()
        };
        match field {
            "series" => {
                *series_imdb_id = "tt9800024300".into();
                series_imdb_url.clear();
            }
            "episode" => {
                *episode_imdb_id = "tt9800024301".into();
                episode_imdb_url.clear();
            }
            "year" => *year_display = "1996".into(),
            _ => *show_name = "Another Series".into(),
        }
        assert!(
            fixture
                .run(&changed, SearchScope::Unmatched)
                .television
                .is_empty(),
            "{field}"
        );
    }
}

#[test]
fn translated_series_keep_approved_evidence_across_case_and_unicode_changes() {
    let alias = TV_SHOW.replace(
        "\tFirst Light\tFirst Light\t",
        "\tCafé du Matin\tFirst Light\t",
    );
    let fixture = spelling_fixture_for(&alias, "", false);
    let mut saved = spelling_library();
    let found = fixture.run(&saved, SearchScope::Unmatched);
    for pick in found.television.iter().filter(|s| s.key != "three") {
        let row = pick.accepted(&saved, NOW).unwrap();
        saved.entries.insert(pick.key.clone(), row);
    }
    for (title, allowed) in [
        ("CAFÉ DU MATIN", true),
        ("Café du Matin (2024)", true),
        ("CAFÉ DU MATIN [2024]", true),
        ("Café du Matin (2023)", false),
        ("Café-du-Matin [2024]", false),
        ("Cafe\u{301} du Matin", true),
        ("Café-du-Matin", false),
        ("Cafe du Matin", false),
    ] {
        let mut library = saved.clone();
        if let AxonCatalogRecord::TvSeriesEpisode { show_name, .. } =
            library.entries.get_mut("one").unwrap()
        {
            *show_name = title.into();
        }
        let found = fixture.run(&library, SearchScope::Unmatched);
        assert_eq!(found.television.len(), usize::from(allowed), "{title}");
        if let Some(pick) = found.television.first() {
            assert_eq!(pick.key, "three");
            assert_eq!(
                pick.accepted(&library, NOW).unwrap().title_imdb_id(),
                "tt9800024103"
            );
        }
    }
}

#[test]
fn approved_episodes_still_count_when_their_series_title_becomes_the_original_title() {
    let previous = TV_SHOW.replace(
        "\tFirst Light\tFirst Light\t",
        "\tMorning Sky\tFirst Light\t",
    );
    let first = spelling_fixture_for(&previous, "", false);
    let mut saved = spelling_library();
    let found = first.run(&saved, SearchScope::Unmatched);
    for pick in found.television.iter().filter(|s| s.key != "three") {
        let row = pick.accepted(&saved, NOW).unwrap();
        saved.entries.insert(pick.key.clone(), row);
    }
    assert_eq!(saved.entries["one"].series_imdb_id(), "tt9800024100");
    for (original, allowed) in [
        ("Morning Sky", true),
        ("MORNING SKY", true),
        ("Morning-Sky", false),
        ("Another Show", false),
        (r"\N", false),
    ] {
        let next = TV_SHOW.replace(
            "\tFirst Light\tFirst Light\t",
            &format!("\tFirst Light\t{original}\t"),
        );
        let fixture = spelling_fixture_for(&next, "", false);
        for scope in [SearchScope::Unmatched, SearchScope::Both] {
            let found = fixture.run(&saved, scope);
            assert_eq!(found.television.len(), usize::from(allowed), "{original}");
            if let Some(pick) = found.television.first() {
                assert_eq!(pick.key, "three");
                assert!(pick.reason().contains("Check spelling"));
                let row = pick.accepted(&saved, NOW + 1).unwrap();
                assert_eq!(row.series_imdb_id(), "tt9800024100");
                assert_eq!(row.title_imdb_id(), "tt9800024103");
            }
        }
    }
}

#[test]
fn spelling_review_needs_two_independent_titles_and_rechecks_the_supporting_files() {
    let fixture = spelling_fixture("", false);
    let mut library = spelling_library();
    let saved = library.clone();
    let found = fixture.run(&library, SearchScope::Unmatched);
    assert_eq!(library, saved);
    assert_eq!(found.television.len(), 3);
    let pick = found.television.iter().find(|s| s.key == "three").unwrap();
    assert!(pick.reason().contains("Check spelling"));
    assert!(pick.title().ends_with("Harbour"));
    assert_eq!(pick.files().count(), 3);
    assert_eq!(
        pick.accepted(&library, NOW).unwrap().title_imdb_id(),
        "tt9800024103"
    );
    library.entries.remove("one");
    assert!(pick.accepted(&library, NOW).is_none());
    assert_eq!(
        fixture
            .run(&library, SearchScope::Unmatched)
            .television
            .len(),
        1
    );
    library
        .entries
        .insert("duplicate".into(), saved.entries["two"].clone());
    assert!(
        !fixture
            .run(&library, SearchScope::Unmatched)
            .television
            .iter()
            .any(|p| p.key == "three")
    );
    // A later review can use the two exact matches after they were approved.
    library = saved;
    for p in found.television.iter().filter(|p| p.key != "three") {
        let row = p.accepted(&library, NOW).unwrap();
        library.entries.insert(p.key.clone(), row);
    }
    let next = fixture.run(&library, SearchScope::Unmatched);
    assert_eq!(next.television.len(), 1);
    assert_eq!(next.television[0].key, "three");
    let mut changed = library.entries["two"].clone();
    if let AxonCatalogRecord::TvSeriesEpisode {
        episode_imdb_id, ..
    } = &mut changed
    {
        *episode_imdb_id = "tt9800024105".into();
    }
    library.entries.insert("two".into(), changed);
    assert!(next.television[0].accepted(&library, NOW).is_none());
    assert!(
        fixture
            .run(&library, SearchScope::Unmatched)
            .television
            .is_empty()
    );
}

#[test]
fn a_combined_omdb_score_keeps_its_own_review_alive_but_never_masks_an_unrelated_edit() {
    let fixture = spelling_fixture("", false);
    let mut library = spelling_library();
    let previous = fixture.run(&library, SearchScope::Unmatched);
    for pick in previous.television.iter().filter(|s| s.key != "three") {
        let mut row = pick.accepted(&library, NOW - DAY).unwrap();
        row.set_title_imdb_rating("");
        library.entries.insert(pick.key.clone(), row);
    }
    // One witness has a daily score. The other needs the season fallback.
    let scores = format!("{RATINGS}tt9800024102\t8.9\t75\n");
    std::fs::write(fixture.0.join(RATINGS_FILE), gzipped(&scores)).unwrap();
    let season = r#"{"Response":"True","Season":"1","seriesID":"tt9800024100",
        "Episodes":[{"Episode":"1","imdbID":"tt9800024101","imdbRating":"8.3"},
                    {"Episode":"2","imdbID":"tt9800024102","imdbRating":"6.5"}]}"#;
    let (base, requests) =
        crate::Core::test_server::serve(vec![("GET", "Season=1", 200, season.into())]);
    let combined = missing::collect(
        &library,
        SearchScope::Both,
        NOW,
        &AtomicBool::new(false),
        &BTreeMap::new(),
        Source::Directory(fixture.0.clone()),
        Some(&mut test_omdb(&base)),
    )
    .unwrap();
    assert_eq!(requests.lock().unwrap().len(), 1);
    assert_eq!(combined.television.len(), 1);
    let pick = &combined.television[0];
    assert_eq!(pick.key, "three");
    assert_eq!(
        apply_missing(&mut library, &combined.episodes),
        ["one", "two"]
    );
    assert_eq!(library.entries["one"].details().imdb_rating, "8.3");
    assert_eq!(library.entries["two"].details().imdb_rating, "8.9");
    assert_eq!(
        pick.accepted(&library, NOW + 1).unwrap().title_imdb_id(),
        "tt9800024103"
    );
    let original = library.entries["one"].clone();
    library
        .entries
        .get_mut("one")
        .unwrap()
        .set_title_imdb_rating("7.0");
    assert!(pick.accepted(&library, NOW + 1).is_none());
    library.entries.insert("one".into(), original);
    library
        .entries
        .get_mut("one")
        .unwrap()
        .set_imdb_rated_unix_secs(NOW + 1);
    assert!(pick.accepted(&library, NOW + 1).is_none());
}

#[test]
fn saved_generic_episodes_use_season_folder_titles_for_suggestions_and_scores() {
    let fixture = SearchFixture::with_tv(TV_SHOW, TV_LISTINGS);
    for (file, title, permitted) in [
        ("01 - The Second Bridge.mkv", "The Second Bridge", true),
        ("01 - New Snow.mkv", "New Snow", false),
        ("01 – New Snow.mkv", "New Snow", false),
        ("01.01 - New Snow.mkv", "New Snow", false),
        ("E01.The.Second.Bridge.mkv", "The Second Bridge", true),
    ] {
        let mut row = named_file(1, "Episode 1", Some("2024"));
        row.set_raw_filename(file.into());
        row.set_file_path(format!("/lib/First Light/Season 1/{file}"));
        assert_eq!(
            lookup::rating_filename_title(&row).as_deref(),
            Some(title),
            "{file}"
        );
        let unmatched = catalog(vec![("one", row.clone())]);
        let found = fixture.run(&unmatched, SearchScope::Unmatched);
        assert_eq!(found.television.len(), usize::from(permitted), "{file}");
        if let AxonCatalogRecord::TvSeriesEpisode { series_imdb_id, .. } = &mut row {
            *series_imdb_id = "tt9800024100".into();
        }
        assert!(episode_to_look_for(&row).is_none(), "{file}");
        let mut library = catalog(vec![("one", row.clone())]);
        let found = fixture.run(&library, SearchScope::Episodes);
        assert_eq!(
            apply_missing(&mut library, &found.episodes).len(),
            usize::from(permitted),
            "{file}"
        );
        if permitted {
            assert_eq!(rating_id(&library.entries["one"]), "tt9800024101");
            assert_eq!(library.entries["one"].details().imdb_rating, "7.3");
        } else {
            assert_eq!(library.entries["one"], row);
        }
    }
}

#[test]
fn season_folder_titles_require_the_same_file_and_position_and_respect_manual_matches() {
    let file = "01 - New Snow.mkv";
    let mut row = named_file(1, "Episode 1", Some("2024"));
    row.set_raw_filename(file.into());
    for path in [
        "/lib/First Light/Season 2/01 - New Snow.mkv",
        "/lib/First Light/Season 1/01 - Something Else.mkv",
        "/lib/First Light/01 - New Snow.mkv",
        "/lib/First Light/../Season 1/01 - New Snow.mkv",
        "/lib/First Light/Season 1/01 - New Snow.mkv/",
        "/lib/First Light/Season 1/01 - New Snow.mkv/.",
        "/lib/First Light\0/Season 1/01 - New Snow.mkv",
    ] {
        row.set_file_path(path.into());
        assert!(lookup::rating_filename_title(&row).is_none(), "{path:?}");
    }
    row.set_raw_filename("02 - New Snow.mkv".into());
    row.set_file_path("/lib/First Light/Season 1/02 - New Snow.mkv".into());
    assert!(lookup::rating_filename_title(&row).is_none());

    row.set_raw_filename(file.into());
    row.set_file_path(format!("/lib/First Light/Season 1/{file}"));
    row.set_manual_match(true);
    assert_eq!(
        lookup::filename_episode_label(&row).as_deref(),
        Some("New Snow")
    );
    assert!(lookup::rating_filename_title(&row).is_none());
}

fn translated_episode_fixture() -> SearchFixture {
    let fixture = SearchFixture::with_tv(TV_SHOW, TV_LISTINGS);
    let titles = TV_TITLES.replace(
        "The Second Bridge\tThe Second Bridge",
        "The Second Bridge\tDie Brücke",
    );
    let data = format!(
        "{}\n{TV_SHOW}{titles}",
        std::str::from_utf8(HEADER).unwrap()
    );
    std::fs::write(fixture.0.join(BASICS), gzipped(&data)).unwrap();
    fixture
}

#[test]
fn explicit_filename_conflicts_block_both_automatic_episode_scores_and_unmatched_proposals() {
    let fixture = translated_episode_fixture();
    for (file, permitted) in [
        ("Linseed and Salt", false),
        ("Die Brücke", true),
        ("The Second Bridge", true),
    ] {
        let mut row = named_file(1, "The Second Bridge", Some("2024"));
        row.set_raw_filename(format!("First Light S01E01 {file}.mkv"));
        assert_eq!(lookup::rating_filename_title(&row).as_deref(), Some(file));
        let unmatched = catalog(vec![("one", row.clone())]);
        for scope in [SearchScope::Unmatched, SearchScope::Both] {
            let found = fixture.run(&unmatched, scope);
            assert_eq!(found.television.len(), usize::from(permitted), "{file}");
        }
        if let AxonCatalogRecord::TvSeriesEpisode { series_imdb_id, .. } = &mut row {
            *series_imdb_id = "tt9800024100".into();
        }
        for scope in [SearchScope::Episodes, SearchScope::Both] {
            let mut library = catalog(vec![("one", row.clone())]);
            let found = fixture.run(&library, scope);
            assert_eq!(
                apply_missing(&mut library, &found.episodes).len(),
                usize::from(permitted),
                "{file}"
            );
            if permitted {
                assert_eq!(rating_id(&library.entries["one"]), "tt9800024101");
            } else {
                assert_eq!(library.entries["one"], row);
            }
        }
    }
}

#[test]
fn unnumbered_imdb_aliases_cannot_hide_conflicting_episode_parts() {
    let fixture = translated_episode_fixture();
    for (file, permitted) in [
        ("The Second Bridge", true),
        ("The Second Bridge (1)", true),
        ("The Second Bridge (01)", true),
        ("The Second Bridge (2)", false),
        ("Die Brücke", true),
        ("Die Brücke (01)", true),
        ("Die Brücke (2)", false),
    ] {
        let mut row = named_file(1, "The Second Bridge (1)", Some("2024"));
        row.set_raw_filename(format!("First Light S01E01 {file}.mkv"));
        assert_eq!(lookup::rating_filename_title(&row).as_deref(), Some(file));
        let mut library = catalog(vec![("one", row)]);
        let found = fixture.run(&library, SearchScope::Both);
        assert_eq!(found.television.len(), usize::from(permitted), "{file}");

        if let AxonCatalogRecord::TvSeriesEpisode { series_imdb_id, .. } =
            library.entries.get_mut("one").unwrap()
        {
            *series_imdb_id = "tt9800024100".into();
        }
        let found = fixture.run(&library, SearchScope::Episodes);
        assert_eq!(
            apply_missing(&mut library, &found.episodes).len(),
            usize::from(permitted),
            "{file}"
        );
        assert_eq!(
            rating_id(&library.entries["one"]),
            if permitted { "tt9800024101" } else { "" }
        );
    }
}

#[test]
fn a_generic_local_label_cannot_hide_a_numbering_conflict_or_support_a_bad_spelling_suggestion() {
    let fixture = spelling_fixture("", false);
    for label in ["Episode #1.1", "The Second Bridge"] {
        let mut library = spelling_library();
        let row = library.entries.get_mut("one").unwrap();
        if let AxonCatalogRecord::TvSeriesEpisode { episode_name, .. } = row {
            *episode_name = label.into();
        }
        row.set_raw_filename("First.Light.S01E01.Linseed.and.Salt.mkv".into());
        assert!(lookup::rating_filename_title(row).is_some());
        for scope in [SearchScope::Unmatched, SearchScope::Both] {
            let found = fixture.run(&library, scope);
            assert_eq!(found.television.len(), 1, "{label}");
            assert_eq!(found.television[0].key, "two");
        }
    }
}

#[test]
fn opening_a_series_during_search_keeps_verified_spelling_evidence_until_review() {
    let fixture = spelling_fixture("", false);
    let mut saved = spelling_library();
    let previous = fixture.run(&saved, SearchScope::Unmatched);
    for pick in previous.television.iter().filter(|s| s.key != "three") {
        let mut row = pick.accepted(&saved, NOW - DAY).unwrap();
        row.set_title_imdb_rating("");
        row.set_series_imdb_rating("");
        saved.entries.insert(pick.key.clone(), row);
    }
    for scope in [SearchScope::Unmatched, SearchScope::Both] {
        let mut library = saved.clone();
        let mut found = fixture.run(&library, scope);
        assert_eq!(found.television.len(), 1);
        let pick = &mut found.television[0];
        assert_eq!(pick.key, "three");
        // The series page and artwork request finish before the download.
        let row = library.entries.get_mut("one").unwrap();
        row.set_series_plot("A bridge in winter.");
        row.set_series_imdb_rating("8.4");
        row.set_poster_url("https://example.org/series.jpg".into());
        if scope == SearchScope::Both {
            assert_eq!(apply_missing(&mut library, &found.episodes), ["one", "two"]);
            assert_eq!(library.entries["one"].details().imdb_rating, "7.3");
        }
        assert!(pick.accepted(&library, NOW).is_none());
        let mut stale = pick.clone();
        let mut changed = library.clone();
        changed
            .entries
            .get_mut("one")
            .unwrap()
            .set_title_imdb_rating("6.1");
        stale.prepare_series_details(&changed);
        assert!(stale.accepted(&changed, NOW).is_none());

        pick.prepare_series_details(&library);
        let approved = pick.accepted(&library, NOW).unwrap();
        assert_eq!(approved.title_imdb_id(), "tt9800024103");
        assert_eq!(library.entries["one"].series_imdb_rating(), "8.4");
        assert_eq!(library.entries["one"].series_plot(), "A bridge in winter.");
        assert_eq!(
            library.entries["one"].poster_url(),
            "https://example.org/series.jpg"
        );
        // Once displayed, even another series edit invalidates the snapshot.
        library
            .entries
            .get_mut("one")
            .unwrap()
            .set_series_plot("Changed.");
        assert!(pick.accepted(&library, NOW + 1).is_none());
    }
}

#[test]
fn combined_search_keeps_spelling_evidence_after_its_own_rating_updates_only() {
    let fixture = spelling_fixture("", false);
    let mut library = spelling_library();
    let previous = fixture.run(&library, SearchScope::Unmatched);
    for pick in previous.television.iter().filter(|s| s.key != "three") {
        let mut row = pick.accepted(&library, NOW - DAY).unwrap();
        row.set_title_imdb_rating("");
        library.entries.insert(pick.key.clone(), row);
    }
    let matches = fixture.run(&library, SearchScope::Unmatched);
    let combined = fixture.run(&library, SearchScope::Both);
    assert_eq!(combined.television.len(), 1);
    let pick = &combined.television[0];
    assert_eq!(pick.key, "three");
    assert!(pick.accepted(&library, NOW).is_some());
    // The desktop saves both scores before presenting this proposal.
    assert_eq!(
        apply_missing(&mut library, &combined.episodes),
        ["one", "two"]
    );
    assert_eq!(library.entries["one"].details().imdb_rating, "7.3");
    assert_eq!(library.entries["two"].details().imdb_rating, "8.9");
    assert!(matches.television[0].accepted(&library, NOW).is_none());
    assert_eq!(
        pick.accepted(&library, NOW + 1).unwrap().title_imdb_id(),
        "tt9800024103"
    );
    for field in ["identity", "title", "fingerprint", "score", "time"] {
        let mut changed = library.clone();
        let AxonCatalogRecord::TvSeriesEpisode {
            episode_imdb_id,
            episode_name,
            fingerprint,
            details,
            imdb_rated_unix_secs,
            ..
        } = changed.entries.get_mut("one").unwrap()
        else {
            unreachable!()
        };
        match field {
            "identity" => *episode_imdb_id = "tt9800024199".into(),
            "title" => *episode_name = "Another Bridge".into(),
            "fingerprint" => fingerprint.size_bytes += 1,
            "score" => details.imdb_rating = "6.1".into(),
            "time" => *imdb_rated_unix_secs += 1,
            _ => unreachable!(),
        }
        assert!(pick.accepted(&changed, NOW + 1).is_none(), "{field}");
    }
}

#[test]
fn spelling_review_refuses_competing_unowned_titles_and_incomplete_or_conflicting_data() {
    for extra in ["", "Harbor", "Harbors", "different"] {
        let row = if extra.is_empty() {
            String::new()
        } else {
            format!("tt9800024104\ttvEpisode\t{extra}\t{extra}\t0\t2024\t\\N\t42\tDrama\n")
        };
        let fixture = spelling_fixture(&row, true);
        let found = fixture.run(&spelling_library(), SearchScope::Unmatched);
        assert_eq!(
            found.television.len(),
            if extra == "different" { 3 } else { 2 }
        );
    }
    let fixture = spelling_fixture(
        "tt9800024103\ttvEpisode\tOther\tOther\t0\t2024\t\\N\t42\tDrama\n",
        false,
    );
    assert_eq!(
        fixture
            .run(&spelling_library(), SearchScope::Unmatched)
            .television
            .len(),
        2
    );
}

#[test]
fn spelling_evidence_can_never_replace_a_year_or_a_number_or_change_two_words() {
    let fixture = spelling_fixture("", false);
    for (name, year) in [
        ("Harbor", None),
        ("Harbor", Some("2023")),
        ("Harbor 2", Some("2024")),
        ("Harsh", Some("2024")),
        ("Harbour 2", Some("2024")),
    ] {
        let mut library = spelling_library();
        library
            .entries
            .insert("three".into(), named_file(3, name, year));
        let found = fixture.run(&library, SearchScope::Both);
        assert_eq!(found.television.len(), 2, "{name} {year:?}");
        assert!(apply_missing(&mut library, &found.episodes).is_empty());
    }
}

#[test]
fn a_second_copy_of_the_target_cannot_corroborate_its_own_spelling() {
    let fixture = spelling_fixture("", false);
    let mut library = spelling_library();
    library.entries.remove("one");
    library
        .entries
        .insert("other-copy".into(), named_file(3, "Harbour", Some("2024")));
    let found = fixture.run(&library, SearchScope::Unmatched);
    assert_eq!(found.television.len(), 2);
    assert!(found.television.iter().all(|s| s.key != "three"));
}

pub(super) fn numbered_only(number: u32) -> AxonCatalogRecord {
    episode("tt41492493", Some(1), number, "", (0, 0))
}

#[test]
fn manual_ratings_use_the_daily_number_rule_without_reading_titles() {
    let fixture = SearchFixture::new();
    std::fs::remove_file(fixture.0.join(BASICS)).unwrap();
    let mut native = numbered_only(3);
    if let AxonCatalogRecord::TvSeriesEpisode {
        episode_tmdb_id, ..
    } = &mut native
    {
        *episode_tmdb_id = "5678".into();
    }
    let mut library = catalog(vec![
        ("one", numbered_only(1)),
        ("missing position", numbered_only(2)),
        ("native", native.clone()),
    ]);
    let result = fixture.run(&library, SearchScope::Episodes);
    assert_eq!(apply_missing(&mut library, &result.episodes), ["one"]);
    let row = &library.entries["one"];
    assert_eq!(row.title_imdb_id(), "tt50384055");
    assert_eq!(row.details().imdb_rating, "6.9");
    assert_eq!(library.entries["native"], native);
    assert_eq!(library.entries["missing position"], numbered_only(2));
    assert!(apply_missing(&mut library, &result.episodes).is_empty());
}

#[test]
fn manual_ratings_never_guess_past_a_different_title_or_a_tied_number() {
    let fixture = SearchFixture::new();
    let mut different = numbered_only(3);
    if let AxonCatalogRecord::TvSeriesEpisode { episode_name, .. } = &mut different {
        *episode_name = "An Episode".into();
    }
    let mut library = catalog(vec![
        ("numbered", numbered_only(1)),
        ("different", different),
    ]);
    let tied = format!("{EPISODES}tt7777777\ttt41492493\t1\t1\n");
    std::fs::write(fixture.0.join(EPISODES_FILE), gzipped(&tied)).unwrap();
    let before = library.clone();
    let result = fixture.run(&library, SearchScope::Episodes);
    assert!(apply_missing(&mut library, &result.episodes).is_empty());
    assert_eq!(library, before);
}

#[test]
fn an_imported_episode_page_alone_must_be_a_unique_listed_episode() {
    let fixture = SearchFixture::new();
    std::fs::remove_file(fixture.0.join(BASICS)).unwrap();
    let mut page = episode("", Some(1), 7, "", (0, 0));
    if let AxonCatalogRecord::TvSeriesEpisode {
        episode_imdb_url, ..
    } = &mut page
    {
        *episode_imdb_url = omdb::imdb_title_url("tt50384055");
    }
    let mut library = catalog(vec![
        ("page", page),
        ("film", episode("", Some(1), 9, "tt0111161", (0, 0))),
        ("show", episode("", Some(1), 10, "tt41492493", (0, 0))),
    ]);
    let before = library.clone();
    let result = fixture.run(&library, SearchScope::Episodes);
    assert_eq!(apply_missing(&mut library, &result.episodes), ["page"]);
    let row = &library.entries["page"];
    assert_eq!(row.details().imdb_rating, "6.9");
    assert_eq!(row.series_imdb_id(), "");
    assert_eq!(row.title_imdb_id(), "");
    assert_eq!(row.episode_numbers(), Some((Some(1), 7)));
    let mut library = before;
    let conflict = format!("{EPISODES}tt50384055\ttt0100090\t2\t3\n");
    std::fs::write(fixture.0.join(EPISODES_FILE), gzipped(&conflict)).unwrap();
    let result = fixture.run(&library, SearchScope::Episodes);
    assert!(apply_missing(&mut library, &result.episodes).is_empty());
}

#[test]
fn hidden_claims_block_only_pending_assignments_in_daily_and_manual_checks() {
    let fixture = SearchFixture::new();
    let library = catalog(vec![
        ("blocked", numbered_only(1)),
        ("safe", numbered_only(3)),
    ]);
    let manual = fixture.run(&library, SearchScope::Episodes);
    let daily = Found {
        numbering: NumberProofs::default(),
        future_stamps: BTreeMap::new(),
        ratings: Some(Arc::new(Ratings::read(RATINGS.as_bytes(), NOW).unwrap())),
        episodes: vec![
            (("tt41492493".into(), Some(1), 1), Some("tt50384055".into())),
            (("tt41492493".into(), Some(1), 3), Some("tt50370577".into())),
        ],
        listed: NOW,
    };
    for (number, id, allow) in [
        (1, "tt50384055", true),
        (4, "tt50384055", false),
        (1, "tt7777777", false),
    ] {
        let hidden = BTreeMap::from([(
            "extra".to_string(),
            episode("tt41492493", Some(1), number, id, (NOW, NOW)),
        )]);
        let mut automatic = library.clone();
        let mut pass = DailyPass::default();
        apply_with_hidden(&mut automatic, &hidden, &daily, &mut pass);
        assert_eq!(pass.has_conflicts(), !allow);
        assert!(pass.wanted(&automatic, NOW).is_empty());
        let mut requested = library.clone();
        apply_missing_with_hidden(&mut requested, &hidden, &manual.episodes);
        for test in [&automatic, &requested] {
            assert_eq!(
                test.entries["blocked"].title_imdb_id(),
                if allow { "tt50384055" } else { "" }
            );
            assert_eq!(
                test.entries["blocked"].details().imdb_rating,
                if allow { "6.9" } else { "" }
            );
            assert_eq!(test.entries["safe"].title_imdb_id(), "tt50370577");
            assert_eq!(test.entries["safe"].details().imdb_rating, "7.1");
        }
        if !allow {
            assert_eq!(automatic.entries["blocked"].imdb_listed_unix_secs(), 0);
        }
    }
}

#[test]
fn only_literal_placeholders_with_matching_numbers_allow_the_number_fallback() {
    let fixture = SearchFixture::new();
    std::fs::remove_file(fixture.0.join(BASICS)).unwrap();
    for (name, allowed) in [
        ("", true),
        ("Episode", true),
        ("Episode 03", true),
        ("Episode #1.3", true),
        ("Episode 1", false),
        ("Episode #2.3", false),
        ("The Episode", false),
        ("An Episode", false),
        ("Episode (2)", false),
        ("1984", false),
        ("...", false),
    ] {
        let mut row = numbered_only(3);
        if let AxonCatalogRecord::TvSeriesEpisode { episode_name, .. } = &mut row {
            *episode_name = name.into();
        }
        let mut library = catalog(vec![("test", row)]);
        assert_eq!(
            wanted(&library, NOW).episodes.len(),
            usize::from(allowed),
            "{name}"
        );
        let found = fixture.run(&library, SearchScope::Episodes);
        let changed = apply_missing(&mut library, &found.episodes);
        assert_eq!(changed.len(), usize::from(allowed), "{name}");
        assert_eq!(
            library.entries["test"].title_imdb_id(),
            if allowed { "tt50370577" } else { "" },
            "{name}"
        );
    }
}

#[test]
fn a_late_number_reply_skips_a_new_title_without_blocking_a_valid_copy() {
    let original = catalog(vec![
        ("changed", numbered_only(3)),
        ("unchanged", numbered_only(3)),
    ]);
    let pending = wanted(&original, NOW);
    assert_eq!(pending.episodes, [("tt41492493".into(), Some(1), 3)]);
    let reply = Found {
        numbering: NumberProofs::default(),
        future_stamps: pending.future_stamps,
        ratings: Some(Arc::new(Ratings::read(RATINGS.as_bytes(), NOW).unwrap())),
        episodes: vec![(pending.episodes[0].clone(), Some("tt50370577".into()))],
        listed: NOW,
    };
    for name in [
        "The Episode",
        "An Episode",
        "Episode (2)",
        "1984",
        "...",
        "Episode #2.3",
    ] {
        let mut library = original.clone();
        if let AxonCatalogRecord::TvSeriesEpisode { episode_name, .. } =
            library.entries.get_mut("changed").unwrap()
        {
            *episode_name = name.into();
        }
        let mut pass = DailyPass::default();
        apply_with_hidden(&mut library, &BTreeMap::new(), &reply, &mut pass);
        let changed = &library.entries["changed"];
        assert!(changed.title_imdb_id().is_empty(), "{name}");
        assert!(changed.details().imdb_rating.is_empty(), "{name}");
        assert_eq!(changed.imdb_listed_unix_secs(), 0, "{name}");
        assert_eq!(changed.series_imdb_rating(), "6.6", "{name}");
        let unchanged = &library.entries["unchanged"];
        assert_eq!(unchanged.title_imdb_id(), "tt50370577");
        assert_eq!(unchanged.details().imdb_rating, "7.1");
        assert!(!pass.has_conflicts());
        assert!(pass.wanted(&library, NOW).is_empty());
    }
}

#[test]
fn a_local_imdb_conflict_waits_for_another_pass_but_new_episodes_can_still_run() {
    let claimed = episode("tt41492493", Some(1), 4, "tt50384055", (NOW, NOW));
    let mut library = catalog(vec![("one", numbered_only(1)), ("four", claimed.clone())]);
    let daily = Found {
        numbering: NumberProofs::default(),
        future_stamps: BTreeMap::new(),
        ratings: Some(Arc::new(Ratings::read(RATINGS.as_bytes(), NOW).unwrap())),
        episodes: vec![(("tt41492493".into(), Some(1), 1), Some("tt50384055".into()))],
        listed: NOW,
    };
    let mut pass = DailyPass::default();
    let hidden = BTreeMap::new();
    apply_with_hidden(&mut library, &hidden, &daily, &mut pass);
    assert!(pass.has_conflicts());
    assert_eq!(library.entries["one"].imdb_listed_unix_secs(), 0);
    assert!(library.entries["one"].title_imdb_id().is_empty());
    assert!(library.entries["one"].details().imdb_rating.is_empty());
    assert!(pass.wanted(&library, NOW + 1).is_empty());
    library.entries.insert("new".into(), numbered_only(3));
    assert_eq!(
        pass.wanted(&library, NOW + 1).episodes,
        [("tt41492493".into(), Some(1), 3)]
    );
    let follow_up = Found {
        episodes: vec![(("tt41492493".into(), Some(1), 3), Some("tt50370577".into()))],
        ..daily
    };
    apply_with_hidden(&mut library, &hidden, &follow_up, &mut pass);
    assert_eq!(library.entries["new"].details().imdb_rating, "7.1");
    assert!(pass.wanted(&library, NOW + 2).is_empty());
    library.entries.remove("four");
    let mut retry = DailyPass::default();
    assert_eq!(
        retry.wanted(&library, NOW + 3).episodes,
        [("tt41492493".into(), Some(1), 1)]
    );
    let retry_answer = Found {
        episodes: vec![(("tt41492493".into(), Some(1), 1), Some("tt50384055".into()))],
        ..follow_up
    };
    apply_with_hidden(&mut library, &hidden, &retry_answer, &mut retry);
    assert_eq!(library.entries["one"].details().imdb_rating, "6.9");
    assert!(!retry.has_conflicts());
}

#[test]
fn a_provider_series_without_an_episode_id_cannot_impose_its_order_on_a_named_episode() {
    for provider in ["tvdb", "tmdb"] {
        let mut row = missing_episode("First Light", 1, "");
        if let AxonCatalogRecord::TvSeriesEpisode {
            series_tvdb_id,
            series_tmdb_id,
            episode_tvdb_id,
            ..
        } = &mut row
        {
            episode_tvdb_id.clear();
            if provider == "tvdb" {
                *series_tvdb_id = "42".into();
            } else {
                *series_tmdb_id = "42".into();
            }
        }
        let mut library = catalog(vec![("first", row)]);
        let late = Found {
            numbering: NumberProofs::default(),
            ratings: Some(Arc::new(Ratings::read(RATINGS.as_bytes(), NOW).unwrap())),
            future_stamps: BTreeMap::new(),
            episodes: vec![(("tt41492493".into(), Some(1), 1), Some("tt50384055".into()))],
            listed: NOW,
        };
        assert!(episode_to_look_for(&library.entries["first"]).is_none());
        apply(&mut library, &late);
        assert!(library.entries["first"].title_imdb_id().is_empty());
        assert!(library.entries["first"].details().imdb_rating.is_empty());
        let found = missing_fixture(&library, Some(MISSING_ROWS));
        assert_eq!(apply_missing(&mut library, &found), ["first"]);
        assert_eq!(library.entries["first"].title_imdb_id(), "tt50370577");
        assert_eq!(library.entries["first"].details().imdb_rating, "7.1");
    }
}

#[test]
fn a_name_supplied_during_a_number_lookup_needs_a_title_check_even_without_native_ids() {
    let fixture = SearchFixture::new();
    let mut library = catalog(vec![("one", numbered_only(1))]);
    let pending = wanted(&library, NOW);
    assert_eq!(pending.episodes, [("tt41492493".into(), Some(1), 1)]);
    let reply = Found {
        numbering: NumberProofs::default(),
        future_stamps: pending.future_stamps,
        ratings: Some(Arc::new(Ratings::read(RATINGS.as_bytes(), NOW).unwrap())),
        episodes: vec![(pending.episodes[0].clone(), Some("tt50384055".into()))],
        listed: NOW,
    };
    if let AxonCatalogRecord::TvSeriesEpisode { episode_name, .. } =
        library.entries.get_mut("one").unwrap()
    {
        *episode_name = "First Light".into();
    }
    assert!(wanted(&library, NOW).episodes.is_empty());
    let mut pass = DailyPass::default();
    apply_with_hidden(&mut library, &BTreeMap::new(), &reply, &mut pass);
    assert!(!pass.has_conflicts());
    let row = &library.entries["one"];
    assert!(row.title_imdb_id().is_empty());
    assert!(row.details().imdb_rating.is_empty());
    assert_eq!(row.imdb_listed_unix_secs(), 0);
    assert_eq!(row.series_imdb_rating(), "6.6");
    let search = fixture.run(&library, SearchScope::Episodes);
    let hidden = BTreeMap::from([(
        "reserved".to_owned(),
        episode("tt41492493", Some(1), 1, "tt50384055", (NOW, NOW)),
    )]);
    // Deferring to title search must not bypass an existing position claim.
    let before = library.clone();
    assert!(apply_missing_with_hidden(&mut library, &hidden, &search.episodes).is_empty());
    assert_eq!(library, before);
    assert_eq!(apply_missing(&mut library, &search.episodes), ["one"]);
    let row = &library.entries["one"];
    assert_eq!(row.title_imdb_id(), "tt50370577");
    assert_eq!(row.details().imdb_rating, "7.1");
    assert_eq!(row.episode_numbers(), Some((Some(1), 1)));
    assert_eq!(apply(&mut library, &reply), (false, Vec::new()));
}

#[test]
fn disputed_saved_episode_pages_reserve_both_ids_without_blocking_other_titles() {
    let fixture = SearchFixture::new();
    let library = catalog(vec![
        ("first", numbered_only(1)),
        ("third", numbered_only(3)),
        (
            "other",
            episode("tt0100090", Some(1), 1, "tt10009001", (0, 0)),
        ),
    ]);
    let pending = fixture.run(&library, SearchScope::Episodes);
    let daily = Found {
        numbering: NumberProofs::default(),
        future_stamps: BTreeMap::new(),
        ratings: Some(Arc::new(Ratings::read(RATINGS.as_bytes(), NOW).unwrap())),
        episodes: vec![
            (("tt41492493".into(), Some(1), 1), Some("tt50384055".into())),
            (("tt41492493".into(), Some(1), 3), Some("tt50370577".into())),
        ],
        listed: NOW,
    };
    for (field, page, allow_first, allow_third) in [
        ("tt50384055", "tt50370577", false, false),
        ("tt50370577", "tt50384055", false, false),
        ("bad", "tt50370577", true, false),
        ("tt50384055", "bad", false, true),
        ("bad", "bad", true, true),
    ] {
        let mut disputed = episode("tt41492493", Some(1), 9, field, (NOW, NOW));
        if let AxonCatalogRecord::TvSeriesEpisode {
            episode_imdb_url, ..
        } = &mut disputed
        {
            *episode_imdb_url = format!("https://www.imdb.com/title/{page}/");
        }
        let mut film = movie("tt50384055", "", NOW);
        if let AxonCatalogRecord::Movie { imdb_url, .. } = &mut film {
            *imdb_url = omdb::imdb_title_url("tt50370577");
        }
        for filtered in [false, true] {
            let mut current = library.clone();
            let mut hidden = BTreeMap::new();
            let target = if filtered {
                &mut hidden
            } else {
                &mut current.entries
            };
            target.insert("contested".into(), disputed.clone());
            target.insert("film".into(), film.clone());
            let mut manual = current.clone();
            let mut pass = DailyPass::default();
            apply_with_hidden(&mut current, &hidden, &daily, &mut pass);
            apply_missing_with_hidden(&mut manual, &hidden, &pending.episodes);
            for result in [&current, &manual] {
                for (key, accepted, score) in [
                    ("first", allow_first, "6.9"),
                    ("third", allow_third, "7.1"),
                    ("other", true, "6.0"),
                ] {
                    let row = &result.entries[key];
                    assert_eq!(
                        row.details().imdb_rating,
                        if accepted { score } else { "" },
                        "{field} {page} {filtered} {key}"
                    );
                    assert_eq!(row.title_imdb_id().is_empty(), !accepted);
                }
            }
            assert_eq!(pass.has_conflicts(), !allow_first || !allow_third);
            assert!(pass.wanted(&current, NOW).is_empty());
        }
    }
}

#[test]
fn a_removed_episode_cannot_block_another_copy_added_after_the_reply() {
    let mut library = AxonDirectoryCatalog::default();
    let mut pass = DailyPass::default();
    let slot = ("tt41492493".to_owned(), Some(1), 1);
    let answer = Found {
        numbering: NumberProofs::default(),
        future_stamps: BTreeMap::new(),
        ratings: None,
        episodes: vec![(slot.clone(), Some("tt50384055".into()))],
        listed: NOW,
    };
    let hidden = BTreeMap::new();
    apply_with_hidden(&mut library, &hidden, &answer, &mut pass);
    assert!(!pass.has_conflicts());
    library.entries.insert("copy".into(), numbered_only(1));
    assert_eq!(pass.wanted(&library, NOW + 1).episodes, [slot]);
}

#[test]
fn unsorted_repairs_only_by_verified_id_and_skips_unmatched_files() {
    let fixture = SearchFixture::new();
    for file in [RATINGS_FILE, EPISODES_FILE] {
        std::fs::remove_file(fixture.0.join(file)).unwrap();
    }
    let mut library = search_library();
    let mut identified = movie("", "9.1", NOW);
    if let AxonCatalogRecord::Movie {
        imdb_url,
        details,
        manual_match,
        ..
    } = &mut identified
    {
        *imdb_url = "https://www.imdb.com/title/tt9800015101/".into();
        *manual_match = true;
        details.genre = "N/A, , n/a".into();
    }
    library.entries.insert("saved".into(), identified.clone());
    let mut chosen = identified.clone();
    chosen.set_shelf_genre("Favourites".into());
    library.entries.insert("chosen".into(), chosen);
    let mut sorted = identified;
    if let AxonCatalogRecord::Movie { details, .. } = &mut sorted {
        details.genre = "Comedy".into();
    }
    library.entries.insert("sorted".into(), sorted);
    let before = library.entries.clone();
    let found = fixture.run(&library, SearchScope::Unsorted);
    assert_eq!(library.entries, before);
    assert!(found.ratings.is_none() && found.television.is_empty());
    assert!(found.movies.is_empty());
    library.entries.get_mut("saved").unwrap().set_watched(true);
    assert_eq!(found.sorting.apply(&mut library), ["saved"]);
    let saved = &library.entries["saved"];
    assert_eq!(crate::Core::shelf::shelf_of(saved), "Drama");
    assert_eq!(saved.details().imdb_rating, "9.1");
    assert!(saved.is_manual_match() && saved.is_watched());
    assert_eq!(saved.title_imdb_id(), "");
    for k in ["film", "chosen", "sorted", "episode"] {
        assert_eq!(library.entries[k], before[k]);
    }
    assert!(!library.entries["film"].has_match());
    // A matched series with no genre remains eligible after the movie
    // repair. Supply its series row separately, never a namesake episode.
    let header = std::str::from_utf8(HEADER).unwrap();
    let series = "tt41492493\ttvSeries\tFirst Light\tFirst Light\t0\t2024\t\\N\t21\tComedy\n";
    std::fs::write(
        fixture.0.join(BASICS),
        gzipped(&format!("{header}\n{series}")),
    )
    .unwrap();
    let tv = fixture.run(&library, SearchScope::Unsorted);
    assert_eq!(tv.sorting.apply(&mut library), ["episode"]);
    assert_eq!(library.entries["episode"].details().genre, "Comedy");
    assert!(unsorted::targets(&library).is_empty());
    std::fs::remove_file(fixture.0.join(BASICS)).unwrap();
    let again = fixture.run(&library, SearchScope::Unsorted);
    assert!(again.sorting.apply(&mut library).is_empty() && again.movies.is_empty());
}

#[test]
fn unsorted_skips_ambiguous_titles_and_rejects_conflicting_ids_or_stale_answers() {
    let fixture = SearchFixture::new();
    let mut library = search_library();
    let mut conflict = movie("tt9000010001", "", 0);
    if let AxonCatalogRecord::Movie { imdb_url, .. } = &mut conflict {
        *imdb_url = omdb::imdb_title_url("tt9800015101");
    }
    library.entries.insert("conflict".into(), conflict);
    library
        .entries
        .insert("episode-id".into(), movie("tt50370577", "", 0));
    for name in ["changed", "choice", "new-id", "removed", "new-genre"] {
        library
            .entries
            .insert(name.into(), movie("tt9800015101", "", 0));
    }
    let header = std::str::from_utf8(HEADER).unwrap();
    let other = SEARCH_FILM.replace("tt9800015101", "tt9800015102");
    let data = format!("{header}\n{MISSING_ROWS}{SEARCH_FILM}{other}");
    std::fs::write(fixture.0.join(BASICS), gzipped(&data)).unwrap();
    let found = fixture.run(&library, SearchScope::Unsorted);
    assert!(found.movies.is_empty());
    assert!(!library.entries["film"].has_match());
    let changed = library.entries.get_mut("changed").unwrap();
    let mut fp = *changed.fingerprint();
    fp.size_bytes += 42;
    changed.set_fingerprint(fp);
    library.entries.remove("removed");
    library
        .entries
        .get_mut("choice")
        .unwrap()
        .set_shelf_genre("My films".into());
    library
        .entries
        .insert("new-id".into(), movie("tt9800015102", "", 0));
    if let AxonCatalogRecord::Movie { details, .. } = library.entries.get_mut("new-genre").unwrap()
    {
        details.genre = "Comedy".into();
    }
    let before = library.entries.clone();
    assert!(found.sorting.apply(&mut library).is_empty());
    assert_eq!(before, library.entries);
    let conflict = SEARCH_FILM.replace("Drama", "Thriller");
    std::fs::write(
        fixture.0.join(BASICS),
        gzipped(&format!("{data}{conflict}")),
    )
    .unwrap();
    let mut duplicate = catalog(vec![("a", movie("tt9800015101", "", 0))]);
    assert!(
        fixture
            .run(&duplicate, SearchScope::Unsorted)
            .sorting
            .apply(&mut duplicate)
            .is_empty()
    );
    assert!(
        search_in(
            &duplicate,
            SearchScope::Unsorted,
            NOW,
            &AtomicBool::new(true),
            &fixture.0
        )
        .is_err()
    );
}

#[test]
fn unsorted_uses_provider_results_without_a_title_download_and_survives_a_catalogue_reopen() {
    use crate::Core::catalogue::{CATALOGUE_FOLDER, CatalogUpdate, Catalogue};
    use crate::Core::shelf::{shelf_of, sidebar_genres};
    let fixture = SearchFixture::new();
    let folder = fixture.0.join("Videos");
    std::fs::create_dir(&folder).unwrap();
    let mut row = movie("tt9800015101", "7.8", NOW);
    if let AxonCatalogRecord::Movie { file_path, .. } = &mut row {
        *file_path = folder.join("a.mkv").to_string_lossy().into_owned();
    }
    let mut library = catalog(vec![("a.mkv", row)]);
    library.library_root = folder.to_string_lossy().into_owned();
    library.root_identity = crate::Core::media_identity::root_id(&folder).unwrap();
    assert_eq!(
        sidebar_genres(&library, NOW).all.movies,
        [("Unsorted".to_string(), 1)]
    );
    let path = fixture.0.join(CATALOGUE_FOLDER);
    Catalogue::open(&path)
        .unwrap()
        .save(&CatalogUpdate::full(library.clone()))
        .unwrap();
    let found = unsorted::collect(
        &library,
        &AtomicBool::new(false),
        || panic!("unneeded title download"),
        BTreeMap::from([("a.mkv".into(), "N/A, Action, Sci-Fi".into())]),
        false,
        BTreeSet::new(),
    )
    .unwrap();
    assert_eq!(found.sorting.apply(&mut library), ["a.mkv"]);
    Catalogue::open(&path)
        .unwrap()
        .save(&CatalogUpdate {
            library_root: library.library_root.clone(),
            root_identity: library.root_identity.clone(),
            entries: Arc::new(library.entries.clone()),
            amendments: None,
            complete: false,
        })
        .unwrap();
    let reopened = Catalogue::open(&path)
        .unwrap()
        .load(&folder)
        .unwrap()
        .catalog;
    assert_eq!(shelf_of(&reopened.entries["a.mkv"]), "Sci-Fi");
    assert_eq!(reopened.entries["a.mkv"].details().imdb_rating, "7.8");
    assert_eq!(
        sidebar_genres(&reopened, NOW).all.movies,
        [("Sci-Fi".to_string(), 1)]
    );
}

#[test]
fn unmatched_yearless_remakes_and_nearby_years_need_an_individual_choice() {
    let fixture = SearchFixture::new();
    let mut library = search_library();
    let header = std::str::from_utf8(HEADER).unwrap();
    let other = SEARCH_FILM
        .replace("tt9800015101", "tt9800015102")
        .replace("2024", "1987")
        .replace("97", "110")
        .replace("Drama", "Mystery");
    let without_genre = SEARCH_FILM
        .replace("tt9800015101", "tt9800015103")
        .replace("Drama", r"\N");
    std::fs::write(
        fixture.0.join(BASICS),
        gzipped(&format!("{header}\n{SEARCH_FILM}{other}{without_genre}")),
    )
    .unwrap();
    for (stamp, count) in [("", 3), ("2023", 2), ("2025", 2), ("2012", 0)] {
        if let AxonCatalogRecord::Movie { year, details, .. } =
            library.entries.get_mut("film").unwrap()
        {
            *year = stamp.into();
            details.genre = "Unsorted".into();
        }
        let found = fixture.run(&library, SearchScope::Unmatched);
        assert_eq!(found.movies.len(), count, "year {stamp}");
        assert!(
            found
                .movies
                .iter()
                .all(|s| s.evidence == movies::Evidence::Alternative)
        );
        if count == 3 {
            let no_genre = found
                .movies
                .iter()
                .find(|s| s.page().contains("tt9800015103"))
                .unwrap()
                .accepted(&library, NOW)
                .unwrap();
            assert!(no_genre.has_match() && unsorted::needs_genre(&no_genre));
            assert_eq!(found.movies[0].title(), "First Light (1987)");
            let selected = found.movies[0].accepted(&library, NOW).unwrap();
            assert_eq!(selected.title_imdb_id(), "tt9800015102");
            assert_eq!(crate::Core::shelf::shelf_of(&selected), "Mystery");
        }
        assert!(!library.entries["film"].has_match());
    }
}

#[test]
fn unsorted_rejects_incomplete_imdb_data_and_keeps_independent_service_answers() {
    let mut library = search_library();
    library
        .entries
        .insert("known".into(), movie("tt9800015101", "8.7", NOW));
    library
        .entries
        .insert("needs-imdb".into(), movie("tt9800015102", "", 0));
    let before = library.entries.clone();
    let answers = BTreeMap::from([("known".to_owned(), "Drama".to_owned())]);
    let cancelled = AtomicBool::new(false);
    let found = unsorted::collect(
        &library,
        &cancelled,
        || Err("offline".into()),
        answers.clone(),
        false,
        BTreeSet::new(),
    )
    .unwrap();
    assert!(found.sorting.titles_failed && found.movies.is_empty());
    assert_eq!(found.sorting.apply(&mut library), ["known"]);
    assert_eq!(library.entries["film"], before["film"]);
    assert_eq!(library.entries["episode"], before["episode"]);
    library.entries = before;
    let result = unsorted::collect(
        &library,
        &cancelled,
        || {
            cancelled.store(true, Ordering::Relaxed);
            Err("cancelled".into())
        },
        answers,
        false,
        BTreeSet::new(),
    );
    assert!(result.is_err());
    assert!(library.entries["known"].details().genre.is_empty());
}
