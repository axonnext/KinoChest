//! A search finds the same titles in the list and on the shelves, and its actions reach them.
use crate::Core::{
    models::{AxonCatalogRecord, AxonDirectoryCatalog, SortMode},
    shelf,
    shelf::{
        BrowseFilter, NextUp, RECENTLY_ADDED_SECS, Scope, build_shelf_view, episode_search_matches,
        episode_search_target, movie_cover_key, movie_name, movie_series_lineups, next_to_watch,
        series_cover_key,
        tests::{catalog, named_movie, series_movie, show_episode, years},
    },
};
use crate::ViewModels::{
    browse::rows::build_catalog_view, covers::layout::shelf_cover,
    details::page::build_details_state,
};

#[test]
fn a_placeholder_movie_title_uses_the_filename_across_views_and_prompts() {
    let key = "River.mkv";
    let label = "River.mkv (2022)";
    for title in ["", " N/A ", "n/a"] {
        let mut film = named_movie(title, "2022", "Drama", "8.1");
        film.set_raw_filename(key.into());
        let lib = catalog(vec![(key, film)]);
        let scope = Scope::Everything;
        let by_title = SortMode::TitleAsc;
        let view = build_shelf_view(&lib, label, &scope, by_title);
        assert_eq!(view.shown, 1);
        assert_eq!(view.sections[0].shelves[0].covers[0].title, key);
        let list = build_catalog_view(&lib, label, &scope, by_title);
        assert_eq!(list.rows[1].title, label);
        let info = build_details_state(&lib, key, false, None).unwrap();
        assert_eq!(info.headline, label);
        assert_eq!(
            crate::Core::deletion::plan(&lib, key, "Recycle Bin")
                .unwrap()
                .title,
            label
        );
        assert_eq!(build_shelf_view(&lib, "N/A", &scope, by_title).shown, 0);
    }
    let mut missing = named_movie("N/A", "2022", "Drama", "8.1");
    missing.set_raw_filename("Rover's.mkv".into());
    let lib = catalog(vec![("Rover's.mkv", missing)]);
    for (term, count) in [("Rover's.mkv (2022)", 1), ("Rover’s.mkv", 0)] {
        assert_eq!(
            build_shelf_view(&lib, term, &Scope::Everything, SortMode::TitleAsc).shown,
            count
        );
    }
    for title in ["Unknown", "None", "-", "N/A Today"] {
        assert_eq!(movie_name(title, key), title);
    }
}

#[test]
fn large_search_keeps_whole_shows_sorted_and_opens_the_matching_episode() {
    const N: usize = 320;
    let mut library = AxonDirectoryCatalog::default();
    for i in 0..N {
        let mut film = named_movie(&format!("Café {i:03}"), "2021", "Drama", "8.1");
        // The catalogue key order disagrees with the requested title order.
        let key = format!("film-{:03}-copy.mkv", N - i);
        film.set_raw_filename(key.clone());
        library.entries.insert(key, film);
        for n in 1..=3 {
            let mut episode = show_episode(
                &format!("Ridge {i:03}"),
                &format!("tt{}", 1_000_000 + i),
                "Drama",
                1,
                n,
                n != 2,
            );
            if n == 2
                && let AxonCatalogRecord::TvSeriesEpisode { episode_name, .. } = &mut episode
            {
                *episode_name = "Café".into();
            }
            let key = format!("Ridge {i:03}/part-{}.mkv", 4 - n);
            library.entries.insert(key, episode);
        }
    }
    let q = "CAFE\u{301}";
    let scope = Scope::Everything;
    let sort = SortMode::TitleAsc;
    let covers = build_shelf_view(&library, q, &scope, sort);
    let list = build_catalog_view(&library, q, &scope, sort);
    assert_eq!(covers.shown, 2 * N);
    assert_eq!(list.shown, covers.shown);
    assert_eq!(list.index.len(), 4 * N);
    let films = &covers.sections[0].shelves[0].covers;
    let shows = &covers.sections[1].shelves[0].covers;
    for i in 0..N {
        let key = format!("film-{:03}-copy.mkv", N - i);
        assert_eq!(films[i].key, movie_cover_key(&key));
        assert_eq!(list.index[&key], 1 + i);
        let first = format!("Ridge {i:03}/part-3.mkv");
        let hit = format!("Ridge {i:03}/part-2.mkv");
        assert_eq!(list.index[&first], N + 2 + i);
        assert_eq!(list.index[&hit], list.index[&first]);
        let cover = &shows[i];
        assert_eq!(cover.next_unwatched_key.as_ref(), Some(&hit));
        assert_eq!(cover.progress, "2/3");
        assert_eq!(
            list.rows[list.index[&hit]].episode_label.as_str(),
            cover.next
        );
    }
}

#[test]
fn mixed_search_joins_hidden_movie_parts_and_tv_episodes_across_windows() {
    crate::Core::resources::worker_limit();
    let mut first = series_movie("Needle", "2020", "");
    first.set_raw_filename("Saga.1.mkv".into());
    first.set_watched(true);
    let mut second = series_movie("Return", "2018", "");
    second.set_raw_filename("Saga.2.mkv".into());
    let mut library = catalog(vec![
        ("Saga.1.mkv", first),
        ("Saga.2.mkv", second),
        (
            "A.mkv",
            show_episode("Needle", "tt1000001", "Drama", 1, 2, false),
        ),
        (
            "Z.mkv",
            show_episode("Needle", "tt1000001", "Drama", 1, 1, true),
        ),
    ]);
    // Keep the local parts in the same folder, on opposite sides of
    // a full window of false positives for a complete filename search.
    let mut other = named_movie("Elsewhere", "2019", "Drama", "");
    other.set_raw_filename("Other Saga.2.mkv".into());
    for i in 0..crate::Core::parallel::ROW_BATCH + 64 {
        library
            .entries
            .insert(format!("Saga.1x/{i}.mkv"), other.clone());
    }
    let scope = Scope::Everything;
    let shelf = build_shelf_view(&library, "Needle", &scope, SortMode::TitleAsc);
    let list = build_catalog_view(&library, "Needle", &scope, SortMode::TitleAsc);
    assert_eq!((shelf.shown, list.shown), (3, 3));
    assert_eq!(shelf.sections[0].shelves[0].covers[0].part, Some(1));
    assert_eq!(
        next_to_watch(&library, "Needle", &scope),
        [
            NextUp::Movie("Saga.2.mkv".into()),
            NextUp::Episode {
                series: "id:tt1000001".into(),
                episode: "A.mkv".into()
            },
        ]
    );
    let exact = build_catalog_view(&library, "SAGA.2.MKV", &scope, SortMode::TitleAsc);
    assert_eq!(exact.shown, 1);
    assert_eq!(exact.rows[1].record_key, "Saga.2.mkv");
}

#[test]
fn pasted_episode_paths_select_the_right_copy_in_both_views_and_actions() {
    let make = |n, watched| {
        let mut e = show_episode("Signal Ridge", "tt1000001", "Drama", 2, n, watched);
        e.set_raw_filename("Finale.mkv".into());
        e
    };
    let mut lib = catalog(vec![
        ("HD/Finale.mkv", make(4, false)),
        ("UHD/Finale.mkv", make(5, true)),
    ]);
    lib.library_root = r"\\?\D:\Home Cinema".into();
    let group = "id:tt1000001";
    let scope = Scope::Everything;
    for query in [
        r#""D:\Home Cinema\UHD\Finale.mkv""#,
        "D:/Home Cinema/UHD/Finale.mkv",
        "UHD/Finale.mkv",
        r"uhd\finale.MKV",
    ] {
        let list = build_catalog_view(&lib, query, &scope, SortMode::TitleAsc);
        let view = build_shelf_view(&lib, query, &scope, SortMode::TitleAsc);
        assert_eq!((view.shown, list.shown), (1, 1), "{query}");
        assert!(view.sections[0].shelves[0].covers[0].matched_episode);
        assert_eq!(
            shelf::landing::series_action_target(&lib, group, &scope, query),
            Ok(Some("UHD/Finale.mkv"))
        );
        assert_eq!(
            shelf::landing::series_landing(&lib, group, &scope, query),
            ("Season 2".into(), Some("UHD/Finale.mkv".into()))
        );
        assert!(next_to_watch(&lib, query, &scope).is_empty());
    }
    for query in ["Finale.mkv", r#""Finale.mkv""#] {
        assert_eq!(episode_search_matches(&lib, group, query).count, 2);
    }
    assert_eq!(
        next_to_watch(&lib, "HD/Finale.mkv", &scope)[0].video_key(),
        "HD/Finale.mkv"
    );
    for query in [
        r"E:\Home Cinema\HD\Finale.mkv",
        r"..\HD\Finale.mkv",
        r"D:\Home Cinema Two\HD\Finale.mkv",
        "S02E05",
    ] {
        assert_eq!(
            build_shelf_view(&lib, query, &scope, SortMode::TitleAsc).shown,
            0
        );
        assert_eq!(
            build_catalog_view(&lib, query, &scope, SortMode::TitleAsc).shown,
            0
        );
        assert!(shelf::landing::series_action_target(&lib, group, &scope, query).is_err());
    }
    lib.entries.remove("UHD/Finale.mkv");
    assert!(shelf::landing::series_action_target(&lib, group, &scope, "UHD/Finale.mkv").is_err());
}

#[test]
fn surprise_me_follows_a_complete_movie_filename_within_the_collection() {
    let first = "Harbour.1.mkv";
    let next = "Harbour.2.mkv";
    let scope = Scope::Everything;
    for collection in ["", "84"] {
        let mut part_one = series_movie("The Harbour", "2000", collection);
        part_one.set_raw_filename(first.into());
        let mut part_two = series_movie("Return to the Harbour", "2005", collection);
        part_two.set_raw_filename(next.into());
        let mut lib = catalog(vec![(first, part_one), (next, part_two)]);
        for query in [next, r#"  "HARBOUR.2.MKV" "#] {
            let view = build_shelf_view(&lib, query, &scope, SortMode::TitleAsc);
            let list = build_catalog_view(&lib, query, &scope, SortMode::TitleAsc);
            assert_eq!((view.shown, list.shown), (1, 1));
            assert_eq!(
                view.sections[0].shelves[0].covers[0].key,
                movie_cover_key(next)
            );
            assert_eq!(list.rows[1].record_key, next);
            assert_eq!(
                next_to_watch(&lib, query, &scope),
                [NextUp::Movie(next.into())]
            );
        }
        lib.entries.get_mut(next).unwrap().set_watched(true);
        assert!(next_to_watch(&lib, next, &scope).is_empty());
        assert_eq!(
            next_to_watch(&lib, "Harbour", &scope),
            [NextUp::Movie(first.into())]
        );
    }
}

#[test]
fn a_movie_path_identifies_only_that_file_even_in_an_unwatched_collection() {
    let mut first = series_movie("Arrival", "2022", "42");
    first.set_raw_filename("Arrival.mkv".into());
    let mut later = series_movie("Arrival", "2024", "42");
    later.set_raw_filename("Arrival.mkv".into());
    let mut lib = catalog(vec![("HD/Arrival.mkv", first), ("UHD/Arrival.mkv", later)]);
    lib.library_root = r"D:\Home Cinema".into();
    let scope = Scope::Everything;
    for query in [r#""D:\Home Cinema\UHD\Arrival.mkv""#, "UHD/Arrival.mkv"] {
        let list = build_catalog_view(&lib, query, &scope, SortMode::TitleAsc);
        assert_eq!(list.shown, 1);
        assert_eq!(list.rows[1].record_key.as_str(), "UHD/Arrival.mkv");
        assert_eq!(
            build_shelf_view(&lib, query, &scope, SortMode::TitleAsc).shown,
            1
        );
        assert_eq!(
            next_to_watch(&lib, query, &scope),
            [NextUp::Movie("UHD/Arrival.mkv".into())]
        );
    }
    lib.entries
        .get_mut("UHD/Arrival.mkv")
        .unwrap()
        .set_watched(true);
    assert!(next_to_watch(&lib, "UHD/Arrival.mkv", &scope).is_empty());
    assert_eq!(
        next_to_watch(&lib, "Arrival", &scope),
        [NextUp::Movie("HD/Arrival.mkv".into())]
    );
    assert_eq!(
        build_shelf_view(&lib, r#""Arrival.mkv""#, &scope, SortMode::TitleAsc).shown,
        2
    );
}

#[test]
fn exact_episode_names_outrank_partial_show_titles_and_genres() {
    let make = |name: &str, ep, watched| {
        let mut row = show_episode("Signal Ridge", "tt1000001", "Mystery", 2, ep, watched);
        if let AxonCatalogRecord::TvSeriesEpisode { episode_name, .. } = &mut row {
            *episode_name = name.into();
        }
        row
    };
    let lib = catalog(vec![
        ("a", make("Signal Ridge", 1, false)),
        ("b", make("Ridge", 2, true)),
        ("c", make("Mystery", 3, false)),
    ]);
    let group = "id:tt1000001";
    let scope = Scope::Everything;
    for (query, key) in [("Ridge", "b"), ("Mystery", "c")] {
        let hit = episode_search_matches(&lib, group, query);
        assert_eq!(hit.count, 3);
        assert_eq!(hit.target.unwrap().0, key);
        assert_eq!(
            shelf::landing::series_action_target(&lib, group, &scope, query),
            Ok(Some(key))
        );
        assert!(
            build_shelf_view(&lib, query, &scope, SortMode::TitleAsc).sections[0].shelves[0].covers
                [0]
            .matched_episode
        );
        let list = build_catalog_view(&lib, query, &scope, SortMode::TitleAsc);
        assert!(list.rows[1].episode_label.contains(query));
    }
    assert!(next_to_watch(&lib, "Ridge", &scope).is_empty());
    assert_eq!(next_to_watch(&lib, "Mystery", &scope)[0].video_key(), "c");
    for query in ["Signal Ridge", "Signal Ridge (2010)", "Sign", "Myst"] {
        assert_eq!(
            shelf::landing::series_action_target(&lib, group, &scope, query),
            Ok(None),
            "{query}"
        );
    }
}

#[test]
fn an_exact_video_filename_takes_precedence_across_shows_and_movies() {
    let file = "North.S01E01.mkv";
    let longer = "True North.S01E01.mkv";
    let mut exact = show_episode("North", "tt1000001", "Drama", 1, 1, true);
    exact.set_raw_filename(file.into());
    let mut other = show_episode("True North", "tt1000002", "Drama", 1, 1, false);
    other.set_raw_filename(longer.into());
    let mut movie = named_movie("Heading North", "2024", "Drama", "8.1");
    movie.set_raw_filename("Heading North.S01E01.mkv".into());
    let mut lib = catalog(vec![(file, exact), (longer, other), ("film", movie)]);
    let scope = Scope::Everything;
    let check = |lib: &AxonDirectoryCatalog, query: &str, count| {
        let shelf = build_shelf_view(lib, query, &scope, SortMode::TitleAsc);
        let list = build_catalog_view(lib, query, &scope, SortMode::TitleAsc);
        assert_eq!((shelf.shown, list.shown), (count, count), "{query}");
    };
    for query in [file, r#"  "NORTH.S01E01.MKV"  "#] {
        check(&lib, query, 1);
        assert_eq!(
            shelf::landing::series_action_target(&lib, "id:tt1000001", &scope, query),
            Ok(Some(file))
        );
        assert!(shelf::landing::series_action_target(&lib, "id:tt1000002", &scope, query).is_err());
        assert!(next_to_watch(&lib, query, &scope).is_empty());
    }
    check(&lib, "North", 3);
    check(&lib, "North.S01E01", 3);
    lib.entries.remove(file);
    check(&lib, file, 2);
    assert_eq!(
        episode_search_target(&lib, "id:tt1000002", file),
        Some(longer)
    );
}

#[test]
fn an_exact_movie_filename_excludes_unrelated_longer_filenames() {
    let film = |title: &str, file: &str| {
        let mut row = named_movie(title, "2021", "Drama", "7.2");
        row.set_raw_filename(file.into());
        row
    };
    let lib = catalog(vec![
        ("North.mkv", film("North", "North.mkv")),
        ("Go North.mkv", film("Go North", "Go North.mkv")),
    ]);
    let scope = Scope::Everything;
    let view = build_shelf_view(&lib, "North.mkv", &scope, SortMode::TitleAsc);
    let list = build_catalog_view(&lib, "North.mkv", &scope, SortMode::TitleAsc);
    assert_eq!((view.shown, list.shown), (1, 1));
    assert_eq!(list.rows[1].record_key, "North.mkv");
    assert_eq!(
        next_to_watch(&lib, "North.mkv", &scope),
        [NextUp::Movie("North.mkv".into())]
    );
    assert_eq!(
        build_shelf_view(&lib, "North", &scope, SortMode::TitleAsc).shown,
        2
    );
}

#[test]
fn search_by_show_and_start_year_finds_the_correct_run() {
    let make = |id: &str, years: &str, season, watched| {
        let mut row = show_episode("Meadow", id, "Drama", season, 1, watched);
        if let AxonCatalogRecord::TvSeriesEpisode { year_display, .. } = &mut row {
            *year_display = years.into();
        }
        row
    };
    let lib = catalog(vec![
        ("pilot", make("tt1000001", "2019 - 2021", 1, true)),
        ("next", make("tt1000001", "2019 - 2021", 2, false)),
        ("remake", make("tt1000002", "2024 - Present", 1, false)),
        ("unknown", make("tt1000003", "", 1, false)),
    ]);
    let scope = Scope::Everything;
    for (query, group, count, key) in [
        ("MEADOW (2019)", "id:tt1000001", 2, "next"),
        ("Meadow (2019 - 2021)", "id:tt1000001", 2, "next"),
        ("Meadow (2024)", "id:tt1000002", 1, "remake"),
        ("Meadow (2024 - Present)", "id:tt1000002", 1, "remake"),
    ] {
        let shelf = build_shelf_view(&lib, query, &scope, SortMode::TitleAsc);
        let list = build_catalog_view(&lib, query, &scope, SortMode::TitleAsc);
        assert_eq!((shelf.shown, list.shown), (count, count), "{query}");
        let cover = &shelf.sections[0].shelves[0].covers[0];
        assert_eq!(cover.key, series_cover_key(group));
        assert!(!cover.matched_episode);
        assert_eq!(
            shelf::landing::series_action_target(&lib, group, &scope, query),
            Ok(None)
        );
        let picks = next_to_watch(&lib, query, &scope);
        assert_eq!(picks.len(), 1);
        assert_eq!(picks[0].video_key(), key);
    }
    for query in ["Meadow (2021)", "2019", "Meadow (201)", "Meadow (2025)"] {
        assert_eq!(
            build_shelf_view(&lib, query, &scope, SortMode::TitleAsc).shown,
            0,
            "{query}"
        );
    }
    assert_eq!(
        build_shelf_view(&lib, "Meadow", &scope, SortMode::TitleAsc).shown,
        4
    );
}

#[test]
fn shelf_years_distinguish_remakes_even_when_only_one_is_in_progress() {
    let mut catalog = AxonDirectoryCatalog::default();
    for (path, title, id, years, season, watched) in [
        ("first", "Meadow", "tt1000001", "2019 - 2021", 1, true),
        ("next", "Meadow", "tt1000001", "2019 - 2021", 2, false),
        ("remake", "MEADOW", "tt1000002", "2024", 1, true),
        ("unrelated", "Other", "tt1000003", "2019", 1, false),
        ("undated", "Meadow", "tt1000004", "Unknown", 1, false),
    ] {
        let mut episode = show_episode(title, id, "Drama", season, 1, watched);
        if let AxonCatalogRecord::TvSeriesEpisode { year_display, .. } = &mut episode {
            *year_display = years.into();
        }
        catalog.entries.insert(path.into(), episode);
    }
    catalog.reindex_series();
    let view = build_shelf_view(&catalog, "", &Scope::Everything, SortMode::YearNewest);
    let covers = &view.sections[0].shelves[0].covers;
    assert_eq!(covers.len(), 4);
    for cover in covers {
        let slint = shelf_cover(cover, 1, None);
        let expected = match cover.key.as_str() {
            k if k == series_cover_key("id:tt1000001") => "2019",
            k if k == series_cover_key("id:tt1000002") => "2024",
            _ => "",
        };
        assert_eq!(slint.label_year.as_str(), expected);
        assert_eq!(slint.title.as_str(), cover.title);
        assert_eq!(slint.watched, cover.watched);
    }
    let partial = build_shelf_view(&catalog, "", &Scope::ContinueWatching, SortMode::TitleAsc);
    let covers = &partial.sections[0].shelves[0].covers;
    assert_eq!(covers.len(), 1);
    assert_eq!(covers[0].label_year, Some(2019));
    assert_eq!(covers[0].progress, "1/2");
    assert!(covers[0].next.starts_with("S02E01"));
    catalog.entries.remove("remake");
    catalog.reindex_series();
    let single = build_shelf_view(&catalog, "", &Scope::ContinueWatching, SortMode::TitleAsc);
    assert_eq!(single.sections[0].shelves[0].covers[0].label_year, None);
}

#[test]
fn recent_tv_names_and_opens_the_newest_batch_then_follows_season_order() {
    let now = 1_800_000_000;
    let group = "id:tt1000001";
    let mut lib = AxonDirectoryCatalog::default();
    // Keys sort in the reverse order of the latest batch. No timestamp
    // or position in a different season may displace the first arrival.
    for (key, season, number, added) in [
        ("old.mkv", 1, 1, now - RECENTLY_ADDED_SECS - 1),
        ("previous.mkv", 2, 6, now - 900),
        ("z.mkv", 3, 2, now - 60),
        ("a.mkv", 3, 3, now - 60),
        ("future.mkv", 4, 1, now + 60),
    ] {
        let mut record = show_episode("Signals", "tt1000001", "Drama", season, number, false);
        record.set_added_unix_secs(added);
        lib.entries.insert(key.into(), record);
    }
    for (tab, genre) in [(6, ""), (2, "Drama")] {
        let scope = Scope::from_ui(tab, genre, 3, "", now);
        for sort in (0..=4).map(SortMode::from_index) {
            let list = build_catalog_view(&lib, "", &scope, sort);
            let view = build_shelf_view(&lib, "", &scope, sort);
            assert_eq!((list.shown, view.shown), (3, 3));
            let cover = &view.sections[0].shelves[0].covers[0];
            assert!(cover.next.starts_with("S03E02"));
            assert_eq!(cover.next, list.rows[1].episode_label.as_str());
            assert!(cover.matched_episode);
        }
        assert_eq!(
            shelf::landing::series_landing(&lib, group, &scope, ""),
            ("Season 3".into(), Some("z.mkv".into()))
        );
        assert_eq!(
            shelf::landing::series_action_target(&lib, group, &scope, ""),
            Ok(Some("z.mkv"))
        );
        assert_eq!(
            next_to_watch(&lib, "", &scope)[0].video_key(),
            "previous.mkv"
        );
    }
    let later = Scope::from_ui(6, "", 3, "", now + 60);
    assert_eq!(
        shelf::landing::series_action_target(&lib, group, &later, ""),
        Ok(Some("future.mkv"))
    );
    let expired = Scope::from_ui(6, "", 3, "", now + RECENTLY_ADDED_SECS + 61);
    assert!(shelf::landing::series_action_target(&lib, group, &expired, "").is_err());
    assert!(next_to_watch(&lib, "", &expired).is_empty());
    let ordinary = Scope::from_ui(6, "", 0, "", now);
    assert_eq!(
        shelf::landing::series_landing(&lib, group, &ordinary, ""),
        (String::new(), None)
    );
}

#[test]
fn a_numbered_collection_split_between_folders_has_one_next_movie() {
    let first = "one/Saga.1.mkv";
    let second = "two/Saga.2.mkv";
    let third = "one/Saga.3.mkv";
    let mut lib = AxonDirectoryCatalog::default();
    for (key, title, year, id) in [
        (first, "Alpha", "2025", " 0042 "),
        (second, "Zulu", "2015", "42"),
        (third, "Bravo", "2005", "42"),
    ] {
        let mut film = series_movie(title, year, id);
        film.set_raw_filename(key.rsplit('/').next().unwrap().into());
        lib.entries.insert(key.into(), film);
    }
    let lineups = movie_series_lineups(&lib);
    assert_eq!(lineups.len(), 1);
    assert_eq!(lineups["42"], [first, second, third]);
    for sort in [SortMode::TitleAsc, SortMode::TitleDesc] {
        let view = build_shelf_view(&lib, "", &Scope::Everything, sort);
        assert_eq!(years(&view.sections[0].shelves[0]), [2025, 2015, 2005]);
        let list = build_catalog_view(&lib, "", &Scope::Everything, sort);
        let keys: Vec<_> = list
            .rows
            .iter()
            .skip(1)
            .map(|row| row.record_key.as_str())
            .collect();
        assert_eq!(keys, [first, second, third]);
    }
    lib.entries.get_mut(first).unwrap().set_watched(true);
    let scope = Scope::AllMovies {
        filter: BrowseFilter::Unwatched,
    };
    assert_eq!(
        next_to_watch(&lib, "", &scope),
        [NextUp::Movie(second.into())]
    );
    assert_eq!(
        next_to_watch(&lib, "Bravo", &Scope::Everything),
        [NextUp::Movie(second.into())]
    );
}
