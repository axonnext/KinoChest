//! The list, the covers, the info pages and the shows' pages are each built from the catalogue.
//! These tests check that they say the same about it.
mod saved;
mod scans;
mod search;

use super::{
    browse::rows::{
        ROW_EPISODE, ROW_SECTION, ROW_SERIES, build_catalog_view, build_catalog_view_with_hidden,
        series_detail, series_row_counts,
        tests::{check_tv_search, kinds},
    },
    covers::layout::{cover_label, shelf_cover},
    details::page::{build_details_state, details_headline, entry_poster_source},
    series::page::{
        build_series_panel, build_series_panel_with_hidden, season_mark_keys, series_subtitle,
    },
};
use crate::Core::{
    fixtures::{catalog, episode, movie, tv_genre, with_entry},
    imdb_data::RatingNotes,
    models::{AxonCatalogRecord, AxonDirectoryCatalog, SortMode, movie_display_title},
    scanner,
    shelf::{self, Scope},
};
use slint::Model;
use std::collections::BTreeMap;

#[test]
fn untitled_movies_recover_a_missing_tooltip_year_without_changing_the_catalogue() {
    let file = "Arrival.2016.1080p.mkv";
    for (year, expected) in [("Unknown", "Arrival (2016)"), ("2017", "Arrival (2017)")] {
        let mut record = movie("N/A", year, "", false);
        record.set_raw_filename(file.into());
        let catalog = with_entry(file, record);
        let list = build_catalog_view(&catalog, "", &Scope::Everything, SortMode::TitleAsc);
        let shelf = shelf::build_shelf_view(&catalog, "", &Scope::Everything, SortMode::TitleAsc);
        let cover = &shelf.sections[0].shelves[0].covers[0];
        let info = build_details_state(&catalog, file, false, None).unwrap();
        assert_eq!(list.rows[list.index[file]].tooltip.as_str(), expected);
        assert_eq!(shelf_cover(cover, 1, None).tooltip.as_str(), expected);
        assert_eq!(info.tooltip.as_str(), expected);
        assert_eq!(cover.title, file);
    }
}

#[test]
fn shelf_list_info_and_episode_views_agree_on_the_title_and_year() {
    let mut library = catalog();
    if let AxonCatalogRecord::TvSeriesEpisode { episode_name, .. } =
        library.entries.get_mut("s1e2.mkv").unwrap()
    {
        *episode_name = "North Shore".into();
    }
    let list = build_catalog_view(&library, "", &Scope::Everything, SortMode::TitleAsc);
    let shelf = shelf::build_shelf_view(&library, "", &Scope::Everything, SortMode::TitleAsc);
    let covers = shelf
        .sections
        .iter()
        .flat_map(|s| &s.shelves)
        .flat_map(|s| &s.covers)
        .map(|c| shelf_cover(c, 1, None));
    let titles: Vec<_> = covers.map(|cover| cover.tooltip.to_string()).collect();
    assert_eq!(titles, ["Alpha (1999)", "Beta (2001)", "Show (2019)"]);
    for (key, title) in ["a.mkv", "b.mkv", "s1e2.mkv"].into_iter().zip(&titles) {
        assert_eq!(list.rows[list.index[key]].tooltip.as_str(), title.as_str());
        let info = build_details_state(&library, key, false, None).unwrap();
        if info.is_episode {
            assert_eq!(info.tooltip.as_str(), "North Shore (2019)");
            assert_eq!(info.show_tooltip.as_str(), title.as_str());
        } else {
            assert_eq!(info.tooltip.as_str(), title.as_str());
        }
    }
    let panel = build_series_panel(&library, "id:tt1000001", "Season 1", |_| None).unwrap();
    assert_eq!(panel.state.tooltip.as_str(), "Show (2019)");
    let missing = build_catalog_view(&library, "", &Scope::MissingRatings, SortMode::TitleAsc);
    assert_eq!(
        panel.rows[panel.index["s1e2.mkv"]].tooltip.as_str(),
        "North Shore (2019)"
    );
    assert_eq!(
        missing.rows[missing.index["s1e2.mkv"]].tooltip.as_str(),
        "North Shore (2019)"
    );
}

#[test]
fn info_genre_is_shared_between_the_series_and_all_its_episodes() {
    let mut catalog = catalog();
    let group = catalog.entries["s1e1.mkv"].series_group_key().unwrap();
    let show = shelf::CoverTarget::Series(&group);
    let episode = shelf::CoverTarget::Movie("s1e2.mkv");
    let check = |catalog: &AxonDirectoryCatalog, series: &str, first: &str, second: &str| {
        let panel = build_series_panel(catalog, &group, "", |_| None).unwrap();
        assert_eq!(panel.state.genre.as_str(), series);
        for (key, expected) in [("s1e1.mkv", first), ("s1e2.mkv", second)] {
            let info = build_details_state(catalog, key, false, None).unwrap();
            assert_eq!(info.genre.as_str(), expected);
            assert_eq!(info.shelf_index, panel.state.shelf_index);
        }
    };
    // A series can have a saved choice even when one episode has no metadata.
    let AxonCatalogRecord::TvSeriesEpisode { details, .. } =
        catalog.entries.get_mut("s1e2.mkv").unwrap()
    else {
        unreachable!()
    };
    details.genre = "Animation, Adventure".into();
    check(&catalog, "Animation", "", "Animation");
    assert!(shelf::choose_shelf(&mut catalog, show, "Mystery"));
    check(&catalog, "Mystery", "Mystery", "Mystery");
    // A newly discovered episode may not yet have its own copy of the choice.
    catalog
        .entries
        .get_mut("s1e1.mkv")
        .unwrap()
        .set_shelf_genre(String::new());
    check(&catalog, "Mystery", "Mystery", "Mystery");
    assert!(shelf::choose_shelf(&mut catalog, episode, "Comedy"));
    check(&catalog, "Comedy", "Comedy", "Comedy");
    assert!(shelf::choose_shelf(&mut catalog, episode, ""));
    check(&catalog, "Animation", "", "Animation");
    assert_eq!(
        catalog.entries["s1e2.mkv"].genres(),
        ["Animation", "Adventure"]
    );
}

#[test]
fn info_headers_show_one_genre_without_losing_secondary_genres() {
    let mut catalog = catalog();
    for (key, raw, expected, secondary) in [
        ("a.mkv", " N/A, Drama, Adventure", "Drama", "Adventure"),
        ("s1e2.mkv", "Animation, Comedy", "Animation", "Comedy"),
    ] {
        let record = catalog.entries.get_mut(key).unwrap();
        let details = match record {
            AxonCatalogRecord::Movie { details, .. }
            | AxonCatalogRecord::TvSeriesEpisode { details, .. } => details,
        };
        details.genre = raw.into();
        let info = build_details_state(&catalog, key, false, None).unwrap();
        assert_eq!(info.genre.as_str(), expected);
        assert_eq!(catalog.entries[key].genres(), [expected, secondary]);
        let choices = shelf::choices_for_record(&catalog, key).unwrap();
        assert!(choices.values.iter().any(|g| g == secondary));
        assert!(
            build_catalog_view(&catalog, secondary, &Scope::Everything, SortMode::TitleAsc).shown
                > 0
        );
    }
    // The first episode has no genre. Use the next available one.
    let group = catalog.entries["s1e1.mkv"].series_group_key().unwrap();
    let panel = build_series_panel(&catalog, &group, "", |_| None).unwrap();
    assert_eq!(panel.state.genre.as_str(), "Animation");
}

#[test]
fn placeholder_genres_do_not_create_shelves_chooser_entries_or_search_hits() {
    let mut catalog = catalog();
    for (key, record) in &mut catalog.entries {
        let details = match record {
            AxonCatalogRecord::Movie { details, .. }
            | AxonCatalogRecord::TvSeriesEpisode { details, .. } => details,
        };
        details.genre = if key == "b.mkv" {
            "n/a, Drama"
        } else {
            " N/A "
        }
        .into();
    }
    let sidebar = shelf::sidebar_genres(&catalog, 0);
    assert_eq!(
        sidebar.all.movies,
        [("Drama".into(), 1), ("Unsorted".into(), 1)]
    );
    assert_eq!(sidebar.all.television, [("Unsorted".into(), 1)]);
    for key in catalog.entries.keys() {
        let choices = shelf::choices_for_record(&catalog, key).unwrap();
        assert!(
            !choices
                .values
                .iter()
                .any(|value| value.eq_ignore_ascii_case("n/a"))
        );
        let info = build_details_state(&catalog, key, false, None).unwrap();
        assert_eq!(
            info.genre.as_str(),
            if key == "b.mkv" { "Drama" } else { "" }
        );
    }
    let scope = Scope::Everything;
    let sort = SortMode::TitleAsc;
    for (query, count) in [("N/A", 0), ("unsorted", 3), ("Drama", 1)] {
        assert_eq!(
            build_catalog_view(&catalog, query, &scope, sort).shown,
            count
        );
        assert_eq!(
            shelf::build_shelf_view(&catalog, query, &scope, sort).shown,
            count
        );
    }
}

#[test]
fn imported_ratings_follow_the_provider_scale_in_badges_and_sorting() {
    let mut catalog = catalog();
    let scope = Scope::Everything;
    let sort = SortMode::RatingHigh;
    for invalid in ["9e0", "9.44", "NaN", "N/A", "11.0"] {
        let first = catalog.entries.get_mut("s1e1.mkv").unwrap();
        first.set_series_imdb_rating(invalid);
        first.set_imdb_rated_unix_secs(42);
        first.set_title_imdb_rating(invalid);
        catalog
            .entries
            .get_mut("s1e2.mkv")
            .unwrap()
            .set_series_imdb_rating("7.8");
        catalog
            .entries
            .get_mut("a.mkv")
            .unwrap()
            .set_title_imdb_rating(invalid);
        let rows = build_catalog_view(&catalog, "", &scope, sort);
        let covers = shelf::build_shelf_view(&catalog, "", &scope, sort);
        assert_eq!(rows.rows[1].record_key.as_str(), "b.mkv");
        assert!(rows.rows[2].imdb_rating.is_empty());
        assert_eq!(covers.sections[0].shelves[0].covers[1].caption, "1999");
        let panel = build_series_panel(&catalog, "id:tt1000001", "", |_| None).unwrap();
        assert_eq!(panel.state.imdb_rating.as_str(), "7.8");
        assert!(panel.rows[0].imdb_rating.is_empty());
        for key in ["a.mkv", "s1e1.mkv"] {
            assert!(
                build_details_state(&catalog, key, false, None)
                    .unwrap()
                    .imdb_rating
                    .is_empty()
            );
        }
    }
}

#[test]
fn year_sort_and_episode_info_recognise_the_same_four_digit_year() {
    let mut catalog = with_entry("a", episode("tt1000001", "c. 2018–2020", 1, 1));
    catalog
        .entries
        .insert("b".into(), episode("tt1000002", "1999", 1, 1));
    catalog
        .entries
        .insert("c".into(), episode("tt1000003", "12345", 1, 1));
    let list = build_catalog_view(&catalog, "", &Scope::Everything, SortMode::YearNewest);
    let shelves = shelf::build_shelf_view(&catalog, "", &Scope::Everything, SortMode::YearNewest);
    let covers = &shelves.sections[0].shelves[0].covers;
    for (index, group) in ["id:tt1000001", "id:tt1000002", "id:tt1000003"]
        .iter()
        .enumerate()
    {
        let expected = shelf::series_cover_key(group);
        assert_eq!(list.rows[index + 1].record_key.as_str(), expected.as_str());
        assert_eq!(covers[index].key, expected);
    }
    let info = build_details_state(&catalog, "a", false, None).unwrap();
    assert_eq!(info.show_line.as_str(), "Show (S01E01, 2018)");
    assert_eq!(shelf::year_number("12345"), 0);
}

#[test]
fn tied_shows_keep_headers_and_episode_targets_across_missing_rating_batches() {
    crate::Core::resources::worker_limit();
    let mut library = AxonDirectoryCatalog::default();
    for show in 0..259 {
        let series = format!("tt2{show:06}");
        for n in 1..=3 {
            let mut row = episode(&series, "2020", 1, n);
            row.set_watched(n == 1);
            if n == 2 {
                row.set_title_imdb_rating("7.4");
            }
            library
                .entries
                .insert(format!("Series {show}/{n}.mkv"), row);
        }
    }
    library.reindex_series();
    let ordinary = build_catalog_view(&library, "", &Scope::Everything, SortMode::TitleDesc);
    let missing = build_catalog_view(&library, "", &Scope::MissingRatings, SortMode::TitleDesc);
    assert_eq!((ordinary.shown, ordinary.rows.len()), (777, 260));
    assert_eq!(
        (missing.shown, missing.index.len(), missing.rows.len()),
        (518, 518, 777)
    );
    for show in 0..259 {
        let heading = &ordinary.rows[show + 1];
        assert_eq!(
            heading.record_key.as_str(),
            format!("/@series:id:tt2{show:06}")
        );
        assert_eq!(heading.detail.as_str(), "3 episodes · 1 watched");
        assert_eq!(
            missing.rows[show * 3].title.as_str(),
            "Show (2020)  ·  2 missing"
        );
        for n in 1..=3 {
            let key = format!("Series {show}/{n}.mkv");
            assert_eq!(ordinary.index[&key], show + 1);
            if n == 2 {
                assert!(!missing.index.contains_key(&key));
                continue;
            }
            let slot = show * 3 + if n == 1 { 1 } else { 2 };
            let row = &missing.rows[slot];
            assert_eq!(missing.index[&key], slot);
            assert_eq!(row.record_key.as_str(), key);
            assert_eq!(row.watched, n == 1);
            assert_eq!(row.group_end, n == 3);
        }
    }
}

#[test]
fn long_season_and_missing_ratings_share_rows_without_leaking_other_tabs() {
    crate::Core::resources::worker_limit();
    let mut library = AxonDirectoryCatalog::default();
    for n in 1..=275 {
        library
            .entries
            .insert(format!("S1-{n}"), episode("tt1000001", "2024", 1, n));
    }
    let mut second = episode("tt1000001", "2024", 2, 1);
    second.set_title_imdb_rating("8.5");
    library.entries.insert("S2-1".into(), second);
    library.reindex_series();
    let panel = build_series_panel(&library, "id:tt1000001", "Season 1", |_| None).unwrap();
    let missing = build_catalog_view(&library, "", &Scope::MissingRatings, SortMode::TitleAsc);
    assert_eq!(panel.rows.len(), 275);
    assert_eq!(panel.rows, missing.rows[1..]);
    for n in 1..=275 {
        let key = format!("S1-{n}");
        assert_eq!(panel.index[&key], n - 1);
        assert_eq!(missing.index[&key], n);
        assert_eq!(panel.rows[n - 1].group_end, n == 275);
    }
    let panel = build_series_panel(&library, "id:tt1000001", "Season 2", |_| None).unwrap();
    assert_eq!(panel.rows.len(), 1);
    assert_eq!(panel.rows[0].record_key.as_str(), "S2-1");
    assert!(!panel.state.missing_episode_ratings);
}

#[test]
fn a_series_is_one_row_however_many_episodes_it_has() {
    let mut catalog = catalog();
    for (key, season, number) in [("s1e3.mkv", 1, 3), ("s2e1.mkv", 2, 1), ("sp.mkv", 0, 1)] {
        catalog.entries.insert(
            key.into(),
            episode("tt1000001", "2019 - 2023", season, number),
        );
    }
    let view = build_catalog_view(&catalog, "", &tv_genre("Unsorted"), SortMode::TitleAsc);
    assert_eq!(kinds(&view), vec![ROW_SECTION, ROW_SERIES]);
    assert_eq!(view.rows[1].detail.as_str(), "5 episodes");
    assert_eq!(view.shown, 5);
    // Every episode points at its series' row, whose counts a watched mark changes.
    assert_eq!(view.index.len(), 5);
    assert!(view.index.values().all(|&row| row == 1));
    // The Episodes button opens the series page. An episode
    // record whose episode link is just the series link shows no episode link there.
    let panel = build_series_panel(&catalog, "id:tt1000001", "", |_| None).unwrap();
    assert_eq!(panel.state.cover_key, view.rows[1].record_key);
    let first_episode = &panel.rows[panel.index["s1e1.mkv"]];
    assert_eq!(first_episode.title.as_str(), "Episode 1 · S01E01");
    assert_eq!(first_episode.imdb_url.as_str(), "");
}

#[test]
fn list_cover_and_series_actions_agree_on_the_matched_episode() {
    let mut cat = catalog();
    let group = "id:tt1000001";
    let selected = "s1e2.mkv";
    let record = cat.entries.get_mut(selected).unwrap();
    if let AxonCatalogRecord::TvSeriesEpisode { episode_name, .. } = record {
        *episode_name = "North Shore".into();
    }
    record.set_watched(true);
    assert_eq!(shelf::next_episode(&cat, group).unwrap(), "s1e1.mkv");
    for query in ["Show.S01E02.mkv", "North Shore", "north sho"] {
        let scope = Scope::Everything;
        let list = build_catalog_view(&cat, query, &scope, SortMode::TitleAsc);
        let shelf = shelf::build_shelf_view(&cat, query, &scope, SortMode::TitleAsc);
        let cover = &shelf.sections[0].shelves[0].covers[0];
        let row = &list.rows[1];
        assert_eq!(row.episode_label.as_str(), "S01E02 · North Shore");
        assert_eq!(cover.next, row.episode_label.as_str());
        assert!(shelf_cover(cover, 1, None).matched_episode);
        let rendered = shelf_cover(cover, 1, None);
        assert_eq!(rendered.tooltip.as_str(), "Show (2019)");
        assert_eq!(row.tooltip, rendered.tooltip);
        assert!(rendered.label.contains("Match · S01E02 · North Shore"));
        assert!(!rendered.label.contains("Next:"));
        assert_eq!(
            row.detail.as_str(),
            "S01E02 · North Shore  ·  2 episodes · 1 watched"
        );
        assert_eq!(
            series_detail("2 episodes · 2 watched", &row.episode_label),
            "S01E02 · North Shore  ·  2 episodes · 2 watched"
        );
        assert_eq!(
            shelf::landing::series_action_target(&cat, group, &scope, query),
            Ok(Some(selected))
        );
        assert_eq!(
            shelf::landing::series_landing(&cat, group, &scope, query),
            ("Season 1".into(), Some(selected.into()))
        );
    }
    assert_eq!(
        shelf::landing::series_action_target(&cat, group, &Scope::Everything, "Show"),
        Ok(None)
    );
    assert_eq!(
        shelf::landing::series_action_target(&cat, group, &Scope::ContinueWatching, ""),
        Ok(Some("s1e1.mkv"))
    );
    cat.entries.remove(selected);
    assert!(
        shelf::landing::series_action_target(&cat, group, &Scope::Everything, "North Shore")
            .is_err()
    );
}

#[test]
fn missing_titles_use_filenames_across_views_without_changing_the_catalogue() {
    let mut film = movie("  ", "2022", "", false);
    film.set_raw_filename("Film.mkv".into());
    let mut catalog = with_entry("Film.mkv", film);
    for ep in [1, 2] {
        let mut record = episode("tt1000001", "2021", 1, ep);
        if let AxonCatalogRecord::TvSeriesEpisode { show_name, .. } = &mut record {
            show_name.clear();
        }
        catalog.entries.insert(record.raw_filename().into(), record);
    }
    for (name, year, count) in [("Film.mkv", "2022", 1), ("Show.S01E01.mkv", "2021", 2)] {
        let title = format!("{name} ({year})");
        let rows = build_catalog_view(&catalog, &title, &Scope::Everything, SortMode::TitleAsc);
        let shelf =
            shelf::build_shelf_view(&catalog, &title, &Scope::Everything, SortMode::TitleAsc);
        assert_eq!((rows.shown, shelf.shown), (count, count));
        assert_eq!(rows.rows[1].title.as_str(), title.as_str());
        let cover = &shelf.sections[0].shelves[0].covers[0];
        assert_eq!(cover.title, name);
        let expected = if count == 1 {
            "Film (2022)"
        } else {
            "Show (2021)"
        };
        assert_eq!(rows.rows[1].tooltip.as_str(), expected);
        assert_eq!(shelf_cover(cover, 1, None).tooltip.as_str(), expected);
    }
    // The fallback title with its year describes the series. The bare filename
    // must still point to its own episode instead of including the second file.
    let filename = "Show.S01E01.mkv";
    check_tv_search(&catalog, filename, 1);
    assert_eq!(
        shelf::landing::series_action_target(
            &catalog,
            "id:tt1000001",
            &Scope::Everything,
            filename
        ),
        Ok(Some(filename))
    );
    let film = build_details_state(&catalog, "Film.mkv", false, None).unwrap();
    assert_eq!(film.headline.as_str(), "Film.mkv (2022)");
    let panel = build_series_panel(&catalog, "id:tt1000001", "", |_| None).unwrap();
    assert_eq!(panel.state.title.as_str(), "Show.S01E01.mkv");
    let info = build_details_state(&catalog, "Show.S01E02.mkv", false, None).unwrap();
    assert_eq!(info.show_line.as_str(), "Show.S01E01.mkv (S01E02, 2021)");
    assert_eq!(shelf::series_name(catalog.entries.values()), "");
}

#[test]
fn unavailable_show_titles_use_a_known_name_then_the_filename() {
    let mut library = catalog();
    let group = "id:tt1000001";
    for (key, expected) in [("s1e1.mkv", "Show"), ("s1e2.mkv", "Show.S01E01.mkv")] {
        let row = library.entries.get_mut(key).unwrap();
        if let AxonCatalogRecord::TvSeriesEpisode { show_name, .. } = row {
            *show_name = " n/a ".into();
        }
        let panel = build_series_panel(&library, group, "", |_| None).unwrap();
        assert_eq!(panel.state.title, expected);
        let info = build_details_state(&library, "s1e1.mkv", false, None).unwrap();
        assert_eq!(
            info.show_line.as_str(),
            format!("{expected} (S01E01, 2019)")
        );
        let prompt = crate::Core::deletion::plan(&library, "s1e1.mkv", "Recycle Bin").unwrap();
        assert!(prompt.title.starts_with(&format!("{expected} · ")));
        check_tv_search(&library, "Show.S01E02.mkv", 1);
        check_tv_search(&library, "S01E02", 0);
    }
    let panel = build_series_panel(&library, group, "", |_| None).unwrap();
    assert_eq!(panel.state.title, "Show.S01E01.mkv");
    assert_eq!(shelf::series_name(library.entries.values()), "");
}

#[test]
fn a_missing_first_show_name_uses_the_next_named_episode_in_every_view() {
    let mut catalog = catalog();
    let first = catalog.entries.get_mut("s1e1.mkv").unwrap();
    first.set_watched(true);
    if let AxonCatalogRecord::TvSeriesEpisode { show_name, .. } = first {
        *show_name = "  ".into();
    }
    let group = "id:tt1000001";
    let title = "Show (2019 - Present)";
    assert_eq!(shelf::series_title(&catalog, group).as_deref(), Some(title));
    let list = build_catalog_view(&catalog, title, &Scope::Everything, SortMode::TitleAsc);
    let covers = shelf::build_shelf_view(&catalog, title, &Scope::Everything, SortMode::TitleAsc);
    assert_eq!((list.shown, covers.shown), (2, 2));
    assert_eq!(list.rows[1].title.as_str(), title);
    let cover = &covers.sections[0].shelves[0].covers[0];
    assert_eq!(
        (cover.title.as_str(), cover.progress.as_str()),
        ("Show", "1/2")
    );
    let panel = build_series_panel(&catalog, group, "", |_| None).unwrap();
    assert_eq!(panel.state.title.as_str(), "Show");
    let details = build_details_state(&catalog, "s1e1.mkv", false, None).unwrap();
    assert_eq!(details.show_line.as_str(), "Show (S01E01, 2019)");
}

#[test]
fn a_series_row_links_to_tvdb_when_any_episode_has_it() {
    // The first episode knows the series on TVDb (and not on IMDb); the second on IMDb.
    let mut catalog = catalog();
    if let Some(AxonCatalogRecord::TvSeriesEpisode {
        series_imdb_url,
        series_tvdb_id,
        episode_tvdb_id,
        ..
    }) = catalog.entries.get_mut("s1e1.mkv")
    {
        series_imdb_url.clear();
        *series_tvdb_id = "81189".into();
        *episode_tvdb_id = "349232".into();
    }
    let view = build_catalog_view(&catalog, "", &tv_genre("Unsorted"), SortMode::TitleAsc);
    let panel = build_series_panel(&catalog, "id:tt1000001", "", |_| None).unwrap();
    assert_eq!(view.rows[1].link_label.as_str(), "Series Info");
    assert_eq!(
        view.rows[1].imdb_url.as_str(),
        "https://thetvdb.com/dereferrer/series/81189"
    );
    assert_eq!(view.rows[1].imdb_url, panel.state.imdb_url);
    assert_eq!(panel.state.link_label.as_str(), "Series Info");
    // In the panel, an episode's row has no link button (its Episode Info opens its info
    // page); its context menu opens its own page: the episode TVDb identified, its TVDb
    // page; the other has no page of its own (its IMDb link is the series'), so nothing.
    let first = &panel.rows[panel.index["s1e1.mkv"]];
    assert_eq!(
        (
            first.imdb_url.as_str(),
            first.link_label.as_str(),
            first.menu_link.as_str()
        ),
        (
            "https://thetvdb.com/dereferrer/episode/349232",
            "",
            "Open on TVDb"
        )
    );
    let second = &panel.rows[panel.index["s1e2.mkv"]];
    assert_eq!(
        (
            second.imdb_url.as_str(),
            second.link_label.as_str(),
            second.menu_link.as_str()
        ),
        ("", "", "Open on TVDb")
    );
    // Each episode's info page opens the same page as its context menu: the episode's own,
    // never the series' (Series Info opens that).
    for (key, page) in [
        ("s1e1.mkv", "https://thetvdb.com/dereferrer/episode/349232"),
        ("s1e2.mkv", ""),
    ] {
        let state = build_details_state(&catalog, key, false, None).unwrap();
        assert_eq!(
            (state.imdb_url.as_str(), state.link_label.as_str()),
            (page, "Open on TVDb"),
            "{key}"
        );
    }
    // Not on TVDb: the series' IMDb page, from the episode that has it.
    if let Some(AxonCatalogRecord::TvSeriesEpisode { series_tvdb_id, .. }) =
        catalog.entries.get_mut("s1e1.mkv")
    {
        series_tvdb_id.clear();
    }
    let view = build_catalog_view(&catalog, "", &tv_genre("Unsorted"), SortMode::TitleAsc);
    assert_eq!(view.rows[1].link_label.as_str(), "Series Info");
    assert_eq!(
        view.rows[1].imdb_url.as_str(),
        "https://www.imdb.com/title/tt1000001/"
    );
}

#[test]
fn a_series_page_shows_what_the_series_is_about_once_it_is_known() {
    let mut catalog = catalog();
    let panel = build_series_panel(&catalog, "id:tt1000001", "", |_| None).unwrap();
    assert_eq!(panel.state.plot.as_str(), "");
    // Kept on one episode (the others were catalogued before): the page shows it.
    catalog
        .entries
        .get_mut("s1e2.mkv")
        .unwrap()
        .set_series_plot("A show about a show.");
    let panel = build_series_panel(&catalog, "id:tt1000001", "", |_| None).unwrap();
    assert_eq!(panel.state.plot.as_str(), "A show about a show.");
    // An episode's info page keeps the episode's own plot.
    let state = build_details_state(&catalog, "s1e2.mkv", false, None).unwrap();
    assert_eq!(state.plot.as_str(), "");
}

#[test]
fn a_series_page_shows_imdbs_rating_of_the_series_once_it_is_known() {
    let mut catalog = catalog();
    let panel = build_series_panel(&catalog, "id:tt1000001", "", |_| None).unwrap();
    assert_eq!(panel.state.imdb_rating.as_str(), "");
    // Kept on one episode (the others were catalogued before): the page shows it.
    catalog
        .entries
        .get_mut("s1e2.mkv")
        .unwrap()
        .set_series_imdb_rating("8.7");
    let panel = build_series_panel(&catalog, "id:tt1000001", "", |_| None).unwrap();
    assert_eq!(panel.state.imdb_rating.as_str(), "8.7");
    // An episode's info page shows the episode's own rating (it has none), never the
    // series'.
    let state = build_details_state(&catalog, "s1e2.mkv", false, None).unwrap();
    assert_eq!(state.imdb_rating.as_str(), "");
}

#[test]
fn missing_episode_titles_use_the_same_position_in_info_and_the_panel() {
    for name in ["N/A", " n/a ", "Episode", " "] {
        let mut record = episode("tt1000001", "2020", 2, 5);
        if let AxonCatalogRecord::TvSeriesEpisode { episode_name, .. } = &mut record {
            *episode_name = name.into();
        }
        let catalog = with_entry("a.mkv", record);
        let state = build_details_state(&catalog, "a.mkv", false, None).unwrap();
        assert_eq!(state.headline.as_str(), "Show (S02E05, 2020)");
        assert_eq!(state.show_line.as_str(), "");
        let panel = build_series_panel(&catalog, "id:tt1000001", "", |_| None).unwrap();
        assert_eq!(panel.rows[0].title.as_str(), "S02E05");
        assert_eq!(panel.rows[0].tooltip.as_str(), "Show (2020)");
        assert_eq!(state.tooltip, panel.rows[0].tooltip);
    }
}

#[test]
fn episode_tooltips_hide_generated_positions_but_keep_numeric_titles() {
    for (name, expected) in [
        ("Episode #2.5", "Show (2020)"),
        ("Episode 5", "Show (2020)"),
        ("S2E5", "Show (2020)"),
        ("02x05", "Show (2020)"),
        ("S02E05.mkv", "Show (2020)"),
        ("Chapter 5", "Chapter 5 (2020)"),
        ("24", "24 (2020)"),
        ("9-1-1", "9-1-1 (2020)"),
    ] {
        let mut record = episode("tt1000001", "2020", 2, 5);
        if let AxonCatalogRecord::TvSeriesEpisode { episode_name, .. } = &mut record {
            *episode_name = name.into();
        }
        let catalog = with_entry("a.mkv", record);
        let info = build_details_state(&catalog, "a.mkv", false, None).unwrap();
        let panel = build_series_panel(&catalog, "id:tt1000001", "", |_| None).unwrap();
        let missing = build_catalog_view(&catalog, "", &Scope::MissingRatings, SortMode::TitleAsc);
        assert_eq!(info.tooltip.as_str(), expected, "{name}");
        assert_eq!(panel.rows[0].tooltip.as_str(), expected, "{name}");
        assert_eq!(
            missing.rows[missing.index["a.mkv"]].tooltip.as_str(),
            expected,
            "{name}"
        );
    }
}

#[test]
fn an_episodes_info_page_has_its_own_name_over_its_show_season_episode_and_year() {
    let catalog = with_entry("e.mkv", episode("tt1", "2008 - 2013", 5, 14));
    let state = build_details_state(&catalog, "e.mkv", false, None).unwrap();
    assert_eq!(state.headline.as_str(), "Episode 14");
    assert_eq!(state.show_line.as_str(), "Show (S05E14, 2008)");
    assert!(state.is_episode && !state.manual_match);
    // Its button opens the episode's own page, never its series' (its IMDb link here is the
    // series', so it has none to open).
    assert_eq!(
        (state.imdb_url.as_str(), state.link_label.as_str()),
        ("", "Open on TVDb")
    );
    // TVDb identified the episode: its button opens the episode's page there.
    let mut on_tvdb = episode("tt1", "2008 - 2013", 5, 14);
    if let AxonCatalogRecord::TvSeriesEpisode {
        series_tvdb_id,
        episode_tvdb_id,
        ..
    } = &mut on_tvdb
    {
        *series_tvdb_id = "81189".into();
        *episode_tvdb_id = "349232".into();
    }
    let catalog = with_entry("e.mkv", on_tvdb);
    let state = build_details_state(&catalog, "e.mkv", false, None).unwrap();
    assert_eq!(
        (state.imdb_url.as_str(), state.link_label.as_str()),
        (
            "https://thetvdb.com/dereferrer/episode/349232",
            "Open on TVDb"
        )
    );
    // An episode with no name is titled with its show, numbers and year.
    let mut nameless = episode("tt1", "2008 - 2013", 5, 14);
    if let AxonCatalogRecord::TvSeriesEpisode { episode_name, .. } = &mut nameless {
        *episode_name = " ".into();
    }
    let catalog = with_entry("e.mkv", nameless);
    let state = build_details_state(&catalog, "e.mkv", false, None).unwrap();
    assert_eq!(state.headline.as_str(), "Show (S05E14, 2008)");
    assert_eq!(state.show_line.as_str(), "");
    for (years, title) in [
        ("2019", "Show (S01E02, 2019)"),
        ("2008 - Present", "Show (S01E02, 2008)"),
        ("Unknown", "Show (S01E02)"),
        ("", "Show (S01E02)"),
        ("12345", "Show (S01E02)"),
    ] {
        assert_eq!(
            details_headline(&episode("tt1", years, 1, 2), "", ""),
            title,
            "{years:?}"
        );
    }
    // An episode numbered only within its show (`Episode 3`) has no season to show.
    let mut no_season = episode("", "1988", 1, 3);
    if let AxonCatalogRecord::TvSeriesEpisode {
        season_number,
        show_name,
        episode_name,
        ..
    } = &mut no_season
    {
        *season_number = None;
        *show_name = "Northern Lanterns".into();
        *episode_name = "Maria".into();
    }
    assert_eq!(
        details_headline(&no_season, "", ""),
        "Northern Lanterns (Episode 3, 1988)"
    );
    let group = no_season.series_group_key().unwrap();
    let catalog = with_entry("Lanterns/3.mkv", no_season);
    let panel = build_series_panel(&catalog, &group, "", |_| None).expect("the series panel opens");
    let titles: Vec<&str> = panel.rows.iter().map(|row| row.title.as_str()).collect();
    assert_eq!(titles, ["Maria: Episode 3"]);
    assert_eq!(panel.state.tabs.row_data(0).unwrap().as_str(), "Episodes");
}

#[test]
fn titles_without_a_year_have_no_empty_brackets() {
    let mut catalog = catalog();
    catalog
        .entries
        .insert("home.mp4".into(), movie("Holiday 2019", "", "", false));
    let view = build_catalog_view(&catalog, "holiday", &Scope::Everything, SortMode::TitleAsc);
    assert_eq!(view.rows[1].title.as_str(), "Holiday 2019");
    let details = build_details_state(&catalog, "home.mp4", false, None).unwrap();
    assert_eq!(details.headline.as_str(), "Holiday 2019");
    assert_eq!(movie_display_title("Alpha", "1999"), "Alpha (1999)");
    assert_eq!(movie_display_title("Alpha", " Unknown "), "Alpha");
}

#[test]
fn poster_fallback_can_use_a_verified_series_link_from_a_hidden_extra() {
    let linked = |id, n| {
        let mut record = episode(id, "2019", 1, n);
        if let AxonCatalogRecord::TvSeriesEpisode { series_tmdb_id, .. } = &mut record {
            *series_tmdb_id = "42".into();
        }
        record
    };
    let mut catalog = with_entry("show.mkv", linked("", 1));
    let mut extra = linked("tt1000001", 2);
    extra.set_poster_url("https://example.invalid/hidden.jpg".into());
    let mut hidden = BTreeMap::from([("extras/second.mkv".into(), extra)]);
    catalog.reindex_series_with_hidden(&hidden);
    let expected = (String::new(), "tt1000001".to_string());
    let (_, url, id) = entry_poster_source(&catalog, "show.mkv").unwrap();
    assert_eq!((url, id), expected);
    build_series_panel(&catalog, "id:tt1000001", "", |source| {
        assert_eq!(source, &expected);
        None
    })
    .unwrap();
    let view = shelf::build_shelf_view(&catalog, "", &Scope::Everything, SortMode::TitleAsc);
    let cover = &view.sections[0].shelves[0].covers[0];
    assert!(cover.poster_url.is_empty());
    assert_eq!(cover.poster_imdb_id, "tt1000001");
    hidden.insert("extras/third.mkv".into(), linked("tt1000002", 3));
    catalog.reindex_series_with_hidden(&hidden);
    assert_eq!(entry_poster_source(&catalog, "show.mkv").unwrap().2, "");
}

#[test]
fn matching_movie_copies_keep_their_folders_out_of_title_tooltips() {
    let mut library = AxonDirectoryCatalog::default();
    let first = "HD/Arrival.mkv";
    let second = "UHD/Arrival.mkv";
    let unique = "Archive/Another.mkv";
    for (key, title, watched) in [
        (first, "Arrival", true),
        (second, "Arrival", false),
        (unique, "Another", false),
    ] {
        library
            .entries
            .insert(key.into(), movie(title, "2016", "8.0", watched));
    }
    let list = build_catalog_view(&library, "Arrival", &Scope::Everything, SortMode::TitleAsc);
    assert_eq!(list.shown, 2);
    let shelf =
        shelf::build_shelf_view(&library, "Arrival", &Scope::Everything, SortMode::TitleAsc);
    for key in [first, second] {
        let path = scanner::shown_key(key);
        let row = &list.rows[list.index[key]];
        assert_eq!(row.record_key.as_str(), key);
        assert_eq!(row.detail.as_str(), path);
        let cover = shelf.sections[0].shelves[0]
            .covers
            .iter()
            .find(|c| c.key == shelf::movie_cover_key(key))
            .unwrap();
        assert!(cover_label(cover).ends_with(&path));
        assert_eq!(row.tooltip.as_str(), "Arrival (2016)");
        assert_eq!(shelf_cover(cover, 1, None).tooltip, row.tooltip);
        assert_eq!(cover.watched, key == first);
    }
    let left = Scope::AllMovies {
        filter: shelf::BrowseFilter::Unwatched,
    };
    let list = build_catalog_view(&library, "", &left, SortMode::TitleAsc);
    assert_eq!(list.rows[list.index[second]].detail.as_str(), "Arrival.mkv");
    assert_eq!(list.rows[list.index[unique]].detail.as_str(), "Another.mkv");
}

#[test]
fn search_names_the_matching_edition_in_list_and_cover_label_only_for_shared_positions() {
    let mut library = AxonDirectoryCatalog::default();
    for (key, season) in [
        ("HD/Finale.mkv", 2),
        ("UHD/Finale.mkv", 2),
        ("Other/Finale.mkv", 1),
    ] {
        let mut rec = episode("tt1000001", "2019", season, 5);
        rec.set_raw_filename("Finale.mkv".into());
        if let AxonCatalogRecord::TvSeriesEpisode { episode_name, .. } = &mut rec {
            *episode_name = "North Shore".into();
        }
        library.entries.insert(key.into(), rec);
    }
    let scope = Scope::Everything;
    for key in ["HD/Finale.mkv", "UHD/Finale.mkv", "Other/Finale.mkv"] {
        let query = format!(r#""{key}""#);
        let list = build_catalog_view(&library, &query, &scope, SortMode::TitleAsc);
        let shelf = shelf::build_shelf_view(&library, &query, &scope, SortMode::TitleAsc);
        assert_eq!((list.shown, shelf.shown), (1, 1));
        let cover = &shelf.sections[0].shelves[0].covers[0];
        let label = if key.starts_with("Other/") {
            "S01E05 · North Shore".to_string()
        } else {
            format!("S02E05 · North Shore · {}", scanner::shown_key(key))
        };
        assert_eq!(list.rows[1].episode_label.as_str(), label);
        assert_eq!(cover.next, label);
        assert!(cover_label(cover).contains(&label));
        assert_eq!(shelf_cover(cover, 1, None).tooltip.as_str(), "Show (2019)");
        assert_eq!(
            shelf::landing::series_action_target(&library, "id:tt1000001", &scope, &query),
            Ok(Some(key))
        );
    }
    for code in ["S02E05", "2x5", "02x05", "E05"] {
        check_tv_search(&library, code, 0);
    }
}

#[test]
fn identical_episode_filenames_show_their_folders_in_the_season_and_missing_ratings() {
    let mut library = AxonDirectoryCatalog::default();
    let names = ["HD/Show.S01E01.mkv", "UHD/Show.S01E01.mkv"];
    let mut ep = episode("tt1000001", "2019", 1, 1);
    assert!(ep.set_episode_imdb_id("tt1000050"));
    for key in names {
        library.entries.insert(key.into(), ep.clone());
    }
    let unique = "HD/Show.S01E02.mkv";
    let mut next = episode("tt1000001", "2019", 1, 2);
    assert!(next.set_episode_imdb_id("tt1000051"));
    library.entries.insert(unique.into(), next);
    let panel = build_series_panel(&library, "id:tt1000001", "Season 1", |_| None).unwrap();
    let missing = build_catalog_view(&library, "", &Scope::MissingRatings, SortMode::TitleAsc);
    for key in names {
        let row = &panel.rows[panel.index[key]];
        assert_eq!(row.record_key.as_str(), key);
        assert_eq!(row.detail.as_str(), scanner::shown_key(key));
        assert_eq!(missing.rows[missing.index[key]].detail, row.detail);
    }
    assert_eq!(
        panel.rows[panel.index[unique]].detail.as_str(),
        "Show.S01E02.mkv"
    );
    assert_eq!(
        missing.rows[missing.index[unique]].detail.as_str(),
        "Show.S01E02.mkv"
    );
}

#[test]
fn last_check_explains_the_same_file_in_the_season_and_the_gap_list() {
    let mut first = episode("tt1000001", "2019", 2, 13);
    assert!(first.set_episode_imdb_id("tt1000050"));
    let mut catalog = with_entry("first.mkv", first.clone());
    catalog.entries.insert("copy.mkv".into(), first.clone());
    let hidden = BTreeMap::new();
    for reason in [
        "No score in IMDb data",
        "Episode not listed",
        "Episode link conflict",
        "Title not verified",
    ] {
        let notes = RatingNotes::for_test("first.mkv", &first, reason);
        let list = build_catalog_view_with_hidden(
            &catalog,
            &hidden,
            &notes,
            "",
            &Scope::MissingRatings,
            SortMode::TitleAsc,
        );
        let season = build_series_panel_with_hidden(
            &catalog,
            &hidden,
            &notes,
            "id:tt1000001",
            "Season 2",
            |_| None,
        )
        .unwrap();
        assert_eq!(list.shown, 2);
        assert_eq!(season.rows.len(), 2);
        for key in ["first.mkv", "copy.mkv"] {
            let row = &list.rows[list.index[key]];
            let panel_row = &season.rows[season.index[key]];
            assert_eq!(
                row.rating_note.as_str(),
                if key == "first.mkv" { reason } else { "" }
            );
            assert_eq!(row.rating_note, panel_row.rating_note);
            assert_eq!(row.detail, panel_row.detail);
            assert_eq!(row.detail.as_str(), first.raw_filename());
            assert!(row.imdb_rating.is_empty());
        }
    }
}

#[test]
fn a_long_episode_label_does_not_share_the_elided_field_with_its_number() {
    let long = "A very long season finale ".repeat(20);
    for (season, number, label, position) in [
        (Some(1), 4, long.trim(), "S01E04"),
        (Some(0), 18, "s00e18", "S00E18"),
        (Some(1976), 312, "Episode", "S1976E312"),
        (None, 14, "Episode 14", "Episode 14"),
        (None, 124, long.trim(), "Episode 124"),
    ] {
        let mut item = episode("tt1000001", "2019", 1, number);
        if let AxonCatalogRecord::TvSeriesEpisode {
            episode_name,
            season_number,
            ..
        } = &mut item
        {
            *episode_name = label.into();
            *season_number = season;
        }
        let catalog = with_entry("a", item);
        let list = build_catalog_view(&catalog, "", &Scope::MissingRatings, SortMode::TitleAsc);
        let panel = build_series_panel(&catalog, "id:tt1000001", "", |_| None).unwrap();
        for row in [&list.rows[list.index["a"]], &panel.rows[0]] {
            assert_eq!(row.episode_position.as_str(), position);
            assert_eq!(
                row.episode_label.as_str(),
                if label == long.trim() { label } else { "" }
            );
            assert!(row.title.ends_with(position));
        }
    }
}

#[test]
fn episode_badges_and_info_agree_after_refresh() {
    let mut catalog = AxonDirectoryCatalog::default();
    for number in 1..=13 {
        let mut row = episode("tt1000001", "2019", 1, number);
        row.set_series_imdb_rating("6.0");
        row.set_title_imdb_rating(match number {
            4 => "",
            5 => "N/A",
            6 => "11.0",
            _ => " 7.5 ",
        });
        row.set_imdb_rated_unix_secs(100);
        catalog.entries.insert(format!("s1e{number}.mkv"), row);
    }
    let panel = build_series_panel(&catalog, "id:tt1000001", "Season 1", |_| None).unwrap();
    assert_eq!(panel.state.imdb_rating.as_str(), "6.0");
    assert!(panel.state.missing_episode_ratings);
    assert_eq!(panel.rows.len(), 13);
    for row in &panel.rows {
        let key = row.record_key.as_str();
        let missing = matches!(key, "s1e4.mkv" | "s1e5.mkv" | "s1e6.mkv");
        let info = build_details_state(&catalog, key, false, None).unwrap();
        assert_eq!(row.imdb_rating.as_str(), if missing { "" } else { "7.5" });
        assert_eq!(info.imdb_rating, row.imdb_rating);
        if missing {
            catalog
                .entries
                .get_mut(key)
                .unwrap()
                .set_title_imdb_rating("8.1");
        }
    }
    let updated = build_series_panel(&catalog, "id:tt1000001", "Season 1", |_| None).unwrap();
    assert_eq!(updated.rows.len(), 13);
    assert!(!updated.state.missing_episode_ratings);
    assert!(updated.rows.iter().all(|row| !row.imdb_rating.is_empty()));
}

#[test]
fn the_series_panel_lists_one_season_per_tab() {
    let mut catalog = catalog();
    catalog
        .entries
        .insert("sp.mkv".into(), episode("tt1000001", "2019 - 2023", 0, 1));
    catalog
        .entries
        .insert("s2e1.mkv".into(), episode("tt1000001", "2019 - 2023", 2, 1));
    catalog
        .entries
        .get_mut("s1e1.mkv")
        .unwrap()
        .set_watched(true);
    let mut asked = None;
    let panel = build_series_panel(&catalog, "id:tt1000001", "Season 1", |source| {
        asked = Some(source.clone());
        None
    })
    .unwrap();
    assert_eq!(asked, Some((String::new(), "tt1000001".to_string())));
    assert!(!panel.state.has_poster);
    // The seasons from the first, then the specials.
    let tabs: Vec<String> = panel.state.tabs.iter().map(|t| t.to_string()).collect();
    assert_eq!(tabs, ["Season 1", "Season 2", "Specials"]);
    assert_eq!(panel.state.tab_index, 0);
    // Only the chosen season's episodes, with no heading: the tab names the season.
    let shape: Vec<(i32, &str, bool)> = panel
        .rows
        .iter()
        .map(|r| (r.kind, r.title.as_str(), r.group_end))
        .collect();
    assert_eq!(
        shape,
        [
            (ROW_EPISODE, "Episode 1 · S01E01", false),
            (ROW_EPISODE, "Episode 2 · S01E02", true),
        ]
    );
    assert_eq!(panel.index.len(), 2);
    assert_eq!(panel.index["s1e2.mkv"], 1);
    for (key, &row) in &panel.index {
        assert_eq!(panel.rows[row].record_key.as_str(), key);
    }
    assert!(panel.rows[0].watched);
    // Season 1 is partly watched: its Mark button marks it watched; once all of it is, the
    // button is greyed out.
    assert!(!panel.state.season_watched);
    let mut all_watched = catalog.clone();
    all_watched
        .entries
        .get_mut("s1e2.mkv")
        .unwrap()
        .set_watched(true);
    let season = build_series_panel(&all_watched, "id:tt1000001", "Season 1", |_| None).unwrap();
    assert!(season.state.season_watched);
    assert_eq!(
        season_mark_keys(&all_watched, "id:tt1000001", "Season 1", &season.index),
        ["s1e1.mkv", "s1e2.mkv"]
    );
    let specials = build_series_panel(&catalog, "id:tt1000001", "Specials", |_| None).unwrap();
    assert!(!specials.state.season_watched);
    assert_eq!(specials.state.tab_index, 2);
    let titles: Vec<&str> = specials.rows.iter().map(|r| r.title.as_str()).collect();
    assert_eq!(titles, ["Episode 1 · S00E01"]);
    // No tab chosen, or one whose season is gone: the first season.
    for tab in ["", "Season 9"] {
        let panel = build_series_panel(&catalog, "id:tt1000001", tab, |_| None).unwrap();
        assert_eq!(panel.state.tab_index, 0, "{tab:?}");
        let titles: Vec<&str> = panel.rows.iter().map(|r| r.title.as_str()).collect();
        assert_eq!(
            titles,
            ["Episode 1 · S01E01", "Episode 2 · S01E02"],
            "{tab:?}"
        );
    }
    assert_eq!(panel.state.title.as_str(), "Show");
    assert_eq!(
        panel.state.subtitle.as_str(),
        "2019 - Present · 4 episodes · 1 watched"
    );
    assert_eq!(panel.state.cover_key.as_str(), "/@series:id:tt1000001");
    assert_eq!(
        panel.state.imdb_url.as_str(),
        "https://www.imdb.com/title/tt1000001/"
    );
    assert!(build_series_panel(&catalog, "id:tt0000000", "", |_| None).is_none());
}

#[test]
fn continue_watching_menu_and_show_page_follow_the_named_episode_across_seasons() {
    let mut library = AxonDirectoryCatalog::default();
    let scope = Scope::ContinueWatching;
    let group = "id:tt1000001";
    let first = "Show/Season 1/Show.S01E01.mkv";
    let next = "Show/Season 2/Show.S02E01.mkv";
    let last = "Show/Season 2/Show.S02E02.mkv";
    for (key, season, ep) in [(first, 1, 1), (next, 2, 1), (last, 2, 2)] {
        library
            .entries
            .insert(key.into(), episode("tt1000001", "2019", season, ep));
    }
    assert!(shelf::landing::series_action_target(&library, group, &scope, "").is_err());
    library.entries.get_mut(first).unwrap().set_watched(true);
    for (key, position) in [(next, "S02E01"), (last, "S02E02")] {
        let list = build_catalog_view(&library, "", &scope, SortMode::TitleAsc);
        let view = shelf::build_shelf_view(&library, "", &scope, SortMode::TitleAsc);
        let cover = shelf_cover(&view.sections[0].shelves[0].covers[0], 1, None);
        assert!(list.rows[1].next_episode);
        assert!(!cover.matched_episode);
        assert!(cover.next.starts_with(position));
        let caption = format!("Next: {}", cover.next);
        assert!(list.rows[1].detail.starts_with(&caption));
        assert_eq!(
            shelf::landing::series_action_target(&library, group, &scope, ""),
            Ok(Some(key))
        );
        assert_eq!(
            shelf::landing::series_landing(&library, group, &scope, ""),
            ("Season 2".into(), Some(key.into()))
        );
        library.entries.get_mut(key).unwrap().set_watched(true);
    }
    assert!(shelf::landing::series_action_target(&library, group, &scope, "").is_err());
    let all = Scope::AllTv {
        filter: shelf::BrowseFilter::Any,
    };
    assert_eq!(
        shelf::landing::series_action_target(&library, group, &all, ""),
        Ok(None)
    );
    assert_eq!(shelf::next_episode(&library, group).unwrap(), first);
}

#[test]
fn a_newer_trailer_cannot_rename_or_redate_the_show_in_another_view() {
    let mut library = AxonDirectoryCatalog::default();
    let group = "id:tt1000001";
    let clip = "Show/Trailers/Show.S01E01.mkv";
    let file = "Show/Show.S02E01.mkv";
    let mut trailer = episode("tt1000001", "2023", 1, 1);
    if let AxonCatalogRecord::TvSeriesEpisode {
        show_name,
        last_lookup_unix_secs,
        ..
    } = &mut trailer
    {
        *show_name = "Preview".into();
        *last_lookup_unix_secs = 50;
    }
    library.entries.insert(clip.into(), trailer);
    library
        .entries
        .insert(file.into(), episode("tt1000001", "2019 - 2021", 2, 1));
    library.reindex_series();
    let scope = Scope::AllTv {
        filter: shelf::BrowseFilter::Any,
    };
    let list = build_catalog_view(&library, "", &scope, SortMode::TitleAsc);
    let covers = shelf::build_shelf_view(&library, "", &scope, SortMode::TitleAsc);
    let cover = &covers.sections[0].shelves[0].covers[0];
    assert_eq!(cover.title, "Show");
    assert!(cover.caption.starts_with("2019 - 2021"));
    assert_eq!(list.rows[1].title.as_str(), "Show (2019 - 2021)");
    assert_eq!(
        shelf::series_title(&library, group).as_deref(),
        Some("Show (2019 - 2021)")
    );
    let panel = build_series_panel(&library, group, "", |_| None).unwrap();
    assert_eq!(panel.state.title.as_str(), "Show");
    assert!(panel.state.subtitle.starts_with("2019 - 2021"));
    let details = build_details_state(&library, file, false, None).unwrap();
    assert_eq!(details.show_tooltip, panel.state.tooltip);
    assert!(details.show_tooltip.contains("2019"));
    assert_eq!(
        shelf::episode_search_matches(&library, group, "Show (2019 - 2021)").count,
        2
    );
    // When the only surviving name and dates come from the clip, keep them.
    if let AxonCatalogRecord::TvSeriesEpisode {
        show_name,
        year_display,
        ..
    } = library.entries.get_mut(file).unwrap()
    {
        show_name.clear();
        year_display.clear();
    }
    assert_eq!(
        shelf::series_title(&library, group).as_deref(),
        Some("Preview (2023)")
    );
}

#[test]
fn watched_filters_badges_and_mark_show_ignore_clips_but_keep_specials() {
    let mut library = AxonDirectoryCatalog::default();
    let group = "id:tt1000001";
    let first = "Show/Show.S01E01.mkv";
    let special = "Show/Extras/Show.S00E01.mkv";
    let clip = "Show/Trailers/Show.S01E02.mkv";
    let now = 1_800_000_000;
    for (key, season, ep) in [(first, 1, 1), (special, 0, 1), (clip, 1, 2)] {
        let mut row = episode("tt1000001", "2019", season, ep);
        row.set_watched(key == clip);
        if key == clip {
            row.set_added_unix_secs(now);
        }
        library.entries.insert(key.into(), row);
    }
    library.reindex_series();
    let check = |catalog: &AxonDirectoryCatalog, watched: usize, left: usize| {
        let sidebar = shelf::sidebar_genres(catalog, now);
        let total = |counts: &shelf::GenreCounts| shelf::GenreCounts::total(&counts.television);
        assert_eq!((total(&sidebar.all), total(&sidebar.recent)), (1, 1));
        assert_eq!(total(&sidebar.watched), usize::from(watched > 0));
        assert_eq!(total(&sidebar.unwatched), usize::from(left > 0));
        let genre = sidebar.all.television[0].0.clone();
        for (filter, count) in [
            (shelf::BrowseFilter::Watched, watched),
            (shelf::BrowseFilter::Unwatched, left),
        ] {
            for scope in [
                Scope::AllTv { filter },
                Scope::TvGenre {
                    genre: genre.clone(),
                    filter,
                },
            ] {
                let shelf = shelf::build_shelf_view(catalog, "", &scope, SortMode::TitleAsc);
                let list = build_catalog_view(catalog, "", &scope, SortMode::TitleAsc);
                assert_eq!((shelf.shown, list.shown), (count, count));
                assert_eq!(shelf.sections.is_empty(), count == 0);
                assert_eq!(list.rows.is_empty(), count == 0);
                let action = shelf::landing::series_action_target(catalog, group, &scope, "");
                if count == 0 {
                    assert!(action.is_err());
                } else {
                    let expected = if filter == shelf::BrowseFilter::Unwatched && watched == 1 {
                        special
                    } else {
                        first
                    };
                    assert_eq!(action, Ok(Some(expected)));
                }
            }
        }
        let all = Scope::AllTv {
            filter: shelf::BrowseFilter::Any,
        };
        let shelf = shelf::build_shelf_view(catalog, "", &all, SortMode::TitleAsc);
        let list = build_catalog_view(catalog, "", &all, SortMode::TitleAsc);
        let cover = &shelf.sections[0].shelves[0].covers[0];
        assert_eq!(cover.watched, left == 0);
        assert_eq!(cover.progress, if watched == 1 { "1/2" } else { "" });
        assert!(cover.caption.ends_with("2 ep"));
        let row = list.rows.iter().find(|r| r.kind == ROW_SERIES).unwrap();
        assert_eq!(row.watched, left == 0);
        let episodes = shelf::series_episodes(catalog, group);
        let expected = match watched {
            0 => "2 episodes · 1 extra",
            1 => "2 episodes · 1 watched · 1 extra",
            _ => "2 episodes · 2 watched · 1 extra",
        };
        assert_eq!(row.detail.as_str(), expected);
        assert!(series_subtitle(&episodes).ends_with(expected));
        let mut targets = episodes;
        assert_eq!(shelf::series_mark_targets(&mut targets), left == 0);
        assert_eq!(
            targets
                .into_iter()
                .map(|(k, _)| k.as_str())
                .collect::<Vec<_>>(),
            [first, special]
        );
        let recent = Scope::AllTv {
            filter: shelf::BrowseFilter::RecentlyAdded { now },
        };
        assert_eq!(
            shelf::landing::series_action_target(catalog, group, &recent, ""),
            Ok(Some(clip))
        );
    };
    check(&library, 0, 2);
    library.entries.get_mut(first).unwrap().set_watched(true);
    check(&library, 1, 1);
    library.entries.get_mut(clip).unwrap().set_watched(false);
    library.entries.get_mut(special).unwrap().set_watched(true);
    check(&library, 2, 0);
}

#[test]
fn clip_only_groups_stay_browsable_without_creating_watched_filter_hits() {
    let mut library = AxonDirectoryCatalog::default();
    let group = "id:tt1000001";
    for n in 1..=2 {
        let mut row = episode("tt1000001", "2019", 1, n);
        row.set_watched(n == 1);
        library
            .entries
            .insert(format!("Show/Samples/Show.S01E{n:02}.mkv"), row);
    }
    library.reindex_series();
    let sidebar = shelf::sidebar_genres(&library, 0);
    assert!(sidebar.watched.television.is_empty());
    assert!(sidebar.unwatched.television.is_empty());
    assert_eq!(sidebar.all.television.len(), 1);
    for filter in [shelf::BrowseFilter::Watched, shelf::BrowseFilter::Unwatched] {
        let scope = Scope::AllTv { filter };
        assert!(
            shelf::build_shelf_view(&library, "", &scope, SortMode::TitleAsc)
                .sections
                .is_empty()
        );
        assert!(
            build_catalog_view(&library, "", &scope, SortMode::TitleAsc)
                .rows
                .is_empty()
        );
        assert!(shelf::landing::series_action_target(&library, group, &scope, "").is_err());
    }
    let mut rows = shelf::series_episodes(&library, group);
    assert_eq!(series_row_counts(&rows, false), ("2 extras".into(), false));
    assert!(!shelf::series_mark_targets(&mut rows));
    assert_eq!(rows.len(), 2);
    assert_eq!(
        build_series_panel(&library, group, "", |_| None)
            .unwrap()
            .rows
            .len(),
        2
    );
    assert_eq!(
        build_catalog_view(&library, "Show", &Scope::Everything, SortMode::TitleAsc).shown,
        2
    );
}

#[test]
fn a_sample_cannot_start_interrupt_or_prolong_continue_watching() {
    let mut library = AxonDirectoryCatalog::default();
    let group = "id:tt1000001";
    let scope = Scope::ContinueWatching;
    let sample = "Show/Samples/Show.S01E01.sample.mkv";
    let first = "Show/Show.S01E01.mkv";
    let next = "Show/Show.S01E02.mkv";
    for (key, n) in [(sample, 1), (first, 1), (next, 2)] {
        let mut row = episode("tt1000001", "2019", 1, n);
        row.set_raw_filename(key.rsplit('/').next().unwrap().into());
        row.set_watched(key == sample);
        library.entries.insert(key.into(), row);
    }
    library.reindex_series();
    let absent = |library: &AxonDirectoryCatalog| {
        assert_eq!(shelf::partly_watched_count(library), 0);
        assert!(
            shelf::build_shelf_view(library, "", &scope, SortMode::TitleAsc)
                .sections
                .is_empty()
        );
        assert!(
            build_catalog_view(library, "", &scope, SortMode::TitleAsc)
                .rows
                .is_empty()
        );
        assert!(shelf::landing::series_action_target(library, group, &scope, "").is_err());
        assert!(shelf::next_to_watch(library, "", &scope).is_empty());
    };
    absent(&library);
    library.entries.get_mut(sample).unwrap().set_watched(false);
    library.entries.get_mut(first).unwrap().set_watched(true);
    let shelf = shelf::build_shelf_view(&library, "", &scope, SortMode::TitleAsc);
    let list = build_catalog_view(&library, "", &scope, SortMode::TitleAsc);
    assert_eq!(shelf::partly_watched_count(&library), 1);
    assert_eq!((shelf.shown, list.shown), (2, 2));
    let cover = &shelf.sections[0].shelves[0].covers[0];
    assert_eq!(cover.progress, "1/2");
    assert!(cover.next.starts_with("S01E02"));
    assert!(list.rows[1].detail.starts_with("Next: S01E02"));
    assert_eq!(shelf::next_episode(&library, group).unwrap(), next);
    assert_eq!(
        shelf::landing::series_action_target(&library, group, &scope, ""),
        Ok(Some(next))
    );
    assert_eq!(
        shelf::landing::series_landing(&library, group, &scope, ""),
        ("Season 1".into(), Some(next.into()))
    );
    assert_eq!(
        shelf::next_to_watch(&library, "", &scope)[0].video_key(),
        next
    );
    // Extras remain available if explicitly chosen.
    assert_eq!(
        shelf::landing::series_action_target(
            &library,
            group,
            &Scope::Everything,
            "Show.S01E01.sample.mkv"
        ),
        Ok(Some(sample))
    );
    let panel = build_series_panel(&library, group, "", |_| None).unwrap();
    assert_eq!(panel.rows.len(), 3);
    library.entries.get_mut(next).unwrap().set_watched(true);
    absent(&library);
    assert_eq!(shelf::next_episode(&library, group).unwrap(), first);
}

#[test]
fn continue_watching_lists_the_shows_partly_watched_with_their_next_episode() {
    let mut catalog = catalog();
    let continuing = |catalog: &AxonDirectoryCatalog| {
        build_catalog_view(catalog, "", &Scope::ContinueWatching, SortMode::TitleAsc)
    };
    // A show not started is not listed, and movies never are.
    assert!(continuing(&catalog).rows.is_empty());
    catalog
        .entries
        .get_mut("s1e1.mkv")
        .unwrap()
        .set_watched(true);
    let view = continuing(&catalog);
    let rows: Vec<(i32, &str)> = view
        .rows
        .iter()
        .map(|row| (row.kind, row.detail.as_str()))
        .collect();
    assert_eq!(
        rows,
        [
            (ROW_SECTION, ""),
            (
                ROW_SERIES,
                "Next: S01E02 · Episode 2  ·  2 episodes · 1 watched"
            )
        ]
    );
    // The label identifies the next episode. The hover only names the show.
    let shelf = shelf::build_shelf_view(&catalog, "", &Scope::ContinueWatching, SortMode::TitleAsc);
    let cover = shelf_cover(&shelf.sections[0].shelves[0].covers[0], 1, None);
    assert_eq!(cover.tooltip.as_str(), "Show (2019)");
    assert_eq!(view.rows[1].tooltip, cover.tooltip);
    assert_eq!(
        cover.label.as_str(),
        "Show · 2019 - Present · 2 ep · 1/2 watched · Next: S01E02 · Episode 2"
    );
    assert_eq!(shelf::partly_watched_count(&catalog), 1);
    // Every episode watched: done, so no longer listed.
    catalog
        .entries
        .get_mut("s1e2.mkv")
        .unwrap()
        .set_watched(true);
    assert!(continuing(&catalog).rows.is_empty());
    assert_eq!(shelf::partly_watched_count(&catalog), 0);
}
