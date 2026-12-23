//! What a scan learned is what the pages show, also after the catalogue is reopened.
use crate::Core::{
    media_identity, merge,
    models::{AxonCatalogRecord, AxonDirectoryCatalog},
    scanner::{
        scan_directory, scan_with, snapshot_of,
        tests::{FIRST_LIGHT_PAGE, local_omdb, request, scratch_dir, sweetpea_episode, touch},
    },
    test_server,
};
use crate::ViewModels::{details::page::build_details_state, series::page::build_series_panel};
use std::{collections::BTreeMap, fs, path::Path};

#[test]
fn isolated_unrated_episode_recovers_on_rescan_and_stays_rated_after_reopening() {
    use crate::Core::catalogue::{CATALOGUE_FOLDER, CatalogUpdate, Catalogue};
    let dir = scratch_dir("isolated-rescan");
    let root = dir.join("Library");
    fs::create_dir_all(&root).unwrap();
    let mut catalog = AxonDirectoryCatalog {
        library_root: root.to_string_lossy().into_owned(),
        root_identity: media_identity::root_id(&root).unwrap(),
        ..Default::default()
    };
    let key = |n| format!("Sweetpea.S01E{n:02}.mkv");
    for n in 1..=13 {
        let path = touch(&root, &key(n), 32 + n as usize);
        let mut row = sweetpea_episode(&path, n, if n == 12 { "" } else { "6.4" }, 42);
        assert!(row.set_episode_imdb_id(&format!("tt10001{n:02}")));
        row.set_series_imdb_rating("9.5");
        row.set_shelf_genre("Mystery".into());
        row.set_manual_match(true);
        row.set_watched(n == 12);
        row.set_imdb_rated_unix_secs(80);
        catalog.entries.insert(key(n), row);
    }
    let catalogue_folder = dir.join(CATALOGUE_FOLDER);
    // The provider files this episode under a different season and number.
    // The other 12 files never cause a season lookup.
    for (i, (available, expected)) in [("N/A", ""), ("7.2", "7.2"), ("N/A", "7.2")]
        .into_iter()
        .enumerate()
    {
        let (base,seen) = test_server::serve(vec![
            ("GET","i=tt1000112",200,r#"{"Type":"episode","Title":"First Light","Season":"2","Episode":"9","seriesID":"tt1000001","imdbID":"tt1000112","imdbRating":"N/A","Response":"True"}"#.into()),
            ("GET","i=tt1000001&Season=2",200,format!(r#"{{"Season":"2","seriesID":"tt1000001","Episodes":[
                    {{"Episode":"9","Title":"First Light","imdbID":"tt1000112","imdbRating":"{available}"}},
                    {{"Episode":"12","Title":"Wrong File","imdbID":"tt1000888","imdbRating":"8.9"}}
                ],"Response":"True"}}"#)),
        ]);
        let mut req = request(&root, snapshot_of(&catalog));
        req.now += i as u64;
        let scan = scan_with(req, local_omdb(&base), |_| {});
        assert!(
            !scan.cancelled && scan.omdb_problem.is_none(),
            "{:?}",
            scan.omdb_problem
        );
        if i == 1 {
            let mut edited = catalog.clone();
            edited
                .entries
                .get_mut(&key(12))
                .unwrap()
                .set_imdb_rating("8.5".into(), scan.started_unix_secs + 1);
            merge::apply_scan_result(&mut edited, &scan);
            assert_eq!(edited.entries[&key(12)].details().imdb_rating, "8.5");
        }
        merge::apply_scan_result(&mut catalog, &scan);
        Catalogue::open(&catalogue_folder)
            .unwrap()
            .save(&CatalogUpdate::full(catalog))
            .unwrap();
        catalog = Catalogue::open(&catalogue_folder)
            .unwrap()
            .load(&root)
            .unwrap()
            .catalog;
        let view = build_series_panel(&catalog, "id:tt1000001", "Season 1", |_| None).unwrap();
        assert_eq!(view.rows.len(), 13);
        assert_eq!(view.state.imdb_rating.as_str(), "9.5");
        for n in 1..=13 {
            let k = key(n);
            let row = &catalog.entries[&k];
            let rating = if n == 12 { expected } else { "6.4" };
            assert_eq!(row.details().imdb_rating, rating, "scan {}: {k}", i + 1);
            assert_eq!(row.title_imdb_id(), format!("tt10001{n:02}"));
            assert_eq!(row.episode_numbers(), Some((Some(1), n)));
            assert_eq!(row.is_watched(), n == 12);
            assert!(row.is_manual_match());
            assert_eq!(row.shelf_genre(), "Mystery");
            assert_eq!(view.rows[view.index[&k]].imdb_rating.as_str(), rating);
            assert_eq!(
                build_details_state(&catalog, &k, false, None)
                    .unwrap()
                    .imdb_rating
                    .as_str(),
                rating
            );
        }
        assert_eq!(view.state.missing_episode_ratings, expected.is_empty());
        assert_eq!(scan.cached_count + scan.fetched_count, 13);
        let calls = seen.lock().unwrap();
        if i == 2 {
            assert!(calls.is_empty());
        }
        if i == 1 {
            assert_eq!(calls.len(), 2);
        }
        assert!(calls.len() <= 2);
    }
    fs::remove_dir_all(dir).unwrap();
}

// The first season has one episode. The second season's premiere
// is therefore episode two for a file numbered across the series.
fn absolute_pair(
    kind: &str,
    linked_first: bool,
    season_copy: bool,
    scenario: &str,
) -> (String, String) {
    use crate::Core::catalogue::{CATALOGUE_FOLDER, CatalogUpdate, Catalogue};
    let dir = scratch_dir("absolute-pair");
    let root = dir.join("Library");
    fs::create_dir_all(&root).unwrap();
    let mut library = AxonDirectoryCatalog {
        library_root: root.display().to_string(),
        root_identity: media_identity::root_id(&root).unwrap(),
        ..Default::default()
    };
    let mut pair = ["A/Sweetpea/Episode 02.mkv", "B/Sweetpea/Episode 02.mkv"];
    if season_copy {
        pair[usize::from(!linked_first)] = if linked_first {
            "A/Sweetpea.S02E01.mkv"
        } else {
            "B/Sweetpea.S02E01.mkv"
        };
    }
    let (linked, copy) = if linked_first {
        (pair[0], pair[1])
    } else {
        (pair[1], pair[0])
    };
    for (key, size) in [(linked, 29), (copy, 51)] {
        let path = touch(&root, key, size);
        if key == copy && kind == "new" {
            continue;
        }
        let seasonal = key == linked && season_copy;
        let mut row = sweetpea_episode(&path, if seasonal { 1 } else { 2 }, "", 42);
        if let AxonCatalogRecord::TvSeriesEpisode {
            season_number,
            episode_name,
            ..
        } = &mut row
        {
            *season_number = seasonal.then_some(2);
            *episode_name = if key == linked || kind == "title" {
                "First Light".into()
            } else {
                "Episode 2".into()
            };
        }
        if key == linked {
            assert!(row.set_episode_imdb_id("tt1000111"));
        }
        row.set_manual_match(true);
        row.set_watched(key == linked);
        row.set_series_imdb_rating("9.5");
        row.set_imdb_rated_unix_secs(80);
        row.set_shelf_genre("Mystery".into());
        library.entries.insert(key.to_owned(), row);
    }
    let page = FIRST_LIGHT_PAGE.replace(r#""Season":"1""#, r#""Season":"2""#);
    let detail = match scenario {
        "position" => FIRST_LIGHT_PAGE.to_owned(),
        "name" => page.replace("First Light", "Bright Day"),
        "parent" => page.replace(r#""seriesID":"tt1000001","#, ""),
        _ => page.clone(),
    };
    let first = if scenario == "boundary" {
        "N/A"
    } else {
        "tt1000110"
    };
    let score = if scenario == "unrated" { "N/A" } else { "6.1" };
    let (base,seen)=test_server::serve(vec![
        ("GET","i=tt1000111",200,detail),
        ("GET","Season=2&Episode=1",200,page.replace("7.9",score)),
        ("GET","Season=1",200,format!(r#"{{"Season":"1","seriesID":"tt1000001","Episodes":[{{"Episode":"1","Title":"Pilot","imdbID":"{first}"}}],"Response":"True"}}"#)),
        ("GET","Season=2",200,format!(r#"{{"Season":"2","seriesID":"tt1000001","Episodes":[{{"Episode":"1","Title":"First Light","imdbID":"tt1000111","imdbRating":"{score}"}}],"Response":"True"}}"#)),
        ("GET",if kind=="new" {"t=Sweetpea"}else{"i=tt1000001"},200,r#"{"Title":"Sweetpea","Year":"2024","Type":"series","totalSeasons":"2","imdbID":"tt1000001","imdbRating":"9.5","Response":"True"}"#.into()),
    ]);
    let scan = scan_with(
        request(&root, snapshot_of(&library)),
        local_omdb(&base),
        |_| {},
    );
    assert!(scan.omdb_problem.is_none(), "{:?}", scan.omdb_problem);
    assert_eq!(seen.lock().unwrap().len(), 5, "{kind}");
    assert_eq!(
        seen.lock().unwrap()[0].target.contains("i=tt1000111"),
        linked_first
    );
    if kind != "new" && scenario == "normal" {
        let mut edited = library.clone();
        let mut rival = library.entries[linked].clone();
        if let AxonCatalogRecord::TvSeriesEpisode {
            episode_imdb_id,
            episode_imdb_url,
            season_number,
            episode_number,
            ..
        } = &mut rival
        {
            *episode_imdb_id = "tt1000999".into();
            episode_imdb_url.clear();
            *season_number = Some(2);
            *episode_number = 1;
        }
        merge::apply_scan_result_with_hidden(
            &mut edited,
            &scan,
            &BTreeMap::from([("hidden".into(), rival)]),
        );
        assert!(edited.entries[copy].title_imdb_id().is_empty());
        assert!(edited.entries[copy].details().imdb_rating.is_empty());
    }
    merge::apply_scan_result(&mut library, &scan);
    let catalogue_folder = dir.join(CATALOGUE_FOLDER);
    Catalogue::open(&catalogue_folder)
        .unwrap()
        .save(&CatalogUpdate::full(library))
        .unwrap();
    let saved = Catalogue::open(&catalogue_folder)
        .unwrap()
        .load(&root)
        .unwrap()
        .catalog;
    let row = &saved.entries[copy];
    let rating = row.details().imdb_rating.clone();
    assert_eq!(row.episode_numbers(), Some((None, 2)));
    assert_eq!(row.is_manual_match(), kind != "new");
    assert!(!row.is_watched() && saved.entries[linked].is_watched());
    assert_eq!(row.fingerprint().size_bytes, 51);
    assert_eq!(row.series_imdb_rating(), "9.5");
    assert_eq!(saved.entries[linked].details().imdb_rating, "7.9");
    assert_eq!(
        build_details_state(&saved, copy, false, None)
            .unwrap()
            .imdb_rating
            .as_str(),
        rating
    );
    fs::remove_dir_all(dir).unwrap();
    (rating, row.title_imdb_id().to_owned())
}

#[test]
fn scan_absolute_named_copies_use_the_page_in_both_file_orders() {
    for first in [true, false] {
        for seasonal in [true, false] {
            for scenario in ["normal", "unrated"] {
                assert_eq!(
                    absolute_pair("title", first, seasonal, scenario),
                    ("7.9".into(), "tt1000111".into())
                );
            }
        }
    }
}

#[test]
fn scan_absolute_numbered_copies_agree_without_saving_an_inferred_link() {
    for first in [true, false] {
        for seasonal in [true, false] {
            for scenario in ["normal", "unrated"] {
                assert_eq!(
                    absolute_pair("number", first, seasonal, scenario),
                    ("7.9".into(), String::new())
                );
            }
        }
    }
}

#[test]
fn scan_absolute_new_file_prefers_its_verified_page_over_the_numbered_rating() {
    for first in [true, false] {
        for scenario in ["normal", "unrated"] {
            assert_eq!(
                absolute_pair("new", first, true, scenario),
                ("7.9".into(), "tt1000111".into())
            );
        }
    }
}

#[test]
fn scan_absolute_disagreement_prevents_borrowing_the_page_score() {
    for first in [true, false] {
        for scenario in ["position", "parent", "name", "boundary"] {
            assert_eq!(
                absolute_pair("title", first, false, scenario),
                ("6.1".into(), "tt1000111".into())
            );
        }
        for scenario in ["position", "boundary"] {
            assert_eq!(
                absolute_pair("number", first, true, scenario),
                (String::new(), String::new())
            );
        }
    }
}

fn check_numbered_duplicate(
    new_copy: bool,
    linked_first: bool,
    direct: &str,
    numbered: &str,
    expected: &str,
    extra: usize,
) {
    use crate::Core::catalogue::{CATALOGUE_FOLDER, CatalogUpdate, Catalogue};
    let dir = scratch_dir("numbered-duplicate");
    let root = dir.join("Library");
    fs::create_dir_all(&root).unwrap();
    let mut catalog = AxonDirectoryCatalog {
        library_root: root.display().to_string(),
        root_identity: media_identity::root_id(&root).unwrap(),
        ..Default::default()
    };
    let a = "A/Sweetpea.S01E01.mkv";
    let b = "B/Sweetpea.S01E01.mkv";
    let (known, other) = if linked_first { (a, b) } else { (b, a) };
    for (key, bytes) in [(known, 31), (other, 60)] {
        let path = touch(&root, key, bytes);
        if key == other && new_copy {
            continue;
        }
        let mut row = sweetpea_episode(&path, 1, "", 42);
        if key == known {
            assert!(row.set_episode_imdb_id("tt1000111"));
        }
        row.set_watched(key == known);
        row.set_manual_match(true);
        row.set_imdb_rated_unix_secs(80);
        row.set_series_imdb_rating("9.5");
        row.set_shelf_genre("Mystery".into());
        catalog.entries.insert(key.into(), row);
    }
    let (base,seen)=test_server::serve(vec![
        ("GET","i=tt1000111",200,direct.into()),
        ("GET","Season=1&Episode=1",200,format!(r#"{{"Type":"episode","Title":"First Light","Season":"1","Episode":"1","seriesID":"tt1000001","imdbID":"tt1000111","imdbRating":"{numbered}","Response":"True"}}"#)),
        ("GET","Season=1",200,r#"{"Season":"1","seriesID":"tt1000001","Episodes":[{"Episode":"1","Title":"First Light","imdbID":"tt1000111","imdbRating":"6.1"}],"Response":"True"}"#.into()),
        ("GET",if new_copy {"t=Sweetpea"} else {"i=tt1000001"},200,r#"{"Title":"Sweetpea","Year":"2024","Type":"series","totalSeasons":"1","imdbID":"tt1000001","imdbRating":"9.5","Response":"True"}"#.into()),
    ]);
    let scan = scan_with(
        request(&root, snapshot_of(&catalog)),
        local_omdb(&base),
        |_| {},
    );
    assert!(scan.omdb_problem.is_none(), "{:?}", scan.omdb_problem);
    assert_eq!(
        seen.lock().unwrap()[0].target.contains("i=tt1000111"),
        linked_first
    );
    assert_eq!((scan.fetched_count, scan.cached_count), (2, 0));
    if !new_copy {
        let mut contested = catalog.clone();
        let mut rival = sweetpea_episode(Path::new("different.mkv"), 1, "6.8", 42);
        assert!(rival.set_episode_imdb_id("tt1000999"));
        let hidden = BTreeMap::from([("hidden".to_owned(), rival)]);
        merge::apply_scan_result_with_hidden(&mut contested, &scan, &hidden);
        assert_eq!(contested.entries[known].details().imdb_rating, "7.9");
        assert!(contested.entries[other].details().imdb_rating.is_empty());
        assert!(contested.entries[other].title_imdb_id().is_empty());
    }
    merge::apply_scan_result(&mut catalog, &scan);
    let catalogue_folder = dir.join(CATALOGUE_FOLDER);
    Catalogue::open(&catalogue_folder)
        .unwrap()
        .save(&CatalogUpdate::full(catalog))
        .unwrap();
    let saved = Catalogue::open(&catalogue_folder)
        .unwrap()
        .load(&root)
        .unwrap()
        .catalog;
    for (key, rating) in [(known, "7.9"), (other, expected)] {
        let row = &saved.entries[key];
        assert_eq!(
            row.details().imdb_rating,
            rating,
            "{key} new={new_copy} linked_first={linked_first}"
        );
        assert_eq!(
            build_details_state(&saved, key, false, None)
                .unwrap()
                .imdb_rating
                .as_str(),
            rating
        );
        assert_eq!(row.is_watched(), key == known);
        assert_eq!(row.is_manual_match(), key == known || !new_copy);
        assert_eq!(
            row.title_imdb_id(),
            if key == known || new_copy {
                "tt1000111"
            } else {
                ""
            }
        );
        assert_eq!(
            row.fingerprint().size_bytes,
            if key == known { 31 } else { 60 }
        );
    }
    assert_eq!(seen.lock().unwrap().len(), 3 + extra);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn numbered_duplicate_uses_the_verified_page_before_requesting_an_extra_listing() {
    for linked_first in [true, false] {
        for new_copy in [true, false] {
            for score in ["N/A", "6.1"] {
                check_numbered_duplicate(new_copy, linked_first, FIRST_LIGHT_PAGE, score, "7.9", 0);
            }
        }
    }
}

#[test]
fn numbered_duplicate_never_borrows_a_page_with_unverified_parent_or_position() {
    for detail in [
        FIRST_LIGHT_PAGE.replace(r#""seriesID":"tt1000001","#, ""),
        FIRST_LIGHT_PAGE.replace(r#""Season":"1""#, r#""Season":"2""#),
        FIRST_LIGHT_PAGE.replace(r#""Episode":"1""#, r#""Episode":"2""#),
    ] {
        for linked_first in [true, false] {
            for new_copy in [true, false] {
                check_numbered_duplicate(new_copy, linked_first, &detail, "N/A", "6.1", 1);
            }
        }
    }
}

fn check_numbered_score(new_file: bool, season_first: bool, list_id: &str, expected: &str) {
    use crate::Core::{
        catalogue::{CATALOGUE_FOLDER, CatalogUpdate, Catalogue},
        test_server::serve,
    };
    let dir = scratch_dir("numbered-season");
    let root = dir.join("Library");
    fs::create_dir_all(&root).unwrap();
    let first = "B/Sweetpea.S01E01.mkv";
    let second = if season_first {
        "A/Sweetpea.S01E02.mkv"
    } else {
        "C/Sweetpea.S01E02.mkv"
    };
    let mut catalog = AxonDirectoryCatalog {
        library_root: root.to_string_lossy().into_owned(),
        root_identity: media_identity::root_id(&root).unwrap(),
        ..Default::default()
    };
    for (n, key) in [(1, first), (2, second)] {
        let path = touch(&root, key, 32 + n as usize);
        if n == 1 && new_file {
            continue;
        }
        let mut row = sweetpea_episode(&path, n, "", 42);
        if n == 1 {
            row.set_manual_match(true);
        } else if let AxonCatalogRecord::TvSeriesEpisode { episode_name, .. } = &mut row {
            *episode_name = "Long Way Home".into();
        }
        row.set_series_imdb_rating("9.5");
        row.set_imdb_rated_unix_secs(80);
        row.set_shelf_genre("Mystery".into());
        catalog.entries.insert(key.into(), row);
    }
    let (base, seen) = serve(vec![
        ("GET","Season=1&Episode=1",200,r#"{"Title":"First Light","Type":"episode","Season":"1","Episode":"1","imdbID":"tt1000111","seriesID":"tt1000001","imdbRating":"N/A","Response":"True"}"#.into()),
        ("GET","Season=1",200,format!(r#"{{"Season":"1","seriesID":"tt1000001","Episodes":[
                {{"Episode":"1","Title":"First Light","imdbID":"{list_id}","imdbRating":"8.1"}},
                {{"Episode":"2","Title":"Long Way Home","imdbID":"tt1000112","imdbRating":"7.3"}}
            ],"Response":"True"}}"#)),
        ("GET", if new_file {"t=Sweetpea"} else {"i=tt1000001"},200,r#"{"Title":"Sweetpea","Year":"2024","Type":"series","totalSeasons":"1","imdbID":"tt1000001","imdbRating":"9.5","Response":"True"}"#.into()),
    ]);
    let result = scan_with(
        request(&root, snapshot_of(&catalog)),
        local_omdb(&base),
        |_| {},
    );
    let targets: Vec<_> = seen
        .lock()
        .unwrap()
        .iter()
        .map(|r| r.target.clone())
        .collect();
    assert!(
        result.omdb_problem.is_none(),
        "{:?} {targets:?}",
        result.omdb_problem
    );
    assert_eq!(targets.len(), 3, "{targets:?}");
    assert_eq!(targets[0].contains("Season=1"), season_first, "{targets:?}");
    assert_eq!(result.cached_count + result.fetched_count, 2);
    if !new_file {
        assert!(
            result
                .ratings
                .iter()
                .filter(|r| r.key == first)
                .all(|r| r.queried_id.is_none())
        );
        let mut edited = catalog.clone();
        edited
            .entries
            .get_mut(first)
            .unwrap()
            .set_imdb_rating("8.9".into(), result.started_unix_secs + 1);
        merge::apply_scan_result(&mut edited, &result);
        assert_eq!(edited.entries[first].details().imdb_rating, "8.9");
    }
    merge::apply_scan_result(&mut catalog, &result);
    let catalogue_folder = dir.join(CATALOGUE_FOLDER);
    Catalogue::open(&catalogue_folder)
        .unwrap()
        .save(&CatalogUpdate::full(catalog))
        .unwrap();
    let saved = Catalogue::open(&catalogue_folder)
        .unwrap()
        .load(&root)
        .unwrap()
        .catalog;
    let view = build_series_panel(&saved, "id:tt1000001", "Season 1", |_| None).unwrap();
    assert_eq!(view.rows.len(), 2);
    for (key, score) in [(second, "7.3"), (first, expected)] {
        assert_eq!(
            saved.entries[key].details().imdb_rating,
            score,
            "{key} {targets:?}"
        );
        assert_eq!(view.rows[view.index[key]].imdb_rating.as_str(), score);
        assert_eq!(
            build_details_state(&saved, key, false, None)
                .unwrap()
                .imdb_rating
                .as_str(),
            score
        );
    }
    assert_eq!(
        saved.entries[first].title_imdb_id(),
        if new_file { "tt1000111" } else { "" }
    );
    if !new_file {
        assert!(saved.entries[first].is_manual_match() && saved.entries[first].is_watched());
        assert_eq!(saved.entries[first].shelf_genre(), "Mystery");
    }
    assert_eq!(
        result.fetched_count,
        if new_file || !expected.is_empty() {
            2
        } else {
            1
        }
    );
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn numbered_score_reuses_a_late_listing_without_linking_a_manual_match() {
    for season_first in [true, false] {
        check_numbered_score(false, season_first, "tt1000111", "8.1");
    }
}

#[test]
fn numbered_score_reaches_a_new_match_in_either_order() {
    for season_first in [true, false] {
        check_numbered_score(true, season_first, "tt1000111", "8.1");
    }
}

#[test]
fn numbered_score_requires_the_exact_episode_id_even_for_the_right_slot() {
    for new_file in [false, true] {
        for id in ["tt1000999", "N/A"] {
            check_numbered_score(new_file, false, id, "");
        }
    }
}

#[test]
fn late_season_scores_reach_the_same_episode_rows_after_reopening_in_either_order() {
    use crate::Core::{
        catalogue::{CATALOGUE_FOLDER, CatalogUpdate, Catalogue},
        test_server::serve,
    };
    for (season_first, twelfth) in [(false, "7.2"), (true, "7.2"), (false, "N/A")] {
        let dir = scratch_dir("late-season");
        let root = dir.join("Library");
        fs::create_dir_all(&root).unwrap();
        let key = |n| {
            let order = if n == 13 && season_first { 0 } else { n };
            format!("{order:02}/Sweetpea.S01E{n:02}.mkv")
        };
        let mut catalog = AxonDirectoryCatalog {
            library_root: root.to_string_lossy().into_owned(),
            root_identity: media_identity::root_id(&root).unwrap(),
            ..Default::default()
        };
        for n in 1..=13 {
            let path = touch(&root, &key(n), 32 + n as usize);
            let mut row = sweetpea_episode(&path, n, "", 42);
            if n < 13 {
                assert!(row.set_episode_imdb_id(&format!("tt10001{n:02}")));
                row.set_manual_match(true);
            } else if let AxonCatalogRecord::TvSeriesEpisode { episode_name, .. } = &mut row {
                *episode_name = "Long Way Home".into();
            }
            if n <= 10 {
                row.set_title_imdb_rating("6.4");
            }
            row.set_series_imdb_rating("9.5");
            row.set_imdb_rated_unix_secs(80);
            row.set_shelf_genre("Mystery".into());
            catalog.entries.insert(key(n), row);
        }
        let panel = |catalog: &AxonDirectoryCatalog| {
            build_series_panel(catalog, "id:tt1000001", "Season 1", |_| None).unwrap()
        };
        assert_eq!(
            panel(&catalog)
                .rows
                .iter()
                .filter(|r| !r.imdb_rating.is_empty())
                .count(),
            10
        );
        let detail = |n| {
            format!(
                r#"{{"Type":"episode","Title":"Chapter {n}","Season":"1","Episode":"{n}","seriesID":"tt1000001","imdbID":"tt10001{n:02}","imdbRating":"N/A","Response":"True"}}"#
            )
        };
        let (base, seen) = serve(vec![
            ("GET", "i=tt1000111", 200, detail(11)),
            ("GET", "i=tt1000112", 200, detail(12)),
            (
                "GET",
                "Season=1",
                200,
                format!(
                    r#"{{"Season":"1","seriesID":"tt1000001","Episodes":[
                    {{"Episode":"11","Title":"Chapter 11","imdbID":"tt1000111","imdbRating":"8.1"}},
                    {{"Episode":"12","Title":"Chapter 12","imdbID":"tt1000112","imdbRating":"{twelfth}"}},
                    {{"Episode":"13","Title":"Long Way Home","imdbID":"tt1000113","imdbRating":"7.3"}}
                ],"Response":"True"}}"#
                ),
            ),
        ]);
        let result = scan_with(
            request(&root, snapshot_of(&catalog)),
            local_omdb(&base),
            |_| {},
        );
        assert!(result.omdb_problem.is_none(), "{:?}", result.omdb_problem);
        assert_eq!(seen.lock().unwrap().len(), 3);
        assert_eq!(
            seen.lock().unwrap()[0].target.contains("Season=1"),
            season_first
        );
        let mut edited = catalog.clone();
        edited
            .entries
            .get_mut(&key(11))
            .unwrap()
            .set_imdb_rating("8.9".into(), result.started_unix_secs + 1);
        // Simulate a replacement match. The backfill setter deliberately
        // refuses to overwrite a previously confirmed episode ID.
        if let AxonCatalogRecord::TvSeriesEpisode {
            episode_imdb_id,
            episode_imdb_url,
            ..
        } = edited.entries.get_mut(&key(12)).unwrap()
        {
            *episode_imdb_id = "tt9999999".into();
            *episode_imdb_url = crate::Core::omdb::imdb_title_url(episode_imdb_id);
        }
        merge::apply_scan_result(&mut edited, &result);
        assert_eq!(edited.entries[&key(11)].details().imdb_rating, "8.9");
        assert_eq!(edited.entries[&key(12)].title_imdb_id(), "tt9999999");
        assert!(edited.entries[&key(12)].details().imdb_rating.is_empty());
        catalog.entries.get_mut(&key(11)).unwrap().set_watched(true);
        merge::apply_scan_result(&mut catalog, &result);
        let catalogue_folder = dir.join(CATALOGUE_FOLDER);
        Catalogue::open(&catalogue_folder)
            .unwrap()
            .save(&CatalogUpdate::full(catalog))
            .unwrap();
        let saved = Catalogue::open(&catalogue_folder)
            .unwrap()
            .load(&root)
            .unwrap()
            .catalog;
        let view = panel(&saved);
        assert_eq!(view.rows.len(), 13);
        assert_eq!(view.state.imdb_rating.as_str(), "9.5");
        for n in 1..=13 {
            let k = key(n);
            let rating = match n {
                11 => "8.1",
                12 if twelfth == "N/A" => "",
                12 => "7.2",
                13 => "7.3",
                _ => "6.4",
            };
            assert_eq!(
                view.rows[view.index[&k]].imdb_rating.as_str(),
                rating,
                "{k}"
            );
            assert_eq!(
                build_details_state(&saved, &k, false, None)
                    .unwrap()
                    .imdb_rating
                    .as_str(),
                rating
            );
            assert_eq!(saved.entries[&k].title_imdb_id(), format!("tt10001{n:02}"));
            assert_eq!(saved.entries[&k].shelf_genre(), "Mystery");
        }
        assert!(saved.entries[&key(11)].is_watched());
        assert!(saved.entries[&key(11)].is_manual_match());
        assert_eq!(view.state.missing_episode_ratings, twelfth == "N/A");
        assert_eq!(result.fetched_count, if twelfth == "N/A" { 2 } else { 3 });
        assert_eq!(result.cached_count + result.fetched_count, 13);
        fs::remove_dir_all(&dir).unwrap();
    }
}

#[test]
fn new_seasons_keep_the_chosen_genre_after_the_first_leaves_the_library() {
    use crate::Core::shelf::{self, CoverTarget};
    for (first, next, moved) in [
        (
            "Meadow/Meadow.2019.S01E01.mkv",
            "Meadow/Meadow.S02E01.mkv",
            "Meadow/Season 02/Meadow.S02E01.mkv",
        ),
        (
            "Meadow/Season 1/Meadow.S01E01.mkv",
            "Meadow/Season 2/Meadow.2019.S02E01.mkv",
            "Meadow/Meadow.2019.S02E01.mkv",
        ),
    ] {
        let root = scratch_dir("season-genre");
        let mut catalog = AxonDirectoryCatalog {
            library_root: root.to_string_lossy().into_owned(),
            ..Default::default()
        };
        let scan = |catalog: &mut AxonDirectoryCatalog| {
            let result = scan_directory(request(&root, snapshot_of(catalog)), |_| {});
            merge::apply_scan_result(catalog, &result)
        };
        touch(&root, first, 64);
        scan(&mut catalog);
        catalog.entries.get_mut(first).unwrap().set_watched(true);
        let group = catalog.series_links.key(&catalog.entries[first]).unwrap();
        assert!(shelf::choose_shelf(
            &mut catalog,
            CoverTarget::Series(&group),
            "Mystery"
        ));
        touch(&root, next, 65);
        let change = scan(&mut catalog);
        assert_eq!((change.added, change.updated), (1, 0));
        assert_eq!(shelf::partly_watched_count(&catalog), 1);
        let added = catalog.entries[next].added_unix_secs();
        assert!(!catalog.entries[next].has_match());
        assert!(!catalog.entries[next].is_watched());
        fs::create_dir_all(root.join(moved).parent().unwrap()).unwrap();
        fs::rename(root.join(next), root.join(moved)).unwrap();
        fs::remove_file(root.join(first)).unwrap();
        let summary = scan(&mut catalog);
        assert_eq!((summary.moved, summary.pruned), (1, 1));
        let remaining = &catalog.entries[moved];
        assert_eq!(remaining.shelf_genre(), "Mystery", "{moved}");
        assert_eq!(remaining.added_unix_secs(), added);
        assert_eq!(
            remaining.start_year_num(),
            if next.contains("2019") { 2019 } else { 0 }
        );
        assert!(!remaining.has_match() && !remaining.is_watched());
        assert_eq!(
            build_details_state(&catalog, moved, false, None)
                .unwrap()
                .genre,
            "Mystery"
        );
        assert!(!scan(&mut catalog).changed());
        assert!(shelf::choose_shelf(
            &mut catalog,
            CoverTarget::Movie(moved),
            ""
        ));
        assert!(!scan(&mut catalog).changed());
        assert!(catalog.entries[moved].shelf_genre().is_empty());
        fs::remove_dir_all(root).unwrap();
    }
}
