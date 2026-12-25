#[test]
fn placeholder_poster_is_not_new_artwork() {
    let mut old = episode("Drama", "");
    old.set_poster_url("https://example.org/old.jpg".into());
    let mut fresh = old.clone();
    fresh.set_poster_url("N/A".into());
    if let AxonCatalogRecord::TvSeriesEpisode {
        last_lookup_unix_secs,
        ..
    } = &mut fresh
    {
        *last_lookup_unix_secs = u64::MAX;
    }
    assert_eq!(series_poster_source([&old, &fresh]).0, old.poster_url());
}

#[test]
fn zero_years_do_not_appear_on_covers() {
    for year in ["0000", "0000-00-00", "0001"] {
        assert_eq!(movie_caption(year, "8.2"), "★ 8.2");
        assert_eq!(year_number(year), 0);
    }
    assert_eq!(first_year("c. 2018–2020"), Some("2018"));
}

use super::*;
use crate::Core::{
    models::{ExtendedDetails, FileFingerprint},
    resources,
};

#[test]
fn long_series_search_keeps_the_first_exact_hit_and_first_unwatched_copy() {
    const N: usize = parallel::ROW_BATCH;
    fn find<'a>(episodes: &[(&'a String, &'a AxonCatalogRecord)]) -> EpisodeMatches<'a> {
        let query = CatalogQuery::new(&AxonDirectoryCatalog::default(), "RIDGE");
        matching_episodes(
            episodes,
            &SeriesPlayback::default(),
            &Scope::Everything,
            &query,
            "Mountain",
            "2010",
            "Drama",
        )
    }
    let episode = |show: &str, title: &str, watched: bool| {
        let mut row = show_episode(show, "tt1000001", "Drama", 1, 1, watched);
        if let AxonCatalogRecord::TvSeriesEpisode { episode_name, .. } = &mut row {
            *episode_name = title.into();
        }
        row
    };
    let filler = episode("Mountain", "Snow", false);
    let partial = episode("Mountain", "Ridge Walk", false);
    let watched = episode("Mountain", "Ridge", true);
    let unwatched = episode("Mountain", "Ridge", false);
    let alias = episode("Ridge", "Avalanche", false);
    let keys = ["filler", "walk", "original", "later", "copy", "alias"].map(String::from);
    let mut episodes = vec![(&keys[0], &filler); 2 * N + 3];
    episodes[0] = (&keys[1], &partial);
    episodes[N] = (&keys[2], &watched);
    episodes[2 * N] = (&keys[3], &partial);
    let hits = find(&episodes);
    assert_eq!(hits.count, 3);
    assert_eq!(hits.target.unwrap().0, "original");
    assert!(hits.unwatched.is_none());

    episodes[2 * N + 1] = (&keys[4], &unwatched);
    let hits = find(&episodes);
    assert_eq!(hits.count, 4);
    assert_eq!(hits.target.unwrap().0, "original");
    assert_eq!(hits.unwatched.unwrap(), "copy");

    // A show alias on the last row changes the action for the whole
    // series. It must survive even when another piece has a better hit.
    episodes[2 * N + 2] = (&keys[5], &alias);
    let hits = find(&episodes);
    assert_eq!(hits.count, 5);
    assert!(hits.target.is_none() && hits.unwatched.is_none());
}

#[test]
fn recent_and_unmatched_reduce_in_order_across_ranges_and_exclude_clips_from_playback() {
    let n = parallel::ROW_BATCH;
    let now = RECENTLY_ADDED_SECS + 80;
    let filler = episode("Drama", "");
    let mut first = show_episode("Show", "", "Drama", 1, 2, true);
    first.set_added_unix_secs(now - 10);
    let mut latest = first.clone();
    latest.set_added_unix_secs(now);
    latest.set_watched(false);
    let keys = ["filler", "watched", "new", "copy", "Show/Samples/clip.mkv"].map(String::from);
    let mut rows = vec![(&keys[0], &filler); 2 * n + 3];
    rows[n - 1] = (&keys[1], &first);
    rows[n] = (&keys[2], &latest);
    rows[2 * n + 2] = (&keys[3], &latest);
    let recent = Scope::AllTv {
        filter: BrowseFilter::RecentlyAdded { now },
    };
    for mixed in [false, true] {
        if mixed {
            rows[n] = (&keys[4], &latest);
        }
        let playback = SeriesPlayback::in_order(&rows);
        let added = filtered_episodes(&rows, &playback, &recent);
        let missing = filtered_episodes(&rows, &playback, &Scope::Unmatched);
        assert_eq!((added.count, missing.count), (3, 3));
        assert_eq!(added.target.unwrap().0, rows[n].0);
        assert_eq!(missing.target.unwrap().0, "watched");
        assert_eq!(added.unwatched.unwrap(), if mixed { "copy" } else { "new" });
        assert_eq!(missing.unwatched, added.unwatched);
    }
}

#[test]
fn watched_filters_reuse_playback_without_offering_a_completed_show_for_replay() {
    let watched = show_episode("Show", "tt1000001", "Drama", 1, 1, true);
    let pending = episode("Drama", "");
    let keys = ["Show/Samples/clip.mkv", "first", "later", "last"].map(String::from);
    for complete in [false, true] {
        for filter in [BrowseFilter::Watched, BrowseFilter::Unwatched] {
            let scope = Scope::AllTv { filter };
            let mut rows = vec![
                (&keys[0], &pending),
                (&keys[1], if complete { &watched } else { &pending }),
                (&keys[2], &watched),
                (&keys[3], &watched),
            ];
            let (playback, _) = SeriesPlayback::for_scope(&mut rows, &scope);
            let hits = filtered_episodes(&rows, &playback, &scope);
            if filter == BrowseFilter::Watched {
                assert_eq!(hits.count, if complete { 3 } else { 2 });
                assert_eq!(
                    hits.target.unwrap().0,
                    if complete { "first" } else { "later" }
                );
                assert!(hits.unwatched.is_none());
            } else if complete {
                assert_eq!(hits.count, 0);
                assert!(hits.target.is_none() && hits.unwatched.is_none());
            } else {
                assert_eq!(hits.count, 1);
                assert_eq!(hits.target.unwrap().0, "first");
                assert_eq!(hits.unwatched.unwrap(), "first");
            }
        }
    }
}

#[test]
fn long_series_missing_ratings_checks_records_across_windows() {
    let mut rated = episode("Drama", "");
    if let AxonCatalogRecord::TvSeriesEpisode { details, .. } = &mut rated {
        details.imdb_rating = "7.2".into();
    }
    let unrated = episode("Drama", "");
    let key = String::from("copy");
    let n = parallel::ROW_BATCH;
    let mut rows = vec![(&key, &rated); n + 1];
    rows[n - 1] = (&key, &unrated);
    rows[n] = (&key, &unrated);
    let query = CatalogQuery::new(&AxonDirectoryCatalog::default(), "");
    for (scope, count) in [(Scope::MissingRatings, 2), (Scope::Everything, n + 1)] {
        let hits = matching_episodes(
            &rows,
            &SeriesPlayback::default(),
            &scope,
            &query,
            "Show",
            "2010",
            "Drama",
        );
        assert_eq!(hits.count, count);
        assert!(hits.target.is_none() && hits.unwatched.is_none());
    }
}

#[test]
fn repeated_genres_still_respect_regular_episodes_and_late_manual_choices() {
    let trailer = episode("Drama, Mystery", "Horror");
    let first = episode("Drama, Mystery", "");
    let last = episode("Drama, Mystery", "Comedy");
    let mut genres = SeriesGenres::default();
    genres.include(&trailer, true, true);
    genres.include(&first, false, true);
    assert_eq!(genres.shelf(), "Mystery");
    for _ in 0..parallel::ROW_BATCH {
        genres.include(&first, false, true);
    }
    genres.include(&last, false, true);
    assert_eq!(genres.genres, ["Drama", "Mystery"]);
    assert_eq!(genres.shelf(), "Comedy");
}

#[test]
fn browse_summary_keeps_shows_together_across_movie_and_episode_batches() {
    const N: usize = parallel::ROW_BATCH / 2 + 1;
    let mut library = AxonDirectoryCatalog::default();
    let now = RECENTLY_ADDED_SECS + 10;
    for i in 0..N {
        let id = format!("tt{}", 1_000_000 + i);
        let name = format!("Show {i}");
        let mut first = show_episode(&name, &id, "Drama", 1, 1, true);
        let mut second = show_episode(&name, &id, "Drama", 1, 2, false);
        let mut film = unmatched("Local");
        first.set_fingerprint(FileFingerprint {
            size_bytes: u64::MAX,
            ..Default::default()
        });
        first.set_added_unix_secs(now);
        second.set_added_unix_secs(10);
        film.set_added_unix_secs(now + 3);
        // The second half of every show falls past the batch boundary.
        library.entries.insert(format!("a/{i}/1.mkv"), first);
        library.entries.insert(format!("m/{i}.mkv"), film);
        library.entries.insert(format!("z/{i}/2.mkv"), second);
    }
    library.reindex_series();
    let (sidebar, stats, partial) = browse_summary(&library, now);
    assert_eq!(sidebar, sidebar_genres(&library, now));
    assert_eq!(sidebar.window.movies, Some(now + 3));
    assert_eq!(sidebar.window.television, Some(now + 1));
    assert_eq!(sidebar.recent.television, [("Drama".into(), N)]);
    assert!(sidebar.recent.movies.is_empty());
    assert_eq!(partial, N);
    assert_eq!((stats.series_count, stats.episode_count), (N, 2 * N));
    assert_eq!((stats.movie_count, stats.unmatched_count), (N, N));
    assert_eq!(stats.missing_rating_count, 2 * N);
    assert!(stats.television_size.incomplete && stats.movies_size.incomplete);
    assert_eq!(stats.total_size().bytes, N as u128 * u128::from(u64::MAX));
}

#[test]
fn browse_summary_counts_clip_storage_but_only_playable_progress() {
    let mut library = AxonDirectoryCatalog::default();
    assert_eq!(browse_summary(&library, 0), Default::default());
    for (key, n, watched) in [
        ("Show/Samples/A.mkv", 1, true),
        ("Show/Samples/B.mkv", 2, false),
        ("Show/Extras/S00E01.mkv", 1, true),
        ("Show/S01E02.mkv", 2, false),
    ] {
        let season = u32::from(!key.contains("Extras"));
        let mut row = show_episode("Show", "tt1000001", "Comedy", season, n, watched);
        row.set_fingerprint(FileFingerprint {
            size_bytes: 100,
            ..Default::default()
        });
        library.entries.insert(key.into(), row);
        let (sidebar, stats, partial) = browse_summary(&library, 25);
        assert_eq!(sidebar, sidebar_genres(&library, 25));
        assert_eq!(stats.series_count, 1);
        assert_eq!(
            stats.television_size.bytes,
            100 * library.entries.len() as u128
        );
        assert_eq!(partial, usize::from(key == "Show/S01E02.mkv"));
    }
    let before = browse_summary(&library, 25).1;
    library
        .entries
        .get_mut("Show/S01E02.mkv")
        .unwrap()
        .set_watched(true);
    let (sidebar, after, partial) = browse_summary(&library, 25);
    assert_eq!(after, before);
    assert_eq!(partial, 0);
    assert!(sidebar.unwatched.television.is_empty());
}

#[test]
fn large_sidebar_counts_every_recent_deadline_and_keeps_each_group_together() {
    const N: usize = parallel::ROW_BATCH + 1;
    let mut library = AxonDirectoryCatalog::default();
    let now = RECENTLY_ADDED_SECS + 10;
    for i in 0..N {
        let mut film = named_movie("Film", "2022", "Drama", "8.1");
        film.set_watched(i % 2 == 0);
        film.set_added_unix_secs(if i % 2 == 0 { now + 2 } else { now });
        library.entries.insert(format!("film-{i}.mkv"), film);
        for n in 1..=2 {
            let mut episode = show_episode(
                &format!("Show {i}"),
                &format!("tt{}", 1_000_000 + i),
                "Drama",
                1,
                n,
                n == 1,
            );
            episode.set_added_unix_secs(if n == 1 { now } else { 10 });
            library.entries.insert(format!("{i}/{n}.mkv"), episode);
        }
    }
    let sidebar = sidebar_genres(&library, now);
    assert_eq!(sidebar.window.television, Some(now + 1));
    assert_eq!(sidebar.window.movies, Some(now + 2));
    // Even indices include zero. With an odd total, one more film
    // is watched and dated in the future than is unwatched and recent.
    for (counts, movies) in [
        (&sidebar.recent, N / 2),
        (&sidebar.watched, N.div_ceil(2)),
        (&sidebar.unwatched, N / 2),
    ] {
        assert_eq!(counts.television, vec![("Drama".to_owned(), N)]);
        assert_eq!(counts.movies, vec![("Drama".to_owned(), movies)]);
    }
    let later = sidebar_genres(&library, now + 2);
    assert_eq!(later.recent, sidebar.all);
}

#[test]
fn a_late_regular_episode_replaces_clip_and_extras_progress_across_windows() {
    let mut library = AxonDirectoryCatalog::default();
    let n = parallel::ROW_BATCH as u32;
    let group = "id:tt1000001";
    for i in 1..=n {
        let clip = show_episode("Promo", "tt1000001", "Animation", 1, i, i != n);
        library
            .entries
            .insert(format!("Show/Samples/{i}.mkv"), clip);
    }
    let extra = show_episode("Bonus", "tt1000001", "Drama", 2, 1, false);
    library.entries.insert("Show/Extras/1.mkv".into(), extra);
    for (key, episode, watched) in [
        ("z.mkv", 1, true),
        ("a.mkv", 2, false),
        ("b.mkv", 2, false),
        ("x.mkv", 3, false),
    ] {
        let regular = show_episode("Ridge", "tt1000001", "History", 3, episode, watched);
        library.entries.insert(key.into(), regular);
    }
    let episodes = series_episodes(&library, group);
    let playback = SeriesPlayback::in_order(&episodes);
    assert_eq!(playback.progress.badge(), (false, "1/4".into()));
    assert_eq!(playback.heading(&episodes).0, "Ridge");
    assert_eq!(playback.next.unwrap().0, "a.mkv");
    assert_eq!(
        landing::series_action_target(&library, group, &Scope::ContinueWatching, ""),
        Ok(Some("a.mkv"))
    );
    assert_eq!(
        playback.next,
        next_episode_in(episodes.iter().copied().rev())
    );
    let expected = ["z.mkv", "a.mkv", "b.mkv", "x.mkv"];
    assert!(
        playback
            .primary(&episodes)
            .iter()
            .map(|(key, _)| key.as_str())
            .eq(expected)
    );
    let view = build_shelf_view(&library, "", &Scope::ContinueWatching, SortMode::TitleAsc);
    let cover = &view.sections[0].shelves[0].covers[0];
    assert_eq!(cover.title, "Ridge");
    assert_eq!(cover.progress, "1/4");
    assert_eq!(cover.next_unwatched_key.as_deref(), Some("a.mkv"));
    for key in expected {
        library.entries.get_mut(key).unwrap().set_watched(true);
    }
    let episodes = series_episodes(&library, group);
    let replay = SeriesPlayback::in_order(&episodes);
    assert!(replay.progress.complete());
    assert_eq!(replay.next.unwrap().0, "z.mkv");
    assert!(landing::series_action_target(&library, group, &Scope::ContinueWatching, "").is_err());
    assert!(next_to_watch(&library, "", &Scope::Everything).is_empty());
}

#[test]
fn filtered_actions_and_resume_agree_over_every_combination_of_watched_files() {
    let files = [
        ("Fern/Samples/preview.mkv", 1, 1),
        ("Fern/Extras/outtake.mkv", 1, 2),
        ("Fern/part-b.mkv", 1, 3),
        ("Fern/part-a.mkv", 1, 3),
        ("Fern/Extras/special.mkv", 0, 1),
        ("Fern/last.mkv", 2, 1),
    ];
    let mut library = AxonDirectoryCatalog::default();
    let group = "id:tt1000001";
    for mask in 0..(1 << files.len()) {
        for (n, (key, season, episode)) in files.into_iter().enumerate() {
            library.entries.insert(
                key.to_owned(),
                show_episode(
                    "Fern",
                    "tt1000001",
                    "Drama",
                    season,
                    episode,
                    mask & (1 << n) != 0,
                ),
            );
        }
        // Same-episode copies are ordered by path and specials follow
        // numbered seasons. Trailers and bonus material stay separate.
        let order = [3, 2, 5, 4];
        let first = |watched: bool| {
            order
                .into_iter()
                .find(|i| (mask & (1 << i) != 0) == watched)
                .map(|i| files[i].0)
        };
        let resume = landing::series_action_target(&library, group, &Scope::ContinueWatching, "");
        if first(true).is_some() && first(false).is_some() {
            assert_eq!(resume, Ok(first(false)));
        } else {
            assert!(resume.is_err());
        }
        for (filter, watched) in [(1, false), (2, true)] {
            let scope = Scope::from_ui(2, "Drama", filter, "", 10);
            let result = landing::series_action_target(&library, group, &scope, "");
            if let Some(target) = first(watched) {
                assert_eq!(result, Ok(Some(target)));
            } else {
                assert!(result.is_err());
            }
        }
    }
}

#[test]
fn sparse_shelf_edits_follow_aliases_and_stop_at_a_provider_conflict() {
    let mut library = AxonDirectoryCatalog::default();
    let group = "id:tt1000001";
    let native = |id: &str, number| {
        let mut row = show_episode("Ridge", id, "History", 1, number, true);
        if let AxonCatalogRecord::TvSeriesEpisode {
            series_tvdb_id,
            series_imdb_url,
            ..
        } = &mut row
        {
            *series_tvdb_id = "42".into();
            if id.is_empty() {
                series_imdb_url.clear();
            }
        }
        row
    };
    library
        .entries
        .insert("a.mkv".into(), native("tt1000001", 1));
    library.entries.insert("z.mkv".into(), native("", 2));
    for i in 0..parallel::ROW_BATCH {
        let other = show_episode("Ridge", "tt1000003", "Drama", 1, i as u32 + 1, false);
        library.entries.insert(format!("m{i}.mkv"), other);
    }
    library.reindex_series();
    let keys = series_member_keys(&library.entries, &library.series_links, group);
    assert_eq!(keys, ["a.mkv", "z.mkv"]);
    assert!(apply_series_shelf(
        &mut library.entries,
        &keys,
        " Adventure "
    ));
    assert!(!apply_series_shelf(
        &mut library.entries,
        &keys,
        "Adventure"
    ));
    assert_eq!(
        library
            .entries
            .values()
            .filter(|row| !row.shelf_genre().is_empty())
            .count(),
        2
    );
    library
        .entries
        .insert("y.mkv".into(), native("tt1000002", 3));
    library.reindex_series();
    let keys = series_member_keys(&library.entries, &library.series_links, group);
    assert_eq!(keys, ["a.mkv"]);
    assert!(choose_shelf(&mut library, CoverTarget::Series(group), ""));
    assert_eq!(library.entries["z.mkv"].shelf_genre(), "Adventure");
    assert_eq!(library.entries["a.mkv"].shelf_genre(), "");
    assert!(library.entries["z.mkv"].is_watched());
    assert!(library.entries["z.mkv"].series_imdb_id().is_empty());
}

#[test]
fn long_series_keep_aliases_genres_and_episode_order_across_windows() {
    resources::worker_limit();
    let count = parallel::ROW_BATCH as u32 + 13;
    let mut library = AxonDirectoryCatalog::default();
    for n in 1..=count {
        let title = if n == count - 1 { "Alternate" } else { "Ridge" };
        let genre = if n == count - 2 {
            "Adventure, N/A"
        } else {
            "Drama"
        };
        let mut row = show_episode(title, "tt1000001", genre, 1, n, n < count - 3);
        if let AxonCatalogRecord::TvSeriesEpisode {
            episode_name,
            shelf_genre,
            ..
        } = &mut row
        {
            *shelf_genre = "Drama".into();
            if n == 3 {
                *episode_name = "Alternate".into();
            }
            if n == count {
                *episode_name = "Café".into();
            }
        }
        // Catalogue order runs opposite to playback order.
        library
            .entries
            .insert(format!("Ridge/{:05}.mkv", count - n), row);
    }
    let group = "id:tt1000001";
    let episodes = series_episodes(&library, group);
    assert_eq!(episodes.len(), count as usize);
    assert_eq!(episodes.last().unwrap().0, "Ridge/00000.mkv");
    assert_eq!(next_episode(&library, group).unwrap(), "Ridge/00003.mkv");
    let aliases = episode_search_matches(&library, group, "Alternate");
    assert_eq!(aliases.count, 2);
    assert!(aliases.target.is_none());
    assert_eq!(
        episode_search_matches(&library, group, "Adventure").count,
        1
    );
    assert_eq!(
        episode_search_target(&library, group, "CAFE\u{301}"),
        Some("Ridge/00000.mkv")
    );
    let picks = next_to_watch(&library, "", &Scope::ContinueWatching);
    assert_eq!(picks.len(), 1);
    assert_eq!(picks[0].video_key(), "Ridge/00003.mkv");
}

#[test]
fn a_standalone_title_needs_no_entries_for_hidden_collections() {
    let hidden = series_movie("Elsewhere", "2010", "815");
    let library = catalog(vec![
        ("a.mkv", hidden.clone()),
        ("b.mkv", named_movie("Anchor", "2018", "Adventure", "")),
        ("c.mkv", hidden),
    ]);
    for view in [TitleView::List, TitleView::Shelf, TitleView::Surprise] {
        let titles = project_titles(&library, "Anchor", &Scope::Everything, view, true);
        assert_eq!(titles.films.len(), 1);
        assert_eq!(titles.films[0].key, "b.mkv");
        assert!(titles.order.is_empty());
    }
}

#[test]
fn late_hidden_parts_change_visible_order_without_growing_the_sort_index() {
    resources::worker_limit();
    let mut library = AxonDirectoryCatalog::default();
    // A duplicate part in another folder forces a collection to use
    // local numbering. Put every duplicate beyond a full hidden window.
    let filler = series_movie("Elsewhere", "2000", "815");
    for i in 0..parallel::ROW_BATCH {
        library.entries.insert(format!("M/{i}.mkv"), filler.clone());
    }
    for i in 0..259 {
        let id = (10000 + i).to_string();
        for (folder, file, title) in [
            ("A", "Saga.1.mkv", "Earlier"),
            ("A", "Saga.2.mkv", "Anchor"),
            ("Z", "Other.2.mkv", "Duplicate"),
        ] {
            let mut row = series_movie(title, "2015", &id);
            row.set_raw_filename(file.into());
            library.entries.insert(format!("{folder}/{i}/{file}"), row);
        }
    }
    let scope = Scope::Everything;
    for view in [TitleView::Shelf, TitleView::List] {
        let titles = project_titles(&library, "Anchor", &scope, view, true);
        assert_eq!(titles.films.len(), 259);
        assert_eq!(titles.order.len(), 259);
        for i in 0..259 {
            let key = format!("A/{i}/Saga.2.mkv");
            let (group, part, _) = &titles.order[key.as_str()];
            assert_eq!(group, &format!("file:A/{i}/saga"));
            assert_eq!(*part, Some(2));
        }
    }
    let picks = next_to_watch(&library, "Anchor", &scope);
    assert_eq!(picks.len(), 259);
    assert!(
        picks
            .iter()
            .all(|pick| pick.video_key().ends_with("/Saga.1.mkv"))
    );
}

#[test]
fn surprise_me_matches_full_collection_order_across_batches_and_shelves() {
    resources::worker_limit();
    let mut lib = AxonDirectoryCatalog::default();
    let now = RECENTLY_ADDED_SECS + 300;
    // One large collection must span worker windows regardless of hash order.
    // Reverse the year and key ordering, then include ties and older films.
    for i in 0..parallel::ROW_BATCH + 29 {
        let mut row = series_movie(
            if i % 5 == 0 { "Café" } else { "Cafe\u{301}" },
            &format!("{}", 2024 - i % 12),
            "441",
        );
        row.set_raw_filename("Copy.mkv".into());
        row.set_watched(i % 3 == 0);
        row.set_added_unix_secs(if i % 7 == 0 { now } else { 1 });
        lib.entries.insert(format!("{i:05}/Copy.mkv"), row);
    }
    let mut needle = series_movie("Needle", "2000", "441");
    needle.set_shelf_genre("Drama".into());
    needle.set_raw_filename("Needle.mkv".into());
    needle.set_watched(true);
    needle.set_added_unix_secs(now);
    lib.entries.insert("Needle.mkv".into(), needle);
    lib.entries
        .insert("Hidden.mkv".into(), series_movie("Other", "1990", "991"));
    let ordered = lineups_for(movie_order(&lib));
    let recent = Scope::AllMovies {
        filter: BrowseFilter::RecentlyAdded { now },
    };
    for (scope, query) in [
        (Scope::Everything, "Needle"),
        (Scope::Everything, "Copy.mkv"),
        (movie_genre("Drama"), ""),
        (recent, "Needle"),
    ] {
        let &(key, _) = ordered["441"]
            .iter()
            .find(|(_, row)| !row.is_watched() && scope.admits(row))
            .unwrap();
        assert_eq!(
            next_to_watch(&lib, query, &scope),
            [NextUp::Movie(key.to_owned())],
            "{scope:?} {query}"
        );
    }
    assert!(next_to_watch(&lib, "Needle.mkv", &Scope::Everything).is_empty());
}

#[test]
fn surprise_pick_keeps_seed_order_with_multiple_copies_of_the_previous_choice() {
    let choices = ["a", "b", "a", "c", "a", "d"].map(|key| NextUp::Movie(key.into()));
    for seed in [0, 1, 2, 3, 14, 777, u64::MAX] {
        assert_eq!(
            surprise_pick(&choices, seed, Some(&choices[0])),
            Some(&choices[1 + 2 * (seed % 3) as usize])
        );
    }
    let same = [choices[0].clone(), choices[0].clone()];
    assert_eq!(surprise_pick(&same, 0, Some(&choices[0])), None);
}

#[test]
fn many_filtered_collections_keep_hidden_members_and_stable_ties() {
    resources::worker_limit();
    let mut library = AxonDirectoryCatalog::default();
    const COUNT: usize = 1371;
    for i in 1..=COUNT {
        let id = i.to_string();
        for (file, title, year) in [
            ("seen", format!("Needle {i:04}"), "2000"),
            ("z", "Zulu".to_owned(), "2001"),
            ("a", "Alpha".to_owned(), "2001"),
        ] {
            let mut film = series_movie(&title, year, &id);
            film.set_watched(file == "seen");
            film.set_raw_filename(format!("{file}.mkv"));
            library
                .entries
                .insert(format!("{:04}/{file}.mkv", COUNT - i), film);
        }
    }
    let picks = next_to_watch(&library, "Needle", &Scope::Everything);
    assert_eq!(picks.len(), COUNT);
    for (n, pick) in picks.iter().enumerate() {
        assert_eq!(pick.video_key(), format!("{:04}/a.mkv", COUNT - n - 1));
    }
    // A watched filename never redirects to another part of the collection.
    assert!(next_to_watch(&library, "seen.mkv", &Scope::Everything).is_empty());
    let view = build_shelf_view(&library, "", &Scope::Everything, SortMode::RatingHigh);
    let covers = &view.sections[0].shelves[0].covers;
    assert_eq!(covers.len(), COUNT * 3);
    // Equal ratings and titles still use the complete file key.
    for (i, cover) in covers.iter().take(COUNT).enumerate() {
        assert_eq!(cover.key, movie_cover_key(&format!("{i:04}/a.mkv")));
    }
}

#[test]
fn dated_show_outranks_its_watched_namesake_and_keeps_the_premiere() {
    for (title, bare) in [("Sherlock (2010)", "Sherlock"), ("24 [2010]", "24")] {
        let mut first = show_episode(title, "tt1000001", "Drama", 1, 1, true);
        let mut next = show_episode(title, "tt1000001", "Drama", 1, 2, false);
        for row in [&mut first, &mut next] {
            if let AxonCatalogRecord::TvSeriesEpisode { year_display, .. } = row {
                *year_display = "2010 - 2017".into();
            }
        }
        if let AxonCatalogRecord::TvSeriesEpisode { episode_name, .. } = &mut first {
            *episode_name = bare.into();
        }
        let lib = catalog(vec![("first.mkv", first), ("next.mkv", next)]);
        let run = format!("{bare} (2010 - 2017)");
        assert_eq!(movie_display_title(title, "2010 - 2017"), run);
        for query in [bare.to_uppercase(), format!("{bare} (2010)"), run] {
            for view in [TitleView::Shelf, TitleView::List] {
                let results = project_titles(&lib, &query, &Scope::Everything, view, false);
                assert_eq!(results.series[0].matches.count, 2, "{query}");
                assert!(results.series[0].matches.target.is_none(), "{query}");
            }
            let group = "id:tt1000001";
            assert_eq!(
                landing::series_action_target(&lib, group, &Scope::Everything, &query),
                Ok(None)
            );
            let next = next_to_watch(&lib, &query, &Scope::Everything);
            assert_eq!(next.len(), 1);
            assert_eq!(next[0].video_key(), "next.mkv");
        }
        let wrong = format!("{bare} (2017)");
        assert_eq!(
            episode_search_matches(&lib, "id:tt1000001", &wrong).count,
            0
        );
    }
    assert_eq!(movie_display_title("1917", "2019"), "1917 (2019)");
    assert_eq!(
        movie_display_title("River (2004)", "2020"),
        "River (2004) (2020)"
    );
}

#[test]
fn movie_accepts_the_whole_provider_spelling_but_not_a_hidden_date_fragment() {
    let mut row = named_movie("River [2004]", "2004", "Drama", "8");
    row.set_raw_filename("z.mkv".into());
    let lib = catalog(vec![("z.mkv", row)]);
    for (query, expected) in [
        ("RIVER [2004]", 1),
        ("River (2004)", 1),
        ("[2004]", 0),
        ("River [200", 0),
        ("River [2020]", 0),
    ] {
        for view in [TitleView::Shelf, TitleView::List] {
            let results = project_titles(&lib, query, &Scope::Everything, view, false);
            assert_eq!(results.films.len(), expected, "{query}");
        }
    }
}

fn check_search_views(lib: &AxonDirectoryCatalog, query: &str, expected: usize) {
    for view in [TitleView::Shelf, TitleView::List] {
        let results = project_titles(lib, query, &Scope::Everything, view, false);
        let episodes = results
            .series
            .iter()
            .map(|series| series.matches.count)
            .sum::<usize>();
        assert_eq!(results.films.len() + episodes, expected, "{query}");
    }
}

#[test]
fn corrected_premiere_overrides_old_episode_labels_and_filenames() {
    let mut first = show_episode("Meadow (2019)", "tt1000001", "Drama", 1, 1, true);
    first.set_raw_filename("Meadow [2019] S01E01.mkv".into());
    let mut next = show_episode("Meadow Hills [2024]", "tt1000001", "Drama", 1, 2, false);
    for (row, year, stamp) in [(&mut first, "2019", 100), (&mut next, "2024", 200)] {
        if let AxonCatalogRecord::TvSeriesEpisode {
            year_display,
            last_lookup_unix_secs,
            ..
        } = row
        {
            *year_display = year.into();
            *last_lookup_unix_secs = stamp;
        }
    }
    let mut movie = named_movie("Meadow", "2024", "Drama", "7");
    movie.set_raw_filename("Meadow (2019) BluRay.mkv".into());
    let lib = catalog(vec![
        ("first.mkv", first),
        ("next.mkv", next),
        ("film.mkv", movie),
    ]);
    assert_eq!(
        series_title(&lib, "id:tt1000001").as_deref(),
        Some("Meadow (2024)")
    );
    for query in ["Meadow [2019]", "Meadow (2019)"] {
        check_search_views(&lib, query, 0);
        assert!(next_to_watch(&lib, query, &Scope::Everything).is_empty());
    }
    check_search_views(&lib, "Meadow (2024)", 3);
    check_search_views(&lib, "Meadow Hills [2024]", 1);
    assert_eq!(
        episode_search_target(&lib, "id:tt1000001", "Meadow [2019] S01E01.mkv"),
        Some("first.mkv")
    );
}

#[test]
fn full_bracketed_premieres_survive_a_refresh_and_choose_the_right_title() {
    let mut remake = named_movie("River", "2021", "Drama", "8");
    remake.set_raw_filename("River (2004) BluRay.mkv".into());
    let mut first = show_episode("Baker’s Field", "tt1000001", "Drama", 1, 1, true);
    let mut next = show_episode("Baker’s Field", "tt1000001", "Drama", 1, 2, false);
    for row in [&mut first, &mut next] {
        if let AxonCatalogRecord::TvSeriesEpisode { year_display, .. } = row {
            *year_display = "2010 - 2018".into();
        }
    }
    if let AxonCatalogRecord::TvSeriesEpisode { episode_name, .. } = &mut first {
        *episode_name = "Baker's Field [2010]".into();
    }
    let lib = catalog(vec![
        ("original.mkv", named_movie("River", "2004", "Drama", "8")),
        ("other.mkv", named_movie("The River", "2004", "Drama", "8")),
        ("remake.mkv", remake),
        ("first.mkv", first),
        ("next.mkv", next),
    ]);
    for (query, expected) in [
        ("RIVER [2004]", 1),
        ("[2004]", 0),
        ("River [200", 0),
        ("River [2020]", 0),
        ("BAKER'S FIELD [2010]", 2),
        ("Baker’s Field [2018]", 0),
    ] {
        check_search_views(&lib, query, expected);
    }
    for (query, key) in [
        ("River [2004]", "original.mkv"),
        ("River (2004) BluRay.mkv", "remake.mkv"),
        ("Baker's Field [2010]", "next.mkv"),
    ] {
        let choices = next_to_watch(&lib, query, &Scope::Everything);
        assert_eq!(choices.len(), 1, "{query}");
        assert_eq!(choices[0].video_key(), key, "{query}");
    }
    assert_eq!(
        episode_search_target(&lib, "id:tt1000001", "Baker's Field [2010]"),
        None
    );
}

#[test]
fn title_search_keeps_unicode_and_dates_in_both_views() {
    for (title, year) in [
        ("Northern Lights", "2025"),
        ("D’Été", "2025"),
        ("River [2004]", "2004"),
        ("River (2004)", "2021"),
        ("Night", "1999 - Present"),
        ("Straße", "2000"),
    ] {
        let mut row = named_movie(title, year, "Drama", "8");
        row.set_raw_filename("z.mkv".into());
        let lib = catalog(vec![("z.mkv", row)]);
        let display = movie_display_title(title, year);
        for text in [
            "Lights",
            "Northern Lights (2025)",
            "Lights (20",
            "RIVER (2004)",
            "present",
            "Night",
            "D'Été",
            "strasse",
            "a much longer query",
        ] {
            let hit = title_search_key(&display).contains(&title_search_key(text));
            for view in [TitleView::Shelf, TitleView::List] {
                let matches = project_titles(&lib, text, &Scope::Everything, view, false);
                assert_eq!(matches.films.len(), usize::from(hit), "{title} / {text}");
            }
        }
    }
}

#[test]
fn a_tv_search_ignores_positions_without_changing_literal_movie_titles() {
    let lib = catalog(vec![
        (
            "movie.mkv",
            named_movie("Canvas 2x5", "2022", "Drama", "8.1"),
        ),
        (
            "show.mkv",
            show_episode("Signal Ridge", "tt1000001", "Drama", 2, 5, false),
        ),
    ]);
    for (query, expected) in [
        ("2x5", 1),
        ("Canvas 2x5", 1),
        ("S02E05", 0),
        ("Signal Ridge", 1),
    ] {
        let shelf = build_shelf_view(&lib, query, &Scope::Everything, SortMode::TitleAsc);
        assert_eq!(shelf.shown, expected, "{query}");
    }
    assert_eq!(episode_search_matches(&lib, "id:tt1000001", "2x5").count, 0);
}

#[test]
fn episode_title_search_uses_real_text_instead_of_the_formatted_row() {
    let mut ep = show_episode("Signal Ridge", "tt1000001", "Drama", 2, 5, false);
    if let AxonCatalogRecord::TvSeriesEpisode { episode_name, .. } = &mut ep {
        *episode_name = "Café 5".into();
    }
    ep.set_raw_filename("Source.mkv".into());
    let lib = catalog(vec![("Source.mkv", ep)]);
    let count = |query| episode_search_matches(&lib, "id:tt1000001", query).count;
    assert_eq!(count("CAFE\u{301} 5"), 1);
    assert_eq!(count("Café 5 · S02E05"), 0);
    assert_eq!(count("5"), 0);
    assert_eq!(count("S02E05"), 0);
    assert_eq!(count("Source.mkv"), 1);
}

fn movie_genre(genre: &str) -> Scope {
    Scope::MovieGenre {
        genre: genre.into(),
        filter: BrowseFilter::Any,
    }
}

fn tv_genre(genre: &str) -> Scope {
    Scope::TvGenre {
        genre: genre.into(),
        filter: BrowseFilter::Any,
    }
}

pub(crate) fn shelf(genres: &str) -> Option<String> {
    let list: Vec<&str> = genres.split(',').collect();
    shelf_for_genres(&list)
}

pub(crate) fn movie(genre: &str, chosen: &str) -> AxonCatalogRecord {
    AxonCatalogRecord::Movie {
        title: "T".into(),
        year: "2000".into(),
        imdb_id: "tt0000001".into(),
        imdb_url: String::new(),
        raw_filename: "t.mkv".into(),
        file_path: "/x/t.mkv".into(),
        watched: false,
        fingerprint: FileFingerprint::default(),
        details: ExtendedDetails {
            genre: genre.into(),
            ..ExtendedDetails::default()
        },
        manual_match: false,
        last_lookup_unix_secs: 0,
        shelf_genre: chosen.into(),
        tmdb_id: String::new(),
        omdb_pending: false,
        imdb_rated_unix_secs: 0,
        collection: String::new(),
        collection_tmdb_id: String::new(),
        collection_checked_unix_secs: 0,
        scores_checked_unix_secs: 0,
        added_unix_secs: 0,
    }
}

pub(crate) fn episode(genre: &str, chosen: &str) -> AxonCatalogRecord {
    AxonCatalogRecord::TvSeriesEpisode {
        show_name: "Show".into(),
        year_display: "2010".into(),
        series_imdb_id: "tt1000001".into(),
        series_imdb_url: String::new(),
        episode_name: "Ep".into(),
        season_number: Some(1),
        episode_number: 1,
        episode_imdb_id: String::new(),
        episode_imdb_url: String::new(),
        raw_filename: "s.mkv".into(),
        file_path: "/x/s.mkv".into(),
        watched: false,
        fingerprint: FileFingerprint::default(),
        details: ExtendedDetails {
            genre: genre.into(),
            ..ExtendedDetails::default()
        },
        manual_match: false,
        last_lookup_unix_secs: 0,
        shelf_genre: chosen.into(),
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

#[test]
fn the_most_specific_genre_wins() {
    assert_eq!(shelf("Action, Sci-Fi").as_deref(), Some("Sci-Fi")); // The Matrix
    assert_eq!(
        shelf("Action, Adventure, Sci-Fi").as_deref(),
        Some("Sci-Fi")
    );
    assert_eq!(shelf("Crime, Drama").as_deref(), Some("Crime")); // The Godfather
    assert_eq!(shelf("Action, Crime, Drama").as_deref(), Some("Action")); // The Dark Knight
    assert_eq!(shelf("Crime, Drama, Thriller").as_deref(), Some("Thriller"));
    assert_eq!(
        shelf("Animation, Adventure, Comedy").as_deref(),
        Some("Animation")
    );
    assert_eq!(shelf("Drama, War").as_deref(), Some("War"));
    assert_eq!(shelf("Comedy, Family").as_deref(), Some("Family"));
    assert_eq!(shelf("Drama, Western").as_deref(), Some("Western"));
    assert_eq!(
        shelf("Biography, Drama, History").as_deref(),
        Some("Biography")
    );
    assert_eq!(shelf("Drama").as_deref(), Some("Drama"));
    // Formats beat everything else.
    assert_eq!(
        shelf("Adventure, Game-Show, Reality-TV").as_deref(),
        Some("Reality-TV")
    );
    assert_eq!(
        shelf("Documentary, History").as_deref(),
        Some("Documentary")
    );
}

#[test]
fn unknown_genres_rank_last_and_keep_their_spelling() {
    assert_eq!(shelf("Mockumentary, Comedy").as_deref(), Some("Comedy"));
    assert_eq!(
        shelf("Mockumentary, Tokusatsu").as_deref(),
        Some("Mockumentary")
    );
    assert_eq!(shelf("action, SCI-FI").as_deref(), Some("Sci-Fi"));
    assert_eq!(shelf(""), None);
    assert_eq!(shelf(" , "), None);
}

#[test]
fn unicode_genres_share_one_shelf_sidebar_filter_and_chooser_entry() {
    let library = catalog(vec![
        ("first.mkv", movie("Épopée", "")),
        ("second.mkv", movie("", "épopée")),
    ]);
    let counts = sidebar_genres(&library, 0);
    assert_eq!(counts.all.movies, vec![("Épopée".to_string(), 2)]);
    let view = build_shelf_view(&library, "", &movie_genre("ÉPOPÉE"), SortMode::TitleAsc);
    assert_eq!(view.shown, 2);
    assert_eq!(shelf_names(&view, 0), ["Épopée"]);
    let episodes = [episode("Épopée", ""), episode("épopée", "")];
    assert_eq!(series_genres(&episodes), ["Épopée"]);
    let choices = shelf_choices(&["Épopée", "épopée"], "ÉPOPÉE");
    assert_eq!(choices.selected, 1);
    assert_eq!(
        choices
            .values
            .iter()
            .filter(|v| same_genre(v, "Épopée"))
            .count(),
        1
    );
    assert!(!same_genre("Épopée", "Epopee"));
}

#[test]
fn greek_sigma_filters_and_groups_the_same_genre_that_search_finds() {
    let library = catalog(vec![
        ("first.mkv", movie("ΧΟΡΟΣ", "")),
        ("second.mkv", movie("", "χοροσ")),
    ]);
    let counts = sidebar_genres(&library, 0);
    assert_eq!(counts.all.movies, vec![("ΧΟΡΟΣ".to_owned(), 2)]);
    let view = build_shelf_view(&library, "χορος", &movie_genre("χορος"), SortMode::TitleAsc);
    assert_eq!(view.shown, 2);
    assert_eq!(shelf_names(&view, 0), ["ΧΟΡΟΣ"]);
}

#[test]
fn a_chosen_shelf_wins_and_titles_without_genres_are_unsorted() {
    assert_eq!(shelf_of(&movie("Action, Sci-Fi", "")), "Sci-Fi");
    assert_eq!(shelf_of(&movie("Action, Sci-Fi", "action")), "Action");
    assert_eq!(shelf_of(&movie("", "")), UNSORTED_SHELF);
}

#[test]
fn a_series_uses_all_of_its_episodes_genres_or_its_chosen_shelf() {
    let eps = [episode("Drama", ""), episode("Drama, Sci-Fi", "")];
    let first = "S01E01.mkv".to_string();
    let second = "S01E02.mkv".to_string();
    assert_eq!(
        series_shelf(&[(&first, &eps[0]), (&second, &eps[1])]),
        "Sci-Fi"
    );
    let chosen = [episode("Drama", ""), episode("Drama, Sci-Fi", "Drama")];
    assert_eq!(
        series_shelf(&[(&first, &chosen[0]), (&second, &chosen[1])]),
        "Drama"
    );
    let none = [episode("", "")];
    assert_eq!(series_shelf(&[(&first, &none[0])]), UNSORTED_SHELF);
}

#[test]
fn a_series_and_its_chooser_agree_even_if_a_trailer_has_a_manual_shelf() {
    let regular_key = "TV/North Road S01E01.mkv".to_string();
    let trailer_key = "TV/Extras/North Road.mkv".to_string();
    let mut regular = episode("Drama", "");
    regular.set_file_path("Extras/TV/North Road S01E01.mkv".into());
    let extra = episode("Animation", "Fantasy");
    let film = (&regular_key, &regular);
    let clip = (&trailer_key, &extra);
    for rows in [[film, clip], [clip, film]] {
        assert_eq!(series_shelf(&rows), "Drama");
        let choices = choices_for_episodes(&rows).unwrap();
        assert_eq!(choices.labels[0], "Automatic (Drama)");
        assert_eq!(choices.selected, 0);
    }
    assert_eq!(series_shelf(&[clip]), "Fantasy");
}

#[test]
fn provider_placeholders_are_not_shelves_and_do_not_mask_valid_genres() {
    for missing in [
        "N/A, Unsorted",
        r"\N",
        "Drama\n",
        " , N/a, unsorted, \u{0001}",
    ] {
        let row = movie(missing, "");
        assert!(scores::missing_genre(missing));
        assert_eq!(shelf_of(&row), UNSORTED_SHELF);
        assert!(row.genres().is_empty());
        assert!(genre_text(&row).is_empty());
    }
    let row = movie(r"Unsorted, \N, Comedy, n/a", "");
    assert_eq!(row.genres(), ["Comedy"]);
    assert_eq!(shelf_of(&row), "Comedy");
    assert_eq!(genre_text(&row), "Comedy");
    assert_eq!(shelf_of(&movie("N/A", "Custom")), "Custom");
}

pub(crate) fn catalog(entries: Vec<(&str, AxonCatalogRecord)>) -> AxonDirectoryCatalog {
    AxonDirectoryCatalog {
        entries: entries
            .into_iter()
            .map(|(key, record)| (key.to_string(), record))
            .collect(),
        ..AxonDirectoryCatalog::default()
    }
}

pub(crate) fn named_movie(title: &str, year: &str, genre: &str, rating: &str) -> AxonCatalogRecord {
    let mut record = movie(genre, "");
    if let AxonCatalogRecord::Movie {
        title: t,
        year: y,
        imdb_url,
        details,
        ..
    } = &mut record
    {
        *t = title.into();
        *y = year.into();
        *imdb_url = "https://www.imdb.com/title/tt0000001/".into();
        details.imdb_rating = rating.into();
    }
    record
}

/// A file OMDb could not identify: no IMDb ID, link or genres.
fn unmatched(title: &str) -> AxonCatalogRecord {
    let mut record = movie("", "");
    if let AxonCatalogRecord::Movie {
        title: t,
        year,
        imdb_id,
        ..
    } = &mut record
    {
        *t = title.into();
        year.clear();
        imdb_id.clear();
    }
    record
}

pub(crate) fn show_episode(
    show: &str,
    series_id: &str,
    genre: &str,
    season: u32,
    number: u32,
    watched: bool,
) -> AxonCatalogRecord {
    let mut record = episode(genre, "");
    if let AxonCatalogRecord::TvSeriesEpisode {
        show_name,
        series_imdb_id,
        series_imdb_url,
        season_number,
        episode_number,
        episode_name,
        watched: w,
        ..
    } = &mut record
    {
        *show_name = show.into();
        *series_imdb_id = series_id.into();
        *series_imdb_url = format!("https://www.imdb.com/title/{series_id}/");
        *season_number = Some(season);
        *episode_number = number;
        *episode_name = format!("Episode {number}");
        *w = watched;
    }
    record
}

pub(crate) fn library() -> AxonDirectoryCatalog {
    let episode = |n: u32, watched: bool| {
        show_episode(
            "Breaking Bad",
            "tt0903747",
            "Crime, Drama, Thriller",
            1,
            n,
            watched,
        )
    };
    catalog(vec![
        (
            "m/matrix.mkv",
            named_movie("The Matrix", "1999", "Action, Sci-Fi", "8.7"),
        ),
        (
            "m/godfather.mkv",
            named_movie("The Godfather", "1972", "Crime, Drama", "9.2"),
        ),
        (
            "m/blade.mkv",
            named_movie("Blade Runner", "1982", "Action, Drama, Sci-Fi", "8.1"),
        ),
        (
            "m/arrival.mkv",
            named_movie("Arrival", "2016", "Drama, Mystery, Sci-Fi", "7.9"),
        ),
        (
            "m/alien.mkv",
            named_movie("Alien", "1979", "Horror, Sci-Fi", "8.5"),
        ),
        ("m/home.mkv", unmatched("Home Video")),
        ("tv/bb1.mkv", episode(1, true)),
        ("tv/bb2.mkv", episode(2, false)),
        ("tv/bb3.mkv", episode(3, false)),
        (
            "tv/office.mkv",
            show_episode("The Office", "tt0386676", "Comedy", 2, 1, true),
        ),
    ])
}

#[test]
fn codes_cannot_create_a_result_or_a_surprise_pick() {
    let mut ep = show_episode("Signal Ridge", "tt1000001", "Drama", 2, 5, false);
    ep.set_raw_filename("Signal.Ridge.S02E05.mkv".into());
    let lib = catalog(vec![("a.mkv", ep)]);
    for text in [
        "S02E05",
        "[S02E05]",
        "02x05",
        "2x5",
        "Episode 5",
        "5",
        "S02",
        "E05",
        "Season 2 Episode 5",
        "Signal Ridge [S2E5]",
        "Signal Ridge 2x5",
        "S02E05 Crime",
    ] {
        assert_eq!(
            episode_search_matches(&lib, "id:tt1000001", text).count,
            0,
            "{text}"
        );
        assert!(
            next_to_watch(&lib, text, &Scope::Everything).is_empty(),
            "{text}"
        );
    }
    for text in [
        "Signal Ridge",
        "Signal.Ridge.S02E05.mkv",
        "Signal.Ridge",
        "Drama",
    ] {
        assert_eq!(
            next_to_watch(&lib, text, &Scope::Everything).len(),
            1,
            "{text}"
        );
    }
}

#[test]
fn episode_search_reveals_the_first_copy_matching_the_query() {
    let mut first = show_episode("Signal Ridge", "tt1000001", "Drama", 2, 5, false);
    first.set_raw_filename("First.mkv".into());
    let mut second = first.clone();
    second.set_raw_filename("Blu_Ray.mkv".into());
    let lib = catalog(vec![("a.mkv", first), ("b.mkv", second)]);
    let found = |query: &str| episode_search_target(&lib, "id:tt1000001", query);
    assert_eq!(found("First.mkv"), Some("a.mkv"));
    assert_eq!(found("Blu_Ray.mkv"), Some("b.mkv"));
    assert_eq!(found("blu_ray"), Some("b.mkv"));
    assert_eq!(found("S2E5 Another"), None);
}

#[test]
fn episode_titles_and_filenames_reveal_the_matching_copy_and_saved_position() {
    let first = show_episode("Signal Ridge", "tt1000001", "Drama", 1, 1, false);
    let mut found = show_episode("Signal Ridge", "tt1000001", "Drama", 2, 5, false);
    if let AxonCatalogRecord::TvSeriesEpisode { episode_name, .. } = &mut found {
        *episode_name = "North Shore".into();
    }
    found.set_raw_filename("North.Release.HEVC".into());
    let lib = catalog(vec![("a", first), ("b", found)]);
    for query in [
        "North Shore",
        "Shore",
        "north.release",
        "North.Release.HEVC",
    ] {
        let view = build_shelf_view(&lib, query, &Scope::Everything, SortMode::TitleAsc);
        let cover = &view.sections[0].shelves[0].covers[0];
        assert_eq!(view.shown, 1, "{query}");
        assert!(cover.matched_episode);
        assert_eq!(cover.next, "S02E05 · North Shore");
        assert_eq!(
            landing::series_landing(&lib, "id:tt1000001", &Scope::Everything, query),
            ("Season 2".into(), Some("b".into()))
        );
        assert_eq!(
            next_to_watch(&lib, query, &Scope::Everything)[0].video_key(),
            "b"
        );
    }
    for query in ["Signal Ridge", "Drama", "Signal Ridge (2010)"] {
        let view = build_shelf_view(&lib, query, &Scope::Everything, SortMode::TitleAsc);
        let cover = &view.sections[0].shelves[0].covers[0];
        assert!(!cover.matched_episode);
        assert!(cover.next.is_empty());
        assert_eq!(
            next_to_watch(&lib, query, &Scope::Everything)[0].video_key(),
            "a"
        );
    }
    assert_eq!(
        episode_search_matches(&lib, "id:tt1000001", "S2E50").count,
        0
    );
}

#[test]
fn surprise_me_respects_the_search_even_when_only_other_episodes_are_unwatched() {
    let mut earlier = show_episode("Signal Ridge", "tt1000001", "Drama", 1, 1, false);
    earlier.set_raw_filename("Earlier.mkv".into());
    let mut watched = show_episode("Signal Ridge", "tt1000001", "Drama", 2, 5, true);
    if let AxonCatalogRecord::TvSeriesEpisode { episode_name, .. } = &mut watched {
        *episode_name = "The Ferry".into();
    }
    watched.set_raw_filename("Original.mkv".into());
    let mut alternative = watched.clone();
    alternative.set_watched(false);
    alternative.set_raw_filename("Extended.mkv".into());
    let mut lib = catalog(vec![("a", earlier), ("b", watched), ("c", alternative)]);
    let group = "id:tt1000001";
    let query = "The Ferry";
    let result = episode_search_matches(&lib, group, query);
    assert_eq!(result.count, 2);
    assert_eq!(result.target.unwrap().0, "b");
    assert_eq!(result.unwatched.map(String::as_str), Some("c"));
    assert_eq!(
        next_to_watch(&lib, query, &Scope::Everything)[0].video_key(),
        "c"
    );
    for watched_query in ["Original", "Original.mkv"] {
        assert!(next_to_watch(&lib, watched_query, &Scope::Everything).is_empty());
    }
    lib.entries.get_mut("c").unwrap().set_watched(true);
    assert!(next_to_watch(&lib, query, &Scope::Everything).is_empty());
    assert_eq!(
        next_to_watch(&lib, "", &Scope::ContinueWatching)[0].video_key(),
        "a"
    );
    lib.entries.insert(
        "d".into(),
        show_episode("Lost", "tt0411008", "Drama", 2, 5, false),
    );
    assert!(next_to_watch(&lib, "S2E5", &Scope::Everything).is_empty());
    let choices = next_to_watch(&lib, "Lost", &Scope::Everything);
    assert_eq!(choices.len(), 1);
    assert_eq!(choices[0].video_key(), "d");
}

#[test]
fn matching_copies_remain_eligible_without_redirecting_to_a_partial_title() {
    let make = |season: u32, name: &str, file: &str, watched| {
        let mut row = show_episode("Signal Ridge", "tt1000001", "Drama", season, 1, watched);
        if let AxonCatalogRecord::TvSeriesEpisode { episode_name, .. } = &mut row {
            *episode_name = name.into();
        }
        row.set_raw_filename(file.into());
        row
    };
    let mut lib = catalog(vec![
        (
            "a",
            make(1, "North Shore Revisited", "North Shore 1.mkv", false),
        ),
        ("b", make(2, "North Shore", "North.mkv", true)),
        ("c", make(2, "NORTH SHORE", "Alternate.mkv", false)),
        (
            "d",
            make(3, "Return to North Shore", "North Shore 2.mkv", false),
        ),
    ]);
    let group = "id:tt1000001";
    let hits = episode_search_matches(&lib, group, "  NORTH shore ");
    assert_eq!(hits.count, 4);
    assert_eq!(hits.target.unwrap().0, "b");
    assert_eq!(hits.unwatched.map(String::as_str), Some("c"));
    assert_eq!(
        next_to_watch(&lib, "North Shore", &Scope::Everything)[0].video_key(),
        "c"
    );
    lib.entries.get_mut("c").unwrap().set_watched(true);
    assert!(next_to_watch(&lib, "North Shore", &Scope::Everything).is_empty());
    // An exact file takes priority even if another episode has the
    // same text in its title and appears earlier in the season.
    lib.entries
        .insert("e".into(), make(1, "North.mkv", "Early.mkv", false));
    assert_eq!(episode_search_target(&lib, group, "North.mkv"), Some("b"));
    assert!(next_to_watch(&lib, "North.mkv", &Scope::Everything).is_empty());
}

#[test]
fn a_filename_used_as_a_series_caption_does_not_select_the_whole_series() {
    let mut first = show_episode("", "tt1000001", "Drama", 1, 1, true);
    first.set_raw_filename("First.mkv".into());
    let mut second = show_episode("", "tt1000001", "Drama", 1, 2, false);
    second.set_raw_filename("Second.mkv".into());
    let lib = catalog(vec![("a", first), ("b", second)]);
    let group = "id:tt1000001";
    for query in ["First", "First.mkv"] {
        let hits = episode_search_matches(&lib, group, query);
        assert_eq!(hits.count, 1);
        assert_eq!(hits.target.unwrap().0, "a");
        assert!(next_to_watch(&lib, query, &Scope::Everything).is_empty());
    }
    assert_eq!(
        episode_search_matches(&lib, group, "First.mkv (2010)").count,
        2
    );
    assert_eq!(episode_search_target(&lib, group, "Second.mkv"), Some("b"));
}

#[test]
fn numeric_video_extensions_identify_files_without_matching_another_shows_suffix() {
    for filename in ["S02E05.264", "S02E05.x265", "Ep02v2.HEVC", "2x5.wtv"] {
        let mut real = show_episode("Valley", "tt1000001", "Drama", 1, 4, false);
        real.set_raw_filename(filename.into());
        let mut other = show_episode("North", "tt1000002", "Drama", 2, 5, false);
        other.set_raw_filename(format!("North.{filename}"));
        let lib = catalog(vec![("a", real), ("b", other)]);
        let picks = next_to_watch(&lib, filename, &Scope::Everything);
        assert_eq!(picks.len(), 1, "{filename}");
        assert_eq!(picks[0].video_key(), "a");
        assert_eq!(
            landing::series_landing(&lib, "id:tt1000001", &Scope::Everything, filename),
            ("Season 1".into(), Some("a".into()))
        );
    }
}

#[test]
fn a_pasted_filename_wins_over_a_partial_hit_and_uses_the_episode_label() {
    let mut earlier = show_episode("Signal Ridge", "tt1000001", "Drama", 1, 1, false);
    earlier.set_raw_filename("True North.mkv".into());
    let mut exact = show_episode("Signal Ridge", "tt1000001", "Drama", 0, 9, true);
    exact.set_raw_filename("North.mkv".into());
    if let AxonCatalogRecord::TvSeriesEpisode { episode_name, .. } = &mut exact {
        *episode_name = "N/A".into();
    }
    let lib = catalog(vec![("a", earlier), ("b", exact)]);
    let result = episode_search_matches(&lib, "id:tt1000001", " NORTH.MKV ");
    assert_eq!(result.count, 1);
    assert_eq!(
        episode_search_matches(&lib, "id:tt1000001", "North").count,
        2
    );
    assert_eq!(result.target.unwrap().0, "b");
    assert_eq!(
        episode_result_line(result.target, &series_episodes(&lib, "id:tt1000001")),
        "S00E09"
    );
    assert_eq!(result.unwatched, None);
    assert!(next_to_watch(&lib, "North.mkv", &Scope::Everything).is_empty());
    assert_eq!(
        episode_search_target(&lib, "id:tt1000001", "North"),
        Some("a")
    );
}

#[test]
fn show_navigation_only_requests_a_row_for_an_episode_or_continue_watching() {
    let mut lib = library();
    lib.entries
        .get_mut("tv/bb3.mkv")
        .unwrap()
        .set_raw_filename("Third.mkv".into());
    let group = "id:tt0903747";
    let landing = |scope, query| landing::series_landing(&lib, group, &scope, query);
    assert_eq!(
        landing(Scope::ContinueWatching, ""),
        ("Season 1".into(), Some("tv/bb2.mkv".into()))
    );
    assert_eq!(
        landing(Scope::Everything, "Third.mkv"),
        ("Season 1".into(), Some("tv/bb3.mkv".into()))
    );
    assert_eq!(
        landing(Scope::Everything, "Breaking Bad"),
        (String::new(), None)
    );
    assert_eq!(landing(Scope::Everything, "S2E5"), (String::new(), None));
}

#[test]
fn only_a_matching_title_or_filename_can_open_a_specific_episode() {
    let mut lib = library();
    let group = "id:tt0903747";
    let mut misleading = show_episode("Breaking Bad", "tt0903747", "Crime", 1, 50, false);
    misleading.set_raw_filename("Wrong.S02E05.mkv".into());
    lib.entries.insert("wrong.mkv".into(), misleading);
    for season in [0, 2] {
        let mut ep = show_episode("Breaking Bad", "tt0903747", "Crime", season, 5, false);
        ep.set_raw_filename(format!("Breaking.Bad.S{season:02}E05.mkv"));
        lib.entries.insert(format!("season-{season}.mkv"), ep);
    }
    for query in [
        "S2E5",
        "S02E05",
        "Breaking Bad 02x05",
        "2x5 Episode 5",
        "BREAKING BAD Season 2 Episode 5",
        "Crime S02E05",
        "S00E05",
    ] {
        assert_eq!(episode_search_target(&lib, group, query), None, "{query}");
    }
    assert_eq!(
        episode_search_target(&lib, group, "Breaking.Bad.S00E05.mkv"),
        Some("season-0.mkv")
    );
    // The literal file opens on its saved position, not the number in its name.
    assert_eq!(
        landing::series_landing(&lib, group, &Scope::Everything, "Wrong.S02E05.mkv"),
        ("Season 1".into(), Some("wrong.mkv".into()))
    );
    for query in [
        "",
        "Breaking Bad",
        "Wrong S2E5",
        "S2E5 Episode 3",
        "S2E50",
        "S2E5E6",
    ] {
        assert_eq!(episode_search_target(&lib, group, query), None, "{query}");
    }
}

fn shelf_names(view: &ShelfView, section: usize) -> Vec<&str> {
    view.sections[section]
        .shelves
        .iter()
        .map(|s| s.genre.as_str())
        .collect()
}

fn titles(shelf: &Shelf) -> Vec<&str> {
    shelf.covers.iter().map(|c| c.title.as_str()).collect()
}

#[test]
fn movies_and_shows_have_their_own_sections_and_each_title_is_on_one_shelf() {
    let view = build_shelf_view(&library(), "", &Scope::Everything, SortMode::TitleAsc);
    assert_eq!(view.sections.len(), 2);
    assert_eq!(view.sections[0].title, "Movies");
    assert_eq!(view.sections[1].title, "Television");
    // Alphabetical, Unsorted last. The Matrix is on Sci-Fi only (not Action), and Alien on
    // Horror only (horror ranks above science fiction).
    assert_eq!(
        shelf_names(&view, 0),
        ["Crime", "Horror", "Sci-Fi", UNSORTED_SHELF]
    );
    assert_eq!(
        titles(&view.sections[0].shelves[2]),
        ["Arrival", "Blade Runner", "The Matrix"]
    );
    assert_eq!(titles(&view.sections[0].shelves[1]), ["Alien"]);
    let covers: usize = view.sections[0]
        .shelves
        .iter()
        .map(|s| s.covers.len())
        .sum();
    assert_eq!(covers, 6, "every movie exactly once");
    // A series is one cover, on the shelf of its most specific genre.
    assert_eq!(shelf_names(&view, 1), ["Comedy", "Thriller"]);
    let bb = &view.sections[1].shelves[1].covers[0];
    assert_eq!(bb.title, "Breaking Bad");
    assert!(bb.is_series);
    assert_eq!(bb.key, series_cover_key("id:tt0903747"));
    assert_eq!(bb.caption, "2010 · 3 ep");
    assert_eq!(bb.progress, "1/3");
    assert!(!bb.watched);
    let office = &view.sections[1].shelves[0].covers[0];
    assert!(office.watched);
    assert_eq!(office.progress, "");
    assert_eq!(office.caption, "2010 · 1 ep");
    assert_eq!(view.shown, 10);
}

#[test]
fn remakes_get_years_even_when_providers_use_different_apostrophes() {
    let mut catalog = AxonDirectoryCatalog::default();
    for (key, title, id, year) in [
        ("old", "Baker’s Field", "tt1000001", "1985"),
        ("new", "Baker's Field", "tt1000002", "2024"),
    ] {
        let mut episode = show_episode(title, id, "Drama", 1, 1, false);
        if let AxonCatalogRecord::TvSeriesEpisode { year_display, .. } = &mut episode {
            *year_display = year.into();
        }
        catalog.entries.insert(key.into(), episode);
    }
    catalog.reindex_series();
    for term in ["", "Baker’s Field", "Baker's Field"] {
        let view = build_shelf_view(&catalog, term, &Scope::Everything, SortMode::YearNewest);
        let covers = &view.sections[0].shelves[0].covers;
        assert_eq!(covers.len(), 2);
        assert_eq!(covers[0].label_year, Some(2024));
        assert_eq!(covers[1].label_year, Some(1985));
        assert_eq!(covers[1].title, "Baker’s Field");
    }
}

#[test]
fn covers_carry_what_the_shelf_shows() {
    let view = build_shelf_view(&library(), "", &Scope::Everything, SortMode::TitleAsc);
    let matrix = &view.sections[0].shelves[2].covers[2];
    assert_eq!(matrix.key, movie_cover_key("m/matrix.mkv"));
    assert_eq!(matrix.caption, "1999 · ★ 8.7");
    assert_eq!(matrix.poster_imdb_id, "tt0000001");
    let home = &view.sections[0].shelves[3].covers[0];
    assert_eq!(home.title, "Home Video");
    assert_eq!(home.caption, "");
    assert_eq!(home.poster_imdb_id, "", "no way to a poster");
    assert_eq!(movie_caption("Unknown", "7.1"), "★ 7.1");
    assert_eq!(movie_caption("2001", ""), "2001");
    // The context menu's link, named for its site as an info page names it; a movie nothing
    // identified has it greyed out. (This series has only its IMDb page.)
    assert_eq!((matrix.link_label, matrix.has_link), ("Open on IMDb", true));
    assert_eq!((home.link_label, home.has_link), ("Open on IMDb", false));
    let bb = &view.sections[1].shelves[1].covers[0];
    assert_eq!((bb.link_label, bb.has_link), ("Open on IMDb", true));
}

#[test]
fn continue_watching_skips_tagged_clips_and_finds_named_episodes_in_both_folders() {
    let mut library = AxonDirectoryCatalog::default();
    let group = "id:tt1000001";
    let first = "Show/Season 1/01 - Pilot.mkv";
    let next = "Show/Show.S01E02 - The Trailer.mkv";
    let last = "Show/Season 2/01 - A Free Sample.mkv";
    for (key, season, number, title) in [
        (first, 1, 1, "Pilot"),
        ("Show/Show.S01E01.trailer.1080p.WEB-DL.mkv", 1, 1, "Pilot"),
        (
            "Show/Season 1/Show.1x02.SAMPLE.720p.mkv",
            1,
            2,
            "The Trailer",
        ),
        (next, 1, 2, "The Trailer"),
        ("Show/Show.S02E01-teaser.2160p.mkv", 2, 1, "A Free Sample"),
        (last, 2, 1, "A Free Sample"),
    ] {
        let mut row = show_episode("Show", "tt1000001", "Drama", season, number, key == first);
        if let AxonCatalogRecord::TvSeriesEpisode { episode_name, .. } = &mut row {
            *episode_name = title.into();
        }
        library.entries.insert(key.into(), row);
    }
    library.reindex_series();
    let scope = Scope::ContinueWatching;
    for (expected, progress) in [(next, "1/3"), (last, "2/3")] {
        assert_eq!(next_episode(&library, group).unwrap(), expected);
        assert_eq!(
            landing::series_action_target(&library, group, &scope, ""),
            Ok(Some(expected))
        );
        let view = build_shelf_view(&library, "", &scope, SortMode::TitleAsc);
        assert_eq!(view.sections[0].shelves[0].covers[0].progress, progress);
        library.entries.get_mut(expected).unwrap().set_watched(true);
    }
    assert_eq!(partly_watched_count(&library), 0);
    assert_eq!(next_episode(&library, group).unwrap(), first);
}

#[test]
fn a_series_plays_its_next_episode_and_reveals_the_folder_holding_it() {
    let mut lib = library();
    // Breaking Bad: episodes 1 (watched), 2 and 3 of season 1, in "tv/"; a special too.
    let special = show_episode(
        "Breaking Bad",
        "tt0903747",
        "Crime, Drama, Thriller",
        0,
        1,
        false,
    );
    lib.entries.insert("tv/extras/bb0.mkv".to_string(), special);
    let group = "id:tt0903747";
    // The first one not watched, a season's before a special.
    assert_eq!(
        next_episode(&lib, group).map(String::as_str),
        Some("tv/bb2.mkv")
    );
    for key in ["tv/bb2.mkv", "tv/bb3.mkv"] {
        lib.entries.get_mut(key).unwrap().set_watched(true);
    }
    assert_eq!(
        next_episode(&lib, group).map(String::as_str),
        Some("tv/extras/bb0.mkv"),
        "the special, once the seasons are watched"
    );
    lib.entries
        .get_mut("tv/extras/bb0.mkv")
        .unwrap()
        .set_watched(true);
    assert_eq!(
        next_episode(&lib, group).map(String::as_str),
        Some("tv/bb1.mkv"),
        "all watched: the first episode"
    );
    // The deepest folder every episode is in.
    assert_eq!(series_folder(&lib, group).as_deref(), Some("tv"));
    lib.entries
        .insert("bb4.mkv".to_string(), lib.entries["tv/bb3.mkv"].clone());
    assert_eq!(
        series_folder(&lib, group).as_deref(),
        Some(""),
        "spread across the library: its own folder"
    );
    assert_eq!(series_folder(&lib, "id:tt0000000"), None);
    assert_eq!(next_episode(&lib, "id:tt0000000"), None);
    // Named as its row is, for Fix Match.
    assert_eq!(
        series_title(&lib, group).as_deref(),
        Some("Breaking Bad (2010)")
    );
    assert_eq!(series_title(&lib, "id:tt0000000"), None);
}

#[test]
fn a_genre_shows_its_titles_only_and_search_reaches_everything() {
    let lib = library();
    let sci_fi = build_shelf_view(&lib, "", &movie_genre("Sci-Fi"), SortMode::TitleAsc);
    assert_eq!(sci_fi.sections.len(), 1);
    assert_eq!(sci_fi.sections[0].title, "Movies");
    assert_eq!(shelf_names(&sci_fi, 0), ["Sci-Fi"]);
    assert_eq!(
        titles(&sci_fi.sections[0].shelves[0]),
        ["Arrival", "Blade Runner", "The Matrix"]
    );
    assert_eq!(sci_fi.shown, 3);

    // A Television genre: its series, each one cover; the videos shown are its episodes.
    let thriller = build_shelf_view(&lib, "", &tv_genre("Thriller"), SortMode::TitleAsc);
    assert_eq!(thriller.sections.len(), 1);
    assert_eq!(thriller.sections[0].title, "Television");
    assert_eq!(titles(&thriller.sections[0].shelves[0]), ["Breaking Bad"]);
    assert_eq!(thriller.shown, 3);
    // Movies' Thriller and Television's Thriller are different shelves.
    assert!(
        build_shelf_view(&lib, "", &movie_genre("Thriller"), SortMode::TitleAsc)
            .sections
            .is_empty()
    );

    // Nothing chosen: nothing built.
    assert_eq!(
        build_shelf_view(&lib, "", &Scope::Nothing, SortMode::TitleAsc),
        ShelfView::default()
    );

    // Unwatched › Television › Thriller: a partly watched series stays, as one cover that
    // still describes the whole series; its unwatched episodes are what is shown.
    let unwatched_tv = Scope::TvGenre {
        genre: "Thriller".into(),
        filter: BrowseFilter::Unwatched,
    };
    let unwatched = build_shelf_view(&lib, "", &unwatched_tv, SortMode::TitleAsc);
    assert_eq!(titles(&unwatched.sections[0].shelves[0]), ["Breaking Bad"]);
    assert_eq!(
        unwatched.sections[0].shelves[0].covers[0].caption,
        "2010 · 3 ep"
    );
    assert_eq!(unwatched.shown, 2);
    // A fully watched series is not under Unwatched.
    let watched_comedy = Scope::TvGenre {
        genre: "Comedy".into(),
        filter: BrowseFilter::Unwatched,
    };
    assert!(
        build_shelf_view(&lib, "", &watched_comedy, SortMode::TitleAsc)
            .sections
            .is_empty()
    );
    // Watched › Television › Thriller: the partly watched series is there too, its watched
    // episode what is shown; and the fully watched series under Comedy.
    let watched_tv = Scope::TvGenre {
        genre: "Thriller".into(),
        filter: BrowseFilter::Watched,
    };
    let watched = build_shelf_view(&lib, "", &watched_tv, SortMode::TitleAsc);
    assert_eq!(titles(&watched.sections[0].shelves[0]), ["Breaking Bad"]);
    assert_eq!(
        watched.sections[0].shelves[0].covers[0].caption,
        "2010 · 3 ep"
    );
    assert_eq!(watched.shown, 1);
    let all_watched_tv = build_shelf_view(
        &lib,
        "",
        &Scope::AllTv {
            filter: BrowseFilter::Watched,
        },
        SortMode::TitleAsc,
    );
    assert_eq!(shelf_names(&all_watched_tv, 0), ["Comedy", "Thriller"]);
    // Unwatched › Movies › Sci-Fi: the films not watched; Watched › Movies › Sci-Fi, the
    // one watched (none until it is).
    let mut seen = library();
    seen.entries
        .get_mut("m/matrix.mkv")
        .unwrap()
        .set_watched(true);
    let unwatched_sci_fi = Scope::MovieGenre {
        genre: "Sci-Fi".into(),
        filter: BrowseFilter::Unwatched,
    };
    let films = build_shelf_view(&seen, "", &unwatched_sci_fi, SortMode::TitleAsc);
    assert_eq!(
        titles(&films.sections[0].shelves[0]),
        ["Arrival", "Blade Runner"]
    );
    let watched_sci_fi = Scope::MovieGenre {
        genre: "Sci-Fi".into(),
        filter: BrowseFilter::Watched,
    };
    let films = build_shelf_view(&seen, "", &watched_sci_fi, SortMode::TitleAsc);
    assert_eq!(titles(&films.sections[0].shelves[0]), ["The Matrix"]);
    assert!(
        build_shelf_view(&lib, "", &watched_sci_fi, SortMode::TitleAsc)
            .sections
            .is_empty()
    );

    // Unmatched: only the home video has no IMDb link.
    let unmatched = build_shelf_view(&lib, "", &Scope::Unmatched, SortMode::TitleAsc);
    assert_eq!(unmatched.sections.len(), 1);
    assert_eq!(titles(&unmatched.sections[0].shelves[0]), ["Home Video"]);

    // The generated position cannot bring a show into a cross-genre search.
    let by_number = build_shelf_view(&lib, "episode 2", &Scope::Everything, SortMode::TitleAsc);
    assert_eq!(by_number.shown, 0);
    assert!(by_number.sections.is_empty());

    // A real filename still finds the show and just the corresponding episode.
    let mut lib = lib;
    lib.entries
        .get_mut("tv/bb2.mkv")
        .unwrap()
        .set_raw_filename("BB.S01E02.mkv".into());
    let search = build_shelf_view(
        &lib,
        "bb.s01e02.mkv",
        &Scope::Everything,
        SortMode::TitleAsc,
    );
    assert_eq!(search.sections.len(), 1);
    assert_eq!(
        search.sections[0].shelves[0].covers[0].title,
        "Breaking Bad"
    );
    assert_eq!(search.shown, 1);
    let by_genre = build_shelf_view(&lib, "sci-fi", &Scope::Everything, SortMode::TitleAsc);
    assert_eq!(by_genre.shown, 4);
    assert!(
        build_shelf_view(&lib, "zzz", &Scope::Everything, SortMode::TitleAsc)
            .sections
            .is_empty()
    );
}

#[test]
fn the_sidebars_choice_and_the_search_decide_the_scope() {
    assert_eq!(Scope::from_ui(0, "", 0, "", 0), Scope::Nothing);
    assert_eq!(
        Scope::from_ui(1, "", 0, "", 0),
        Scope::Nothing,
        "Movies open, no genre yet"
    );
    assert_eq!(Scope::from_ui(1, "Action", 0, "", 0), movie_genre("Action"));
    assert_eq!(Scope::from_ui(2, "Comedy", 0, "", 0), tv_genre("Comedy"));
    assert_eq!(
        Scope::from_ui(2, "Comedy", 1, "", 0),
        Scope::TvGenre {
            genre: "Comedy".into(),
            filter: BrowseFilter::Unwatched
        }
    );
    assert_eq!(
        Scope::from_ui(1, "Action", 2, "", 0),
        Scope::MovieGenre {
            genre: "Action".into(),
            filter: BrowseFilter::Watched
        }
    );
    assert_eq!(Scope::from_ui(4, "", 0, "", 0), Scope::Unmatched);
    assert_eq!(Scope::from_ui(7, "", 0, "", 0), Scope::ContinueWatching);
    assert_eq!(Scope::ContinueWatching.title(), "Continue Watching");
    assert_eq!(Scope::ContinueWatching.headings(), Headings::Genres);
    // What a view under Unwatched or Watched and Continue Watching hold changes with what
    // is watched.
    assert!(Scope::from_ui(2, "Comedy", 1, "", 0).follows_watched());
    assert!(Scope::from_ui(5, "", 1, "", 0).follows_watched());
    assert!(Scope::from_ui(2, "Comedy", 2, "", 0).follows_watched());
    assert!(Scope::from_ui(6, "", 2, "", 0).follows_watched());
    assert!(Scope::ContinueWatching.follows_watched());
    assert!(!Scope::from_ui(2, "Comedy", 0, "", 0).follows_watched());
    assert!(!Scope::from_ui(5, "", 1, "matrix", 0).follows_watched());
    assert!(!Scope::Unmatched.follows_watched());
    // The old combined Recently Added tab is no longer a view.
    assert_eq!(Scope::from_ui(8, "", 0, "", 0), Scope::Nothing);
    for (tab, genre, expected) in [
        (1, "Comedy", "Recently Added › Movies › Comedy"),
        (2, "Drama", "Recently Added › Television › Drama"),
        (5, "", "Recently Added › Movies › All"),
        (6, "", "Recently Added › Television › All"),
    ] {
        let recent = Scope::from_ui(tab, genre, 3, "", 1_800_000_000);
        assert!(recent.is_recent());
        assert!(!recent.follows_watched());
        assert_eq!(recent.title(), expected);
        assert_eq!(
            recent.headings(),
            if tab <= 2 {
                Headings::None
            } else {
                Headings::Genres
            }
        );
        let search = Scope::from_ui(tab, genre, 3, "matrix", 1_800_000_000);
        assert_eq!(search, Scope::Everything);
        assert!(!search.is_recent());
    }
    // Searching reaches the whole library, whatever is chosen.
    assert_eq!(
        Scope::from_ui(1, "Action", 1, "matrix", 0),
        Scope::Everything
    );
    assert_eq!(Scope::from_ui(0, "", 0, "matrix", 0), Scope::Everything);
    assert_eq!(Scope::from_ui(4, "", 0, "matrix", 0), Scope::Everything);
    assert_eq!(
        Scope::from_ui(1, "Action", 0, "  ", 0),
        movie_genre("Action")
    );

    assert_eq!(movie_genre("Action").title(), "Movies › Action");
    assert_eq!(tv_genre("Comedy").title(), "Television › Comedy");
    assert_eq!(
        Scope::from_ui(1, "Action", 1, "", 0).title(),
        "Unwatched › Movies › Action"
    );
    assert_eq!(
        Scope::from_ui(2, "Comedy", 2, "", 0).title(),
        "Watched › Television › Comedy"
    );
    assert_eq!(Scope::Everything.title(), "Search results");
    assert_eq!(Scope::Nothing.title(), "");
    assert!(tv_genre("Comedy").is_genre());
    assert!(!Scope::Unmatched.is_genre());

    // All, the first entry under Movies and Television (and under Unwatched and Watched).
    assert_eq!(
        Scope::from_ui(5, "", 0, "", 0),
        Scope::AllMovies {
            filter: BrowseFilter::Any
        }
    );
    assert_eq!(
        Scope::from_ui(6, "", 1, "", 0),
        Scope::AllTv {
            filter: BrowseFilter::Unwatched
        }
    );
    assert_eq!(
        Scope::from_ui(5, "", 2, "", 0),
        Scope::AllMovies {
            filter: BrowseFilter::Watched
        }
    );
    assert_eq!(Scope::from_ui(5, "", 0, "alien", 0), Scope::Everything);
    assert_eq!(
        Scope::AllMovies {
            filter: BrowseFilter::Any
        }
        .title(),
        "Movies › All"
    );
    assert_eq!(
        Scope::AllTv {
            filter: BrowseFilter::Unwatched
        }
        .title(),
        "Unwatched › Television › All"
    );
    assert_eq!(
        Scope::AllMovies {
            filter: BrowseFilter::Watched
        }
        .title(),
        "Watched › Movies › All"
    );
    assert_eq!(movie_genre("Action").headings(), Headings::None);
    assert_eq!(
        Scope::AllTv {
            filter: BrowseFilter::Any
        }
        .headings(),
        Headings::Genres
    );
    assert_eq!(Scope::Unmatched.headings(), Headings::SectionsAndGenres);
}

#[test]
fn watched_and_unwatched_open_eligible_seasons_and_never_suggest_a_watched_result() {
    let group = "id:tt1000001";
    let mut lib = catalog(vec![
        (
            "first.mkv",
            show_episode("Signals", "tt1000001", "Drama", 1, 1, true),
        ),
        (
            "second.mkv",
            show_episode("Signals", "tt1000001", "Drama", 2, 1, false),
        ),
    ]);
    let seen = Scope::from_ui(6, "", 2, "", 10);
    let left = Scope::from_ui(2, "Drama", 1, "", 10);
    for (scope, tab, key) in [
        (&seen, "Season 1", "first.mkv"),
        (&left, "Season 2", "second.mkv"),
    ] {
        assert_eq!(
            landing::series_landing(&lib, group, scope, ""),
            (tab.into(), Some(key.into()))
        );
        assert_eq!(
            landing::series_action_target(&lib, group, scope, ""),
            Ok(Some(key))
        );
    }
    assert!(next_to_watch(&lib, "", &seen).is_empty());
    assert_eq!(next_to_watch(&lib, "", &left)[0].video_key(), "second.mkv");
    lib.entries.get_mut("first.mkv").unwrap().set_watched(false);
    lib.entries.get_mut("second.mkv").unwrap().set_watched(true);
    assert_eq!(
        landing::series_action_target(&lib, group, &seen, ""),
        Ok(Some("second.mkv"))
    );
    assert_eq!(
        landing::series_action_target(&lib, group, &left, ""),
        Ok(Some("first.mkv"))
    );
    let other = Scope::from_ui(2, "Horror", 1, "", 10);
    assert!(landing::series_action_target(&lib, group, &other, "").is_err());
}

#[test]
fn surprise_me_respects_recent_and_watched_filters_in_a_movie_collection() {
    let now = 1_800_000_000;
    let mut first = series_movie("Harbour", "2000", "84");
    first.set_added_unix_secs(now - RECENTLY_ADDED_SECS - 1);
    let mut second = series_movie("Harbour II", "2005", "84");
    second.set_added_unix_secs(now - 2);
    let mut lib = catalog(vec![("first.mkv", first), ("second.mkv", second)]);
    let recent = Scope::from_ui(5, "", 3, "", now);
    assert_eq!(
        next_to_watch(&lib, "", &recent),
        [NextUp::Movie("second.mkv".into())]
    );
    lib.entries.get_mut("second.mkv").unwrap().set_watched(true);
    assert!(next_to_watch(&lib, "", &recent).is_empty());
    let seen = Scope::from_ui(5, "", 2, "", now);
    assert!(next_to_watch(&lib, "", &seen).is_empty());
}

#[test]
fn recently_added_shows_what_a_scan_added_in_the_last_30_days() {
    const NOW: u64 = 1_800_000_000;
    const DAY: u64 = 24 * 60 * 60;
    let mut library = library();
    for (key, added) in [
        ("m/matrix.mkv", NOW - DAY),
        // Thirty days ago to the second: still in.
        ("m/alien.mkv", NOW - 30 * DAY),
        ("m/arrival.mkv", NOW - 31 * DAY),
        ("m/home.mkv", NOW - 2 * DAY),
        ("tv/bb3.mkv", NOW - 3 * DAY),
        ("tv/office.mkv", NOW - 40 * DAY),
    ] {
        library
            .entries
            .get_mut(key)
            .unwrap()
            .set_added_unix_secs(added);
    }
    // The Godfather, Blade Runner, and two Breaking Bad episodes were catalogued before
    // KinoChest kept the date: never recent.
    let movies = Scope::from_ui(5, "", 3, "", NOW);
    let tv = Scope::from_ui(6, "", 3, "", NOW);
    let films = build_shelf_view(&library, "", &movies, SortMode::TitleAsc);
    let shows = build_shelf_view(&library, "", &tv, SortMode::TitleAsc);
    assert_eq!((films.sections.len(), shows.sections.len()), (1, 1));
    assert_eq!(
        films.sections[0]
            .shelves
            .iter()
            .flat_map(titles)
            .collect::<Vec<_>>(),
        ["Alien", "The Matrix", "Home Video"]
    );
    assert_eq!(titles(&shows.sections[0].shelves[0]), ["Breaking Bad"]);
    assert_eq!((films.shown, shows.shown), (3, 1));
    let show = &shows.sections[0].shelves[0].covers[0];
    assert_eq!(
        (show.caption.as_str(), show.progress.as_str()),
        ("2010 · 3 ep", "1/3")
    );
    let counts = |now| {
        let s = sidebar_genres(&library, now);
        (
            GenreCounts::total(&s.recent.movies),
            GenreCounts::total(&s.recent.television),
        )
    };
    assert_eq!(counts(NOW), (3, 1));
    let state = sidebar_genres(&library, NOW).window;
    assert!(!state.needs_refresh(NOW));
    assert!(state.needs_refresh(NOW + 1));
    assert_eq!(counts(NOW + 2 * DAY), (2, 1));
    assert_eq!(counts(NOW + RECENTLY_ADDED_SECS), (0, 0));
}

#[test]
fn recently_added_refreshes_only_the_media_type_that_changed() {
    let mut catalog = library();
    let now = RECENTLY_ADDED_SECS + 100;
    let movies = Scope::from_ui(5, "", 3, "", now);
    let tv = Scope::from_ui(2, "Drama", 3, "", now);
    let check = |state: RecentWindow, at, film, episode| {
        assert_eq!(state.needs_refresh(at), film || episode);
        assert_eq!(state.view_needs_refresh(&movies, at), film);
        assert_eq!(state.view_needs_refresh(&tv, at), episode);
        for other in [
            Scope::Everything,
            Scope::Nothing,
            Scope::from_ui(6, "", 2, "", now),
        ] {
            assert!(!state.view_needs_refresh(&other, at));
        }
    };
    // An episode leaves while another from the same show stays.
    for (key, added) in [
        ("tv/bb3.mkv", 100),
        ("tv/bb2.mkv", now),
        ("m/matrix.mkv", 101),
    ] {
        catalog
            .entries
            .get_mut(key)
            .unwrap()
            .set_added_unix_secs(added);
    }
    let first = sidebar_genres(&catalog, now);
    check(first.window, now, false, false);
    check(first.window, now + 1, false, true);
    let next = sidebar_genres(&catalog, now + 1);
    assert_eq!(next.recent.television, first.recent.television);
    check(next.window, now + 2, true, false);
    check(next.window, now, true, true);
    // A future episode can enter in the very second a movie leaves.
    catalog
        .entries
        .get_mut("tv/bb3.mkv")
        .unwrap()
        .set_added_unix_secs(now + 2);
    check(
        sidebar_genres(&catalog, now + 1).window,
        now + 2,
        true,
        true,
    );
}

#[test]
fn recently_added_tracks_future_dates_clock_rollbacks_and_timestamp_limits() {
    let mut library = library();
    let key = "m/matrix.mkv";
    library.entries.get_mut(key).unwrap().set_added_unix_secs(1);
    let at = |catalog: &AxonDirectoryCatalog, now, expected| {
        let snapshot = sidebar_genres(catalog, now);
        assert_eq!(GenreCounts::total(&snapshot.recent.movies), expected);
        assert!(snapshot.recent.television.is_empty());
        snapshot.window
    };
    let before = at(&library, 0, 0);
    assert!(before.needs_refresh(1));
    let entered = at(&library, 1, 1);
    assert!(entered.needs_refresh(0));
    assert!(!entered.needs_refresh(1 + RECENTLY_ADDED_SECS));
    assert!(entered.needs_refresh(2 + RECENTLY_ADDED_SECS));
    let expired = at(&library, 2 + RECENTLY_ADDED_SECS, 0);
    assert!(!expired.needs_refresh(u64::MAX));
    assert!(expired.needs_refresh(1 + RECENTLY_ADDED_SECS));

    library
        .entries
        .get_mut(key)
        .unwrap()
        .set_added_unix_secs(u64::MAX);
    let future = at(&library, 1, 0);
    assert!(!future.needs_refresh(u64::MAX - 1));
    assert!(future.needs_refresh(u64::MAX));
    let last = at(&library, u64::MAX, 1);
    assert!(!last.needs_refresh(u64::MAX));
}

#[test]
fn all_shows_every_title_of_its_section_a_shelf_per_genre() {
    let lib = library();
    let none = HashSet::new();
    let movies = build_shelf_view(
        &lib,
        "",
        &Scope::AllMovies {
            filter: BrowseFilter::Any,
        },
        SortMode::TitleAsc,
    );
    assert_eq!(movies.shown, 6);
    // Each genre's heading over its covers; no section heading (the title names it).
    assert_eq!(
        outline(&layout_items(&movies, 2, &none, Headings::Genres)),
        [
            "G Crime",
            "C The Godfather",
            "G Horror",
            "C Alien",
            "G Sci-Fi",
            "C Arrival|Blade Runner",
            "C The Matrix",
            "G Unsorted",
            "C Home Video",
        ]
    );
    let shows = build_shelf_view(
        &lib,
        "",
        &Scope::AllTv {
            filter: BrowseFilter::Any,
        },
        SortMode::TitleAsc,
    );
    assert_eq!(
        outline(&layout_items(&shows, 4, &none, Headings::Genres)),
        ["G Comedy", "C The Office", "G Thriller", "C Breaking Bad"]
    );

    // Under Unwatched: what is left to watch.
    let mut lib = lib;
    lib.entries
        .get_mut("m/godfather.mkv")
        .unwrap()
        .set_watched(true);
    let left = build_shelf_view(
        &lib,
        "",
        &Scope::AllMovies {
            filter: BrowseFilter::Unwatched,
        },
        SortMode::TitleAsc,
    );
    assert_eq!(shelf_names(&left, 0), ["Horror", "Sci-Fi", UNSORTED_SHELF]);
    assert_eq!(left.shown, 5);
}

fn series_summaries(
    catalog: &AxonDirectoryCatalog,
    window: &mut RecentWindow,
) -> HashMap<String, SeriesSummary> {
    let mut groups = HashMap::<String, (Vec<_>, bool)>::new();
    visit_episodes(catalog, |group, key, record| {
        let (episodes, recent) = groups.entry(group).or_default();
        episodes.push((key, record));
        *recent |= window.observe(record);
    });
    groups
        .into_iter()
        .map(|(group, (mut episodes, recent))| (group, SeriesSummary::of(&mut episodes, recent)))
        .collect()
}

#[test]
fn the_sidebar_lists_each_sections_genres_with_their_counts() {
    let mut lib = library();
    let counts = sidebar_genres(&lib, 0).all;
    assert_eq!(
        counts.movies,
        [
            ("Crime".to_string(), 1),
            ("Horror".to_string(), 1),
            ("Sci-Fi".to_string(), 3),
            (UNSORTED_SHELF.to_string(), 1)
        ]
    );
    // Series are counted once, however many of their episodes are in the library.
    assert_eq!(
        counts.television,
        [("Comedy".to_string(), 1), ("Thriller".to_string(), 1)]
    );
    // A chosen genre counts where the title now is.
    lib.entries
        .get_mut("m/matrix.mkv")
        .unwrap()
        .set_shelf_genre("Action".into());
    let moved = sidebar_genres(&lib, 0).all;
    assert_eq!(moved.movies[0], ("Action".to_string(), 1));
    assert_eq!(moved.movies[3], ("Sci-Fi".to_string(), 2));
    assert_eq!(
        sidebar_genres(&AxonDirectoryCatalog::default(), 0),
        SidebarGenres::default()
    );
    assert_eq!(
        series_summaries(&lib, &mut RecentWindow::default())["id:tt0903747"].shelf,
        "Thriller"
    );
    assert_eq!(GenreCounts::total(&moved.movies), 6);
}

#[test]
fn under_unwatched_only_what_is_left_to_watch_is_counted() {
    let mut lib = library();
    lib.entries
        .get_mut("m/godfather.mkv")
        .unwrap()
        .set_watched(true);
    let genres = sidebar_genres(&lib, 0);
    assert_eq!(genres.of(BrowseFilter::Any), &genres.all);
    let left = genres.of(BrowseFilter::Unwatched);
    // The Godfather was Crime's only movie: Crime is not listed under Unwatched.
    assert_eq!(
        left.movies,
        [
            ("Horror".to_string(), 1),
            ("Sci-Fi".to_string(), 3),
            (UNSORTED_SHELF.to_string(), 1)
        ]
    );
    // The Office is fully watched; Breaking Bad has two episodes to go.
    assert_eq!(left.television, [("Thriller".to_string(), 1)]);
    // Both are still listed under Television, as is Crime under Movies.
    assert_eq!(genres.all.television.len(), 2);
    assert_eq!(genres.all.movies[0], ("Crime".to_string(), 1));
    let summaries = series_summaries(&lib, &mut RecentWindow::default());
    assert!(summaries["id:tt0386676"].all_watched);
    assert!(!summaries["id:tt0903747"].all_watched);
}

#[test]
fn under_watched_only_what_is_watched_is_counted() {
    let mut lib = library();
    lib.entries
        .get_mut("m/godfather.mkv")
        .unwrap()
        .set_watched(true);
    let genres = sidebar_genres(&lib, 0);
    let seen = genres.of(BrowseFilter::Watched);
    assert_eq!(seen, &genres.watched);
    // The Godfather is the only movie watched.
    assert_eq!(seen.movies, [("Crime".to_string(), 1)]);
    // The Office is fully watched, and Breaking Bad has an episode watched: both count.
    assert_eq!(
        seen.television,
        [("Comedy".to_string(), 1), ("Thriller".to_string(), 1)]
    );
    // Nothing watched: Watched lists no genre.
    let fresh = library_with_nothing_watched();
    assert_eq!(sidebar_genres(&fresh, 0).watched, GenreCounts::default());
    let summaries = series_summaries(&lib, &mut RecentWindow::default());
    assert!(summaries["id:tt0386676"].any_watched);
    assert!(summaries["id:tt0903747"].any_watched);
    assert!(!series_summaries(&fresh, &mut RecentWindow::default())["id:tt0903747"].any_watched);
}

/// [`library`] with every watched mark taken off.
fn library_with_nothing_watched() -> AxonDirectoryCatalog {
    let mut lib = library();
    for record in lib.entries.values_mut() {
        record.set_watched(false);
    }
    lib
}

#[test]
fn covers_follow_the_sort_order_within_each_shelf() {
    let lib = library();
    let order = |sort| {
        let view = build_shelf_view(&lib, "", &movie_genre("Sci-Fi"), sort);
        titles(&view.sections[0].shelves[0])
            .into_iter()
            .map(str::to_string)
            .collect::<Vec<_>>()
    };
    assert_eq!(
        order(SortMode::TitleAsc),
        ["Arrival", "Blade Runner", "The Matrix"]
    );
    assert_eq!(
        order(SortMode::TitleDesc),
        ["The Matrix", "Blade Runner", "Arrival"]
    );
    assert_eq!(
        order(SortMode::YearNewest),
        ["Arrival", "The Matrix", "Blade Runner"]
    );
    assert_eq!(
        order(SortMode::YearOldest),
        ["Blade Runner", "The Matrix", "Arrival"]
    );
    assert_eq!(
        order(SortMode::RatingHigh),
        ["The Matrix", "Blade Runner", "Arrival"]
    );
}

/// A movie of a series of movies (TMDB's collection ID; empty for none).
pub(crate) fn series_movie(title: &str, year: &str, series: &str) -> AxonCatalogRecord {
    let mut record = named_movie(title, year, "Adventure", "7.0");
    record.set_collection(series, "", 1);
    record
}

/// Five fictional movies in one collection in the order a folder
/// lists them, with movies of no series whose titles sort before, among and after theirs.
fn pines() -> AxonDirectoryCatalog {
    catalog(vec![
        (
            "m/p3.mkv",
            series_movie("Pines of the North: At Day's End", "2007", "295"),
        ),
        (
            "m/p2.mkv",
            series_movie("Pines of the North: Dawn's Hill", "2006", "295"),
        ),
        (
            "m/p5.mkv",
            series_movie("Pines of the North: Deep Forest", "2017", "295"),
        ),
        (
            "m/p4.mkv",
            series_movie("Pines of the North: On Distant Shores", "2011", "295"),
        ),
        (
            "m/p1.mkv",
            series_movie("Pines of the North: The Winter Crossing", "2003", "295"),
        ),
        (
            "m/scenes.mkv",
            series_movie("Pines of the North: Behind the Scenes", "2008", ""),
        ),
        ("m/pi.mkv", series_movie("Pi", "1998", "")),
        ("m/pitch.mkv", series_movie("Pitch Black", "2000", "")),
    ])
}

/// The years of a shelf's covers, in order.
pub(crate) fn years(shelf: &Shelf) -> Vec<u32> {
    shelf.covers.iter().map(|c| c.year).collect()
}

#[test]
fn a_series_of_movies_sits_together_in_release_order_where_its_first_title_would() {
    let lib = pines();
    let order = |sort| {
        let view = build_shelf_view(&lib, "", &movie_genre("Adventure"), sort);
        years(&view.sections[0].shelves[0])
    };
    // Pi, the series (from The Winter Crossing to Deep Forest), Behind
    // the Scenes, Pitch Black; Z to A turns the shelf round, the series still oldest first.
    assert_eq!(
        order(SortMode::TitleAsc),
        [1998, 2003, 2006, 2007, 2011, 2017, 2008, 2000]
    );
    assert_eq!(
        order(SortMode::TitleDesc),
        [2000, 2008, 2003, 2006, 2007, 2011, 2017, 1998]
    );
    // A sort by year or by rating knows no series.
    assert_eq!(
        order(SortMode::YearNewest),
        [2017, 2011, 2008, 2007, 2006, 2003, 2000, 1998]
    );
    assert_eq!(
        order(SortMode::YearOldest),
        [1998, 2000, 2003, 2006, 2007, 2008, 2011, 2017]
    );
    let view = build_shelf_view(&lib, "", &movie_genre("Adventure"), SortMode::TitleAsc);
    assert_eq!(
        titles(&view.sections[0].shelves[0])[1],
        "Pines of the North: The Winter Crossing"
    );
}

#[test]
fn a_series_split_across_shelves_sits_on_each_where_its_first_title_there_would() {
    let mut lib = pines();
    lib.entries
        .get_mut("m/p3.mkv")
        .unwrap()
        .set_shelf_genre("Fantasy".into());
    let view = build_shelf_view(&lib, "", &Scope::Everything, SortMode::TitleAsc);
    assert_eq!(shelf_names(&view, 0), ["Adventure", "Fantasy"]);
    // Without At Day's End, the series' first title is Dawn's Hill: Behind the Scenes
    // comes before it now.
    assert_eq!(
        years(&view.sections[0].shelves[0]),
        [1998, 2008, 2003, 2006, 2011, 2017, 2000]
    );
    assert_eq!(years(&view.sections[0].shelves[1]), [2007]);
}

#[test]
fn a_series_whose_files_are_all_numbered_goes_in_their_order() {
    // The nine Star Wars movies (TMDB's collection 10), their files numbered as the story
    // goes, both ways; Spaceballs and Stardust (of no series) sort before and after them.
    let star_wars = [
        (
            "StarWars.1.mkv",
            "Star Wars: Episode I - The Phantom Menace",
            "1999",
        ),
        (
            "StarWars.Part2.mkv",
            "Star Wars: Episode II - Attack of the Clones",
            "2002",
        ),
        (
            "StarWars.3.mkv",
            "Star Wars: Episode III - Revenge of the Sith",
            "2005",
        ),
        (
            "StarWars.Part4.mkv",
            "Star Wars: Episode IV - A New Hope",
            "1977",
        ),
        (
            "StarWars.5.mkv",
            "Star Wars: Episode V - The Empire Strikes Back",
            "1980",
        ),
        (
            "StarWars.Part6.mkv",
            "Star Wars: Episode VI - Return of the Jedi",
            "1983",
        ),
        (
            "StarWars.7.mkv",
            "Star Wars: Episode VII - The Force Awakens",
            "2015",
        ),
        (
            "StarWars.Part8.mkv",
            "Star Wars: Episode VIII - The Last Jedi",
            "2017",
        ),
        (
            "StarWars.9.mkv",
            "Star Wars: Episode IX - The Rise of Skywalker",
            "2019",
        ),
    ];
    // The library with the first `numbered` of them numbered, the rest named by their titles,
    // all in one folder, or each in a folder of its own.
    let library_in = |numbered: usize, own_folders: bool| {
        let keys: Vec<String> = star_wars
            .iter()
            .enumerate()
            .map(|(i, (file, ..))| {
                if own_folders {
                    format!("sw{i}/{file}")
                } else {
                    format!("sw/{file}")
                }
            })
            .collect();
        let mut entries: Vec<(String, AxonCatalogRecord)> = star_wars
            .iter()
            .zip(keys)
            .enumerate()
            .map(|(i, ((file, title, year), key))| {
                let mut record = series_movie(title, year, "10");
                if i < numbered {
                    record.set_raw_filename(file.to_string());
                } else {
                    record.set_raw_filename(format!("{title}.mkv"));
                }
                (key, record)
            })
            .collect();
        entries.push((
            "m/spaceballs.mkv".into(),
            series_movie("Spaceballs", "1987", ""),
        ));
        entries.push((
            "m/stardust.mkv".into(),
            series_movie("Stardust", "2007", ""),
        ));
        catalog(
            entries
                .iter()
                .map(|(key, record)| (key.as_str(), record.clone()))
                .collect(),
        )
    };
    let library = |numbered: usize| library_in(numbered, false);
    let order = |lib: &AxonDirectoryCatalog, sort| {
        let view = build_shelf_view(lib, "", &movie_genre("Adventure"), sort);
        years(&view.sections[0].shelves[0])
    };
    let numbered = library(9);
    let story = [
        1987, 1999, 2002, 2005, 1977, 1980, 1983, 2015, 2017, 2019, 2007,
    ];
    assert_eq!(order(&numbered, SortMode::TitleAsc), story);
    // Z to A turns the shelf round; the series keeps its files' order.
    assert_eq!(
        order(&numbered, SortMode::TitleDesc),
        [
            2007, 1999, 2002, 2005, 1977, 1980, 1983, 2015, 2017, 2019, 1987
        ]
    );
    // A sort by year knows no series, numbered or not.
    assert_eq!(
        order(&numbered, SortMode::YearOldest),
        [
            1977, 1980, 1983, 1987, 1999, 2002, 2005, 2007, 2015, 2017, 2019
        ]
    );
    // One file without its number: the other eight, numbered in one folder, still go by their
    // numbers, and it goes by its own title (just after them).
    assert_eq!(
        order(&library(8), SortMode::TitleAsc),
        [
            1987, 1999, 2002, 2005, 1977, 1980, 1983, 2015, 2017, 2019, 2007
        ]
    );
    // Each in a folder of its own, the files are numbered in no folder together: TMDB's
    // series goes by their numbers while all of them have one, else in release order.
    assert_eq!(order(&library_in(9, true), SortMode::TitleAsc), story);
    assert_eq!(
        order(&library_in(8, true), SortMode::TitleAsc),
        [
            1987, 1977, 1980, 1983, 1999, 2002, 2005, 2015, 2017, 2019, 2007
        ]
    );
    // A number alone in its folder under its name orders nothing: Spaceballs and Stardust go
    // by title.
    let mut lone = numbered.clone();
    lone.entries
        .get_mut("m/stardust.mkv")
        .unwrap()
        .set_raw_filename("Stardust.1.mkv".into());
    lone.entries
        .get_mut("m/spaceballs.mkv")
        .unwrap()
        .set_raw_filename("Spaceballs.2.mkv".into());
    assert_eq!(order(&lone, SortMode::TitleAsc), story);
}

#[test]
fn conflicting_numbering_keeps_local_movie_series_separate() {
    for (id, outside) in [
        ("", "two/Saga.2.mkv"),
        ("43", "two/Saga.2.mkv"),
        ("42", "two/Saga.1.mkv"),
    ] {
        let mut lib = AxonDirectoryCatalog::default();
        for (key, collection) in [
            ("one/Saga.1.mkv", "42"),
            ("one/Saga.3.mkv", id),
            (outside, "42"),
        ] {
            let mut film = series_movie("Saga", "", collection);
            film.set_raw_filename(key.rsplit('/').next().unwrap().into());
            lib.entries.insert(key.into(), film);
        }
        let lineups = movie_series_lineups(&lib);
        assert_eq!(lineups.len(), 2);
        assert_eq!(lineups["42"], [outside]);
        assert_eq!(
            lineups["file:one/saga"],
            ["one/Saga.1.mkv", "one/Saga.3.mkv"]
        );
    }
}

#[test]
fn files_numbered_under_one_name_in_one_folder_are_a_series_without_tmdb() {
    // A numbered collection: five files numbered under one name, and no
    // series from TMDB (no token, or not asked yet); Pi and Pitch Black around them.
    let folder = "Pines of the North 1-5 Collection 2003-2017 1080p BluRay HEVC x265 5.1 BONE";
    let pines = [
        ("3", "Pines of the North: At Day's End", "2007"),
        ("2", "Pines of the North: Dawn's Hill", "2006"),
        ("5", "Pines of the North: Deep Forest", "2017"),
        ("4", "Pines of the North: On Distant Shores", "2011"),
        ("1", "Pines of the North: The Winter Crossing", "2003"),
    ];
    let keys: Vec<String> = pines
        .iter()
        .map(|(n, ..)| format!("{folder}/Pines of the North {n}.mkv"))
        .collect();
    let library = |folders: &dyn Fn(usize) -> String| {
        let mut entries: Vec<(String, AxonCatalogRecord)> = pines
            .iter()
            .enumerate()
            .map(|(i, (n, title, year))| {
                let mut record = series_movie(title, year, "");
                record.set_raw_filename(format!("Pines of the North {n}.mkv"));
                (format!("{}/Pines of the North {n}.mkv", folders(i)), record)
            })
            .collect();
        entries.push(("m/pi.mkv".into(), series_movie("Pi", "1998", "")));
        entries.push((
            "m/pitch.mkv".into(),
            series_movie("Pitch Black", "2000", ""),
        ));
        catalog(
            entries
                .iter()
                .map(|(key, record)| (key.as_str(), record.clone()))
                .collect(),
        )
    };
    let order = |lib: &AxonDirectoryCatalog, sort| {
        let view = build_shelf_view(lib, "", &movie_genre("Adventure"), sort);
        years(&view.sections[0].shelves[0])
    };
    let together = library(&|_| folder.to_string());
    assert!(together.entries.contains_key(&keys[0]));
    assert_eq!(
        order(&together, SortMode::TitleAsc),
        [1998, 2003, 2006, 2007, 2011, 2017, 2000]
    );
    assert_eq!(
        order(&together, SortMode::TitleDesc),
        [2000, 2003, 2006, 2007, 2011, 2017, 1998]
    );
    // The same names in folders of their own are no series: by title, as before.
    let apart = library(&|i| format!("p{i}"));
    assert_eq!(
        order(&apart, SortMode::TitleAsc),
        [1998, 2007, 2006, 2017, 2011, 2003, 2000]
    );
}

#[test]
fn surprise_me_picks_what_is_next_to_watch_a_series_being_one_choice() {
    let mut lib = pines();
    // The Winter Crossing watched: Dawn's Hill is next, and the later movies
    // are no choice of their own. Pitch Black and Behind the Scenes watched: no choices.
    for key in ["m/p1.mkv", "m/pitch.mkv", "m/scenes.mkv"] {
        lib.entries.get_mut(key).unwrap().set_watched(true);
    }
    let movie = |key: &str| NextUp::Movie(key.to_string());
    assert_eq!(
        next_to_watch(&lib, "", &movie_genre("Adventure")),
        [movie("m/pi.mkv"), movie("m/p2.mkv")]
    );
    // The series' first unwatched movie, wherever it is: here on another genre's shelf.
    let first = lib.entries.get_mut("m/p1.mkv").unwrap();
    first.set_watched(false);
    first.set_shelf_genre("Fantasy".into());
    assert_eq!(
        next_to_watch(&lib, "", &movie_genre("Adventure")),
        [movie("m/pi.mkv"), movie("m/p1.mkv")]
    );
    // A search, and a series all watched.
    assert_eq!(
        next_to_watch(&lib, "pines", &Scope::Everything),
        [movie("m/p1.mkv")]
    );
    for key in ["m/p1.mkv", "m/p2.mkv", "m/p3.mkv", "m/p4.mkv", "m/p5.mkv"] {
        lib.entries.get_mut(key).unwrap().set_watched(true);
    }
    assert!(next_to_watch(&lib, "pines", &Scope::Everything).is_empty());
    assert!(next_to_watch(&lib, "", &Scope::Nothing).is_empty());

    // Files numbered in one folder, with no series from TMDB: the first unwatched number.
    let mut numbered: Vec<(String, AxonCatalogRecord)> = Vec::new();
    for (n, title, year) in [
        ("2", "Pines of the North: Dawn's Hill", "2006"),
        ("1", "Pines of the North: The Winter Crossing", "2003"),
        ("3", "Pines of the North: At Day's End", "2007"),
    ] {
        let mut record = series_movie(title, year, "");
        record.set_raw_filename(format!("Pines of the North {n}.mkv"));
        record.set_watched(n == "1");
        numbered.push((format!("P/Pines of the North {n}.mkv"), record));
    }
    let numbered = catalog(
        numbered
            .iter()
            .map(|(key, record)| (key.as_str(), record.clone()))
            .collect(),
    );
    assert_eq!(
        next_to_watch(
            &numbered,
            "",
            &Scope::AllMovies {
                filter: BrowseFilter::Unwatched
            }
        ),
        [movie("P/Pines of the North 2.mkv")]
    );

    // A show: its first unwatched episode, or episode one when none is watched yet; nothing
    // from a show all watched (The Office).
    let mut shows = library();
    shows.entries.insert(
        "tv/lost2.mkv".into(),
        show_episode("Lost", "tt0411008", "Drama", 1, 2, false),
    );
    shows.entries.insert(
        "tv/lost1.mkv".into(),
        show_episode("Lost", "tt0411008", "Drama", 1, 1, false),
    );
    let episode = |series: &str, episode: &str| NextUp::Episode {
        series: series.to_string(),
        episode: episode.to_string(),
    };
    let next = next_to_watch(
        &shows,
        "",
        &Scope::AllTv {
            filter: BrowseFilter::Any,
        },
    );
    // In the view's order: Lost on Drama, before Breaking Bad on Thriller.
    assert_eq!(
        next,
        [
            episode("id:tt0411008", "tv/lost1.mkv"),
            episode("id:tt0903747", "tv/bb2.mkv"),
        ]
    );
    assert_eq!(
        next_to_watch(
            &shows,
            "",
            &Scope::AllTv {
                filter: BrowseFilter::Unwatched
            }
        ),
        next
    );
}

#[test]
fn only_valid_collection_ids_can_link_movies() {
    for invalid in [
        "0",
        "000",
        "0 42",
        "N/A",
        "file:copies/saga",
        "18446744073709551616",
    ] {
        let lib = catalog(vec![
            ("a", series_movie("Alpha", "2020", invalid)),
            ("b", series_movie("Beta", "1990", invalid)),
        ]);
        assert!(movie_series_lineups(&lib).is_empty(), "{invalid}");
        assert_eq!(
            next_to_watch(&lib, "", &Scope::Everything).len(),
            2,
            "{invalid}"
        );
    }
    let lib = catalog(vec![
        ("a", series_movie("Alpha", "2020", " 0042 ")),
        ("b", series_movie("Beta", "1990", "42")),
    ]);
    assert_eq!(movie_series_lineups(&lib)["42"], ["b", "a"]);
    assert_eq!(
        next_to_watch(&lib, "", &Scope::Everything),
        [NextUp::Movie("b".into())]
    );
}

#[test]
fn surprise_me_recognises_a_file_after_its_provider_key_changes() {
    let episode = |group: &str| NextUp::Episode {
        series: group.into(),
        episode: "show/first.mkv".into(),
    };
    let choices = [episode("id:tt1000001"), NextUp::Movie("other.mkv".into())];
    let previous = episode("tvdb:42");
    assert_eq!(
        surprise_pick(&choices, 0, Some(&previous)),
        Some(&choices[1])
    );
    assert_eq!(
        surprise_pick(&choices[..1], 0, Some(&previous)),
        Some(&choices[0])
    );
}

#[test]
fn surprise_me_never_picks_the_same_twice_running_while_there_is_another() {
    let choices: Vec<NextUp> = ["a", "b", "c"]
        .into_iter()
        .map(|key| NextUp::Movie(key.to_string()))
        .collect();
    assert_eq!(surprise_pick(&choices, 0, None), Some(&choices[0]));
    assert_eq!(surprise_pick(&choices, 4, None), Some(&choices[1]));
    for seed in 0..12 {
        let pick = surprise_pick(&choices, seed, Some(&choices[1]));
        assert!(pick.is_some() && pick != Some(&choices[1]), "{seed}");
    }
    // One choice is picked again; none, nothing.
    assert_eq!(
        surprise_pick(&choices[..1], 7, Some(&choices[0])),
        Some(&choices[0])
    );
    assert_eq!(surprise_pick(&[], 7, None), None);
}

#[test]
fn titles_alike_go_in_release_order_either_way() {
    let lib = catalog(vec![
        ("m/a.mkv", series_movie("Total Recall", "2012", "")),
        ("m/b.mkv", series_movie("Total Recall", "1990", "")),
        ("m/c.mkv", series_movie("Dune: Part Two", "2024", "726871")),
        ("m/d.mkv", series_movie("Dune", "2021", "726871")),
        ("m/e.mkv", series_movie("Dune", "1984", "")),
    ]);
    let order = |sort| {
        let view = build_shelf_view(&lib, "", &movie_genre("Adventure"), sort);
        years(&view.sections[0].shelves[0])
    };
    // Dune (1984), then the series that began with Dune (2021); Total Recall, oldest first.
    assert_eq!(order(SortMode::TitleAsc), [1984, 2021, 2024, 1990, 2012]);
    assert_eq!(order(SortMode::TitleDesc), [1990, 2012, 1984, 2021, 2024]);
}

#[test]
fn a_chosen_shelf_moves_the_title() {
    let mut lib = library();
    lib.entries
        .get_mut("m/matrix.mkv")
        .unwrap()
        .set_shelf_genre("Action".into());
    for key in ["tv/bb1.mkv", "tv/bb2.mkv", "tv/bb3.mkv"] {
        lib.entries
            .get_mut(key)
            .unwrap()
            .set_shelf_genre("Drama".into());
    }
    let view = build_shelf_view(&lib, "", &Scope::Everything, SortMode::TitleAsc);
    assert_eq!(
        shelf_names(&view, 0),
        ["Action", "Crime", "Horror", "Sci-Fi", UNSORTED_SHELF]
    );
    assert_eq!(titles(&view.sections[0].shelves[0]), ["The Matrix"]);
    assert_eq!(shelf_names(&view, 1), ["Comedy", "Drama"]);
}

/// The shelf list as text: "S Movies" (folded "S Movies +"), "G Crime", "C Arrival|Alien".
fn outline(items: &[ShelfItem]) -> Vec<String> {
    items
        .iter()
        .map(|item| match item {
            ShelfItem::Section { section, expanded } => {
                format!("S {}{}", section.title, if *expanded { "" } else { " +" })
            }
            ShelfItem::Genre(shelf) => format!("G {}", shelf.genre),
            ShelfItem::Covers(covers) => format!(
                "C {}",
                covers
                    .iter()
                    .map(|c| c.title.as_str())
                    .collect::<Vec<_>>()
                    .join("|")
            ),
        })
        .collect()
}

#[test]
fn the_list_is_an_outline_of_sections_genres_and_lines_of_covers() {
    let view = build_shelf_view(&library(), "", &Scope::Everything, SortMode::TitleAsc);
    let none = HashSet::new();
    assert_eq!(
        outline(&layout_items(&view, 2, &none, Headings::SectionsAndGenres)),
        [
            "S Movies",
            "G Crime",
            "C The Godfather",
            "G Horror",
            "C Alien",
            "G Sci-Fi",
            "C Arrival|Blade Runner",
            "C The Matrix",
            "G Unsorted",
            "C Home Video",
            "S Television",
            "G Comedy",
            "C The Office",
            "G Thriller",
            "C Breaking Bad",
        ]
    );
    // A genre fills as many lines as it needs: one cover a line...
    let narrow = layout_items(&view, 1, &none, Headings::SectionsAndGenres);
    assert_eq!(
        outline(&narrow)[5..9],
        ["G Sci-Fi", "C Arrival", "C Blade Runner", "C The Matrix"]
    );
    // ...or all of them on one line when the window is wide enough.
    let wide = layout_items(&view, 8, &none, Headings::SectionsAndGenres);
    assert_eq!(outline(&wide)[6], "C Arrival|Blade Runner|The Matrix");
    assert_eq!(
        layout_items(&view, 0, &none, Headings::SectionsAndGenres),
        narrow,
        "0 columns acts as 1"
    );
    assert!(layout_items(&ShelfView::default(), 4, &none, Headings::SectionsAndGenres).is_empty());
    // One genre, named above the shelf: lines of covers only.
    let one = build_shelf_view(&library(), "", &movie_genre("Sci-Fi"), SortMode::TitleAsc);
    assert_eq!(
        outline(&layout_items(&one, 2, &none, Headings::None)),
        ["C Arrival|Blade Runner", "C The Matrix"]
    );
    assert_eq!(view.sections[0].cover_count(), 6);
    assert_eq!(view.sections[0].count_label(6), "6 movies");
    assert_eq!(view.sections[1].count_label(1), "1 show");
}

#[test]
fn a_folded_section_shows_its_heading_only() {
    let view = build_shelf_view(&library(), "", &Scope::Everything, SortMode::TitleAsc);
    let folded: HashSet<String> = [MOVIES_SECTION.to_string()].into();
    assert_eq!(
        outline(&layout_items(
            &view,
            4,
            &folded,
            Headings::SectionsAndGenres
        )),
        [
            "S Movies +",
            "S Television",
            "G Comedy",
            "C The Office",
            "G Thriller",
            "C Breaking Bad"
        ]
    );
    let both: HashSet<String> = [MOVIES_SECTION, TV_SECTION].map(String::from).into();
    assert_eq!(
        outline(&layout_items(&view, 4, &both, Headings::SectionsAndGenres)),
        ["S Movies +", "S Television +"]
    );
}

#[test]
fn a_cover_can_be_updated_in_place() {
    let mut view = build_shelf_view(&library(), "", &Scope::Everything, SortMode::TitleAsc);
    let key = movie_cover_key("m/alien.mkv");
    view.cover_mut(&key).unwrap().watched = true;
    assert!(view.sections[0].shelves[1].covers[0].watched);
    assert!(view.cover_mut("movie:none").is_none());
}

#[test]
fn progress_counts_watched_episodes() {
    let lib = library();
    let bb = series_episodes(&lib, "id:tt0903747");
    assert_eq!(series_progress(&bb).badge(), (false, "1/3".to_string()));
    assert_eq!(series_progress(&bb[..1]).badge(), (true, String::new()));
    assert_eq!(series_progress(&bb[1..]).badge(), (false, String::new()));
    assert_eq!(series_progress(&[]).badge(), (false, String::new()));
}

#[test]
fn cover_keys_never_mix_movies_and_series() {
    assert_eq!(
        cover_target(&movie_cover_key("series:odd.mkv")),
        Some(CoverTarget::Movie("series:odd.mkv"))
    );
    assert_eq!(
        cover_target(&series_cover_key("id:tt1")),
        Some(CoverTarget::Series("id:tt1"))
    );
    assert_eq!(cover_target("other"), None);
}

#[test]
fn the_chooser_offers_automatic_then_the_titles_genres_then_every_shelf() {
    let choices = shelf_choices(&["Action", "Sci-Fi"], "");
    assert_eq!(choices.labels[0], "Automatic (Sci-Fi)");
    assert_eq!(choices.values[0], "");
    assert_eq!(&choices.values[1..3], ["Action", "Sci-Fi"]);
    assert_eq!(choices.selected, 0);
    // Every standard shelf once.
    assert_eq!(choices.values.len(), 1 + SPECIFICITY.len());
    let chosen = shelf_choices(&["Action", "Sci-Fi"], "action");
    assert_eq!(chosen.values[chosen.selected], "Action");
    let war = shelf_choices(&["Action", "Sci-Fi"], "War");
    assert_eq!(war.values[war.selected], "War");
    // A shelf typed into the file by hand is offered too.
    let odd = shelf_choices(&[], "Kaiju");
    assert_eq!(odd.labels[0], format!("Automatic ({UNSORTED_SHELF})"));
    assert_eq!(odd.values[odd.selected], "Kaiju");
    assert_eq!(
        series_genres(&[episode("Drama", ""), episode("Drama, Sci-Fi", "")]),
        ["Drama", "Sci-Fi"]
    );
}

#[test]
fn a_series_episodes_come_in_season_and_episode_order() {
    let mut lib = library();
    lib.entries.insert(
        "tv/bb-s2e1.mkv".into(),
        show_episode(
            "Breaking Bad",
            "tt0903747",
            "Crime, Drama, Thriller",
            2,
            1,
            false,
        ),
    );
    let keys: Vec<&str> = series_episodes(&lib, "id:tt0903747")
        .into_iter()
        .map(|(key, _)| key.as_str())
        .collect();
    assert_eq!(
        keys,
        ["tv/bb1.mkv", "tv/bb2.mkv", "tv/bb3.mkv", "tv/bb-s2e1.mkv"]
    );
    assert!(series_episodes(&lib, "id:tt0000000").is_empty());
    assert!(
        series_episodes(&lib, "m/matrix.mkv").is_empty(),
        "movies are never episodes"
    );
}

#[test]
fn a_series_years_come_from_its_newest_lookup() {
    let dated = |years: &str, at: u64| {
        let mut record = episode("Drama", "");
        if let AxonCatalogRecord::TvSeriesEpisode {
            year_display,
            last_lookup_unix_secs,
            ..
        } = &mut record
        {
            *year_display = years.into();
            *last_lookup_unix_secs = at;
        }
        record
    };
    let running = dated("2019 - Present", 100);
    let ended = dated("2019 - 2023", 200);
    let unknown = dated("Unknown", 300);
    assert_eq!(
        series_year_display([&running, &ended, &unknown]),
        "2019 - 2023"
    );
    assert_eq!(
        series_year_display([&unknown, &ended, &running]),
        "2019 - 2023"
    );
    // Equally recent: the same answer whatever the order.
    let tied = dated("2019 - 2023", 100);
    assert_eq!(
        series_year_display([&running, &tied]),
        series_year_display([&tied, &running])
    );
    assert_eq!(series_year_display([&unknown]), "");
    assert_eq!(year_number("2008 - 2013"), 2008);
    assert_eq!(year_number(""), 0);
}

#[test]
fn a_series_poster_comes_from_any_episode() {
    let mut first = episode("Drama", "");
    let mut second = episode("Drama", "");
    if let AxonCatalogRecord::TvSeriesEpisode { series_imdb_id, .. } = &mut first {
        series_imdb_id.clear();
    }
    second.set_poster_url("https://x/show.jpg".into());
    assert_eq!(
        series_poster_source([&first, &second]),
        ("https://x/show.jpg".to_string(), "tt1000001".to_string())
    );
    assert_eq!(
        series_poster_source([&first]),
        (String::new(), String::new()),
        "nothing to go on"
    );
}

#[test]
fn newer_series_artwork_survives_an_older_first_episode_and_blank_updates() {
    let mut old = episode("Drama", "");
    old.set_poster_url("https://x/expired.jpg".into());
    let mut updated = episode("Drama", "");
    updated.set_poster_url("https://x/current.jpg".into());
    if let AxonCatalogRecord::TvSeriesEpisode {
        last_lookup_unix_secs,
        ..
    } = &mut updated
    {
        *last_lookup_unix_secs = 22;
    }
    let mut blank = episode("Drama", "");
    blank.set_poster_url("  ".into());
    if let AxonCatalogRecord::TvSeriesEpisode {
        last_lookup_unix_secs,
        ..
    } = &mut blank
    {
        *last_lookup_unix_secs = 23;
    }
    for records in [[&old, &updated, &blank], [&blank, &updated, &old]] {
        assert_eq!(series_poster_source(records).0, "https://x/current.jpg");
    }
    let mut corrected = updated.clone();
    corrected.set_manual_match(true);
    corrected.set_poster_url("https://x/corrected.jpg".into());
    assert_eq!(
        series_poster_source([&updated, &corrected]).0,
        "https://x/corrected.jpg"
    );
}

#[test]
fn choices_follow_the_title_or_its_whole_series() {
    let mut lib = library();
    let matrix = choices_for_record(&lib, "m/matrix.mkv").unwrap();
    assert_eq!(matrix.labels[0], "Automatic (Sci-Fi)");
    assert_eq!(&matrix.values[1..3], ["Action", "Sci-Fi"]);
    assert!(choices_for_record(&lib, "m/none.mkv").is_none());
    // An episode's chooser is its series' chooser, whichever episode it is.
    let from_episode = choices_for_record(&lib, "tv/bb2.mkv").unwrap();
    let from_series = choices_for_series(&lib, "id:tt0903747").unwrap();
    assert_eq!(from_episode, from_series);
    assert_eq!(from_series.labels[0], "Automatic (Thriller)");
    assert!(choices_for_series(&lib, "id:tt0000000").is_none());
    // A choice kept on one episode is the series' choice.
    lib.entries
        .get_mut("tv/bb3.mkv")
        .unwrap()
        .set_shelf_genre("Drama".into());
    let chosen = choices_for_series(&lib, "id:tt0903747").unwrap();
    assert_eq!(chosen.values[chosen.selected], "Drama");
}

#[test]
fn choosing_a_shelf_moves_a_movie_or_a_whole_series() {
    let mut lib = library();
    assert!(choose_shelf(
        &mut lib,
        CoverTarget::Movie("m/matrix.mkv"),
        "Action"
    ));
    assert_eq!(lib.entries["m/matrix.mkv"].shelf_genre(), "Action");
    assert!(
        !choose_shelf(&mut lib, CoverTarget::Movie("m/matrix.mkv"), " Action "),
        "already there"
    );
    assert!(choose_shelf(
        &mut lib,
        CoverTarget::Movie("m/matrix.mkv"),
        ""
    ));
    assert_eq!(
        lib.entries["m/matrix.mkv"].shelf_genre(),
        "",
        "back to automatic"
    );
    assert!(!choose_shelf(
        &mut lib,
        CoverTarget::Movie("m/none.mkv"),
        "War"
    ));

    // From one episode: the whole series moves, and nothing else does.
    assert!(choose_shelf(
        &mut lib,
        CoverTarget::Movie("tv/bb2.mkv"),
        "Drama"
    ));
    for key in ["tv/bb1.mkv", "tv/bb2.mkv", "tv/bb3.mkv"] {
        assert_eq!(lib.entries[key].shelf_genre(), "Drama");
    }
    assert_eq!(lib.entries["tv/office.mkv"].shelf_genre(), "");
    assert!(choose_shelf(
        &mut lib,
        CoverTarget::Series("id:tt0903747"),
        ""
    ));
    assert!(lib.entries["tv/bb1.mkv"].shelf_genre().is_empty());
    assert!(!choose_shelf(
        &mut lib,
        CoverTarget::Series("id:tt0000000"),
        "War"
    ));
}

#[test]
fn standard_shelves_are_alphabetical_and_complete() {
    let names = standard_shelves();
    assert_eq!(names.len(), SPECIFICITY.len());
    assert!(names.windows(2).all(|w| w[0] <= w[1]));
    assert!(names.contains(&"Sci-Fi"));
}

#[test]
fn movie_search_defers_genre_ranking_without_losing_overrides_or_cleaned_labels() {
    let mut custom = movie("Drama", "Crème du Nord");
    custom.set_raw_filename("file.mkv".into());
    let lib = catalog(vec![
        ("override.mkv", custom),
        ("mixed.mkv", movie("Music,N/A,Comedy", "")),
        ("unknown.mkv", movie("N/A", "")),
        ("plain.mkv", movie("Drama", "")),
    ]);
    for (query, expected) in [
        ("Cre\u{300}me du Nord", 1),
        ("Music, Comedy", 1),
        ("unsorted", 1),
        ("drama", 2),
        ("another movie title", 0),
    ] {
        check_search_views(&lib, query, expected);
    }
    let query = CatalogQuery::new(&lib, "another movie title");
    let row = &lib.entries["plain.mkv"];
    let genre = std::cell::OnceCell::new();
    assert!(!query.matches_movie("plain.mkv", Some("T"), "2000", row, &genre));
    assert!(genre.get().is_none());
}

#[test]
fn uniform_show_search_keeps_remake_years_and_regular_episode_progress() {
    let row =
        |number, watched| show_episode("Baker’s Field", "tt1000001", "Drama", 1, number, watched);
    let mut remake = show_episode("Baker's Field", "tt1000002", "Drama", 1, 1, false);
    if let AxonCatalogRecord::TvSeriesEpisode { year_display, .. } = &mut remake {
        *year_display = "2024".into();
    }
    let mut third = row(3, false);
    if let AxonCatalogRecord::TvSeriesEpisode { episode_name, .. } = &mut third {
        *episode_name = "Amber Frost".into();
    }
    let lib = catalog(vec![
        ("opening-trailer.mkv", row(1, false)),
        ("part-two.mkv", row(2, true)),
        ("part-three.mkv", third),
        ("remake.mkv", remake),
    ]);
    let query = "Baker's Field [2010]";
    check_search_views(&lib, query, 3);
    check_search_views(&lib, "Amber Frost", 1);
    check_search_views(&lib, "Episode 3", 0);
    for view in [TitleView::Shelf, TitleView::List] {
        let titles = project_titles(&lib, query, &Scope::Everything, view, false);
        let visible = titles
            .series
            .iter()
            .find(|show| show.matches.count > 0)
            .unwrap();
        assert_eq!(visible.progress.total, 2);
        assert_eq!(visible.progress.watched, 1);
        assert_eq!(visible.next.unwrap().0, "part-three.mkv");
        assert_eq!(visible.genre, "Drama");
    }
    let view = build_shelf_view(&lib, query, &Scope::Everything, SortMode::TitleAsc);
    assert_eq!(view.sections[0].shelves[0].covers[0].label_year, Some(2010));
}

#[test]
fn episode_runs_preserve_individual_keys_and_catalogue_order() {
    let mut cat = AxonDirectoryCatalog::default();
    for (n, id) in [
        "tt1000001",
        "tt1000001",
        "?",
        "?",
        "",
        "tt1000002",
        "tt1000001",
        "tt1000001",
        "tt1000001",
    ]
    .into_iter()
    .enumerate()
    {
        let mut row = crate::Core::fixtures::episode(id, "2020", 1, n as u32 + 1);
        if let AxonCatalogRecord::TvSeriesEpisode { series_tvdb_id, .. } = &mut row
            && id == "?"
        {
            *series_tvdb_id = (n + 100).to_string();
        }
        cat.entries.insert(format!("episode-{n}.mkv"), row);
    }
    let rows: Vec<_> = cat.entries.iter().collect();
    let individual: Vec<_> = rows
        .iter()
        .map(|&(key, row)| (key, cat.series_links.key(row).unwrap()))
        .collect();
    let mut grouped = Vec::new();
    let mut sizes = Vec::new();
    cat.series_links.visit_episode_runs(&rows, |group, run| {
        sizes.push(run.len());
        grouped.extend(run.iter().map(|&(key, _)| (key, group.clone())));
    });
    assert_eq!(grouped, individual);
    assert_eq!(sizes, [2, 1, 1, 1, 1, 3]);
}

#[test]
fn movie_phrases_can_start_after_an_earlier_space_and_end_at_the_last_letter() {
    let mut cat = AxonDirectoryCatalog::default();
    for (n, name) in [
        "  A Red Red Moon  ",
        "A Red Blue Moon",
        "L'Aube du Nord",
        "Café du Nord",
    ]
    .into_iter()
    .enumerate()
    {
        let mut row = crate::Core::fixtures::movie(name, "2018", "7.2", false);
        let filename = format!("disk-{n}.mkv");
        row.set_raw_filename(filename.clone());
        cat.entries.insert(filename, row);
    }
    for (query, count) in [
        ("A RED RED MOON", 1),
        ("red moon", 1),
        ("red red", 1),
        ("RED BLUE", 1),
        ("du nord", 2),
        ("L’Aube du", 1),
        ("Cafe\u{301} du", 1),
        ("red green", 0),
    ] {
        check_search_views(&cat, query, count);
    }
}
