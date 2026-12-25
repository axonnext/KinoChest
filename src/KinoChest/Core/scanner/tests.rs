pub(crate) fn local_omdb(base: &str) -> Lookup {
    use crate::Core::{omdb::OmdbClient, tmdb::TmdbClient, tvdb::TvdbClient};
    Lookup::with_clients(
        OmdbClient::with_endpoint("key".into(), None, format!("{base}/"), true),
        TvdbClient::with_endpoint(TvdbCredentials::default(), None, format!("{base}/v4"), true),
        TmdbClient::with_endpoint(TmdbToken::default(), None, format!("{base}/3"), true),
    )
}

#[test]
fn isolated_unrated_number_and_new_match_share_one_season_without_pinning_the_number() {
    let dir = scratch_dir("isolated-numbers");
    let mut catalog = AxonDirectoryCatalog::default();
    let first = "Sweetpea.S01E01.mkv";
    let second = "Sweetpea.S01E02.mkv";
    let path = touch(&dir, first, 39);
    touch(&dir, second, 43);
    let mut row = sweetpea_episode(&path, 1, "", 42);
    row.set_manual_match(true);
    row.set_series_imdb_rating("9.5");
    row.set_imdb_rated_unix_secs(80);
    catalog.entries.insert(first.into(), row);
    let series = r#"{"Title":"Sweetpea","Year":"2024","Type":"series","totalSeasons":"1","imdbID":"tt1000001","imdbRating":"9.5","Response":"True"}"#;
    let (base,seen)=test_server::serve(vec![
        ("GET","Season=1&Episode=1",200,r#"{"Title":"First Light","Type":"episode","Season":"1","Episode":"1","imdbID":"tt1000111","seriesID":"tt1000001","imdbRating":"N/A","Response":"True"}"#.into()),
        ("GET","Season=1&Episode=2",200,r#"{"Title":"Long Way Home","Type":"episode","Season":"1","Episode":"2","imdbID":"tt1000112","seriesID":"tt1000001","imdbRating":"N/A","Response":"True"}"#.into()),
        ("GET","i=tt1000001&Season=1",200,r#"{"Season":"1","seriesID":"tt1000001","Episodes":[
                {"Episode":"1","Title":"First Light","imdbID":"tt1000111","imdbRating":"8.1"},
                {"Episode":"2","Title":"Long Way Home","imdbID":"tt1000112","imdbRating":"7.3"}
            ],"Response":"True"}"#.into()),
        ("GET","i=tt1000001",200,series.into()), ("GET","t=Sweetpea",200,series.into()),
    ]);
    let scan = scan_with(
        request(&dir, snapshot_of(&catalog)),
        local_omdb(&base),
        |_| {},
    );
    assert!(scan.omdb_problem.is_none(), "{:?}", scan.omdb_problem);
    merge::apply_scan_result(&mut catalog, &scan);
    assert_eq!(catalog.entries[first].details().imdb_rating, "8.1");
    assert_eq!(catalog.entries[first].title_imdb_id(), "");
    assert!(catalog.entries[first].is_manual_match() && catalog.entries[first].is_watched());
    assert_eq!(catalog.entries[second].details().imdb_rating, "7.3");
    assert_eq!(catalog.entries[second].title_imdb_id(), "tt1000112");
    assert_eq!(
        seen.lock()
            .unwrap()
            .iter()
            .filter(|r| r.target.ends_with("Season=1"))
            .count(),
        1
    );
    assert_eq!((scan.fetched_count, scan.cached_count), (2, 0));
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn isolated_unrated_pages_require_valid_coordinates_and_exact_identity() {
    let dir = scratch_dir("season-guard");
    let key = "Sweetpea.S01E01.mkv";
    let path = touch(&dir, key, 44);
    let mut row = sweetpea_episode(&path, 1, "", 42);
    assert!(row.set_episode_imdb_id("tt1000111"));
    row.set_manual_match(true);
    row.set_series_imdb_rating("9.5");
    row.set_imdb_rated_unix_secs(80);
    let mut original = AxonDirectoryCatalog::default();
    original.entries.insert(key.into(), row);
    let detail = r#"{"Title":"First Light","Type":"episode","Season":"2","Episode":"9","imdbID":"tt1000111","seriesID":"tt1000001","imdbRating":"N/A","Response":"True"}"#;
    let season = r#"{"Season":"2","seriesID":"tt1000001","Episodes":[{"Episode":"9","Title":"First Light","imdbID":"tt1000111","imdbRating":"8.1"}],"Response":"True"}"#;
    for (detail, listing, count) in [
        (
            detail.replace(r#""seriesID":"tt1000001","#, ""),
            season.into(),
            1,
        ),
        (
            detail.replace(r#""Season":"2""#, r#""Season":"?""#),
            season.into(),
            1,
        ),
        (
            detail.replace(r#""Episode":"9""#, r#""Episode":"N/A""#),
            season.into(),
            1,
        ),
        (
            r#"{"Response":"False","Error":"Episode not found!"}"#.into(),
            season.into(),
            1,
        ),
        (detail.into(), season.replace("tt1000111", "tt1000222"), 2),
        (
            detail.into(),
            season.replace(r#""Episode":"9""#, r#""Episode":"1""#),
            2,
        ),
        (detail.into(), season.replace("tt1000001", "tt2000002"), 2),
        (detail.into(), season.replace("8.1", "N/A"), 2),
    ] {
        let (base, seen) = test_server::serve(vec![
            ("GET", "i=tt1000111", 200, detail),
            ("GET", "i=tt1000001&Season=2", 200, listing),
        ]);
        let mut catalog = original.clone();
        let scan = scan_with(
            request(&dir, snapshot_of(&catalog)),
            local_omdb(&base),
            |_| {},
        );
        assert_eq!(seen.lock().unwrap().len(), count);
        assert!(scan.ratings.is_empty());
        merge::apply_scan_result(&mut catalog, &scan);
        assert_eq!(catalog.entries, original.entries);
    }
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn isolated_unrated_pages_stop_at_quota_and_do_not_retry_a_rejected_season() {
    let dir = scratch_dir("isolated-quota");
    let mut catalog = AxonDirectoryCatalog::default();
    for n in 1..=3 {
        let key = format!("Sweetpea.S01E{n:02}.mkv");
        let path = touch(&dir, &key, 43 + n as usize);
        let mut row = sweetpea_episode(&path, n, "", 42);
        assert!(row.set_episode_imdb_id(&format!("tt100011{n}")));
        row.set_manual_match(true);
        row.set_imdb_rated_unix_secs(88);
        catalog.entries.insert(key, row);
    }
    let detail = |s: u32, n: u32| {
        format!(
            r#"{{"Title":"Chapter {n}","Type":"episode","Season":"{s}","Episode":"{n}","imdbID":"tt100011{n}","seriesID":"tt1000001","imdbRating":"N/A","Response":"True"}}"#
        )
    };
    for fatal in [false, true] {
        let (code, body) = if fatal {
            (
                401,
                r#"{"Response":"False","Error":"Request limit reached!"}"#,
            )
        } else {
            (200, r#"{"Response":"True","Season":"8","Episodes":[]}"#)
        };
        let (base,seen)=test_server::serve(vec![
            ("GET","i=tt1000111",200,detail(1,1)),
            ("GET","i=tt1000112",200,detail(1,2)),
            ("GET","i=tt1000113",200,detail(2,3)),
            ("GET","i=tt1000001&Season=1",code,body.into()),
            ("GET","i=tt1000001&Season=2",200,r#"{"Season":"2","seriesID":"tt1000001","Episodes":[{"Episode":"3","Title":"Third","imdbID":"tt1000113","imdbRating":"7.4"}],"Response":"True"}"#.into()),
        ]);
        let scan = scan_with(
            request(&dir, snapshot_of(&catalog)),
            local_omdb(&base),
            |_| {},
        );
        let calls = seen.lock().unwrap();
        assert_eq!(
            calls
                .iter()
                .filter(|r| r.target.ends_with("Season=1"))
                .count(),
            1
        );
        assert_eq!(calls.len(), if fatal { 4 } else { 5 });
        assert_eq!(scan.omdb_problem.is_some(), fatal);
        assert_eq!(scan.ratings.len(), usize::from(!fatal));
        if !fatal {
            assert_eq!(scan.ratings[0].rating, "7.4");
        }
    }
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn scan_absolute_saved_copy_can_confirm_a_seasonal_match_without_a_new_page_request() {
    for named in [true, false] {
        for case in [
            "normal",
            "wrong length",
            "occupied",
            "quota",
            "missing ID",
            "wrong page",
        ] {
            let dir = scratch_dir("absolute-saved");
            let mut library = AxonDirectoryCatalog::default();
            let linked = "A/Sweetpea/Episode 02.mkv";
            let candidate = "B/Sweetpea.S02E01.mkv";
            for key in [linked, candidate] {
                let path = touch(&dir, key, if key == linked { 37 } else { 42 });
                let mut row = sweetpea_episode(&path, if key == linked { 2 } else { 1 }, "", 42);
                if let AxonCatalogRecord::TvSeriesEpisode {
                    season_number,
                    episode_name,
                    ..
                } = &mut row
                {
                    *season_number = (key != linked).then_some(2);
                    *episode_name = if key == linked || named {
                        "First Light".into()
                    } else {
                        "Episode 1".into()
                    };
                }
                if key == linked {
                    assert!(row.set_episode_imdb_id("tt1000111"));
                    row.set_title_imdb_rating("8.3");
                }
                row.set_series_imdb_rating("9.5");
                row.set_imdb_rated_unix_secs(80);
                row.set_manual_match(true);
                library.entries.insert(key.into(), row);
            }
            let original = library.entries[linked].clone();
            let first = match case {
                "quota" => r#"{"Response":"False","Error":"Request limit reached!"}"#.to_owned(),
                _ => format!(
                    r#"{{"Season":"1","seriesID":"tt1000001","Episodes":[{{"Episode":"{}","imdbID":"{}"}}],"Response":"True"}}"#,
                    if case == "wrong length" { 2 } else { 1 },
                    if case == "missing ID" {
                        "N/A"
                    } else {
                        "tt1000110"
                    }
                ),
            };
            let second = format!(
                r#"{{"Season":"2","seriesID":"tt1000001","Episodes":[{{"Episode":"1","Title":"First Light","imdbID":"{}","imdbRating":"6.1"}}],"Response":"True"}}"#,
                if case == "wrong page" {
                    "tt1000112"
                } else {
                    "tt1000111"
                }
            );
            let (base,seen)=test_server::serve(vec![
                ("GET","Season=2&Episode=1",200,FIRST_LIGHT_PAGE.replace(r#""Season":"1""#,r#""Season":"2""#).replace("7.9","6.1")),
                ("GET","Season=2",200,second),
                ("GET","Season=1",200,first),
                ("GET","i=tt1000001",200,r#"{"Title":"Sweetpea","Year":"2024","Type":"series","totalSeasons":"2","imdbID":"tt1000001","imdbRating":"9.5","Response":"True"}"#.into()),
            ]);
            let scan = scan_with(
                request(&dir, snapshot_of(&library)),
                local_omdb(&base),
                |_| {},
            );
            let mut hidden = BTreeMap::new();
            if case == "occupied" {
                let mut rival = original.clone();
                if let AxonCatalogRecord::TvSeriesEpisode {
                    episode_imdb_id,
                    episode_imdb_url,
                    ..
                } = &mut rival
                {
                    episode_imdb_id.clear();
                    episode_imdb_url.clear();
                }
                assert!(rival.set_episode_imdb_id("tt1000113"));
                hidden.insert("hidden".into(), rival);
            }
            merge::apply_scan_result_with_hidden(&mut library, &scan, &hidden);
            let updated = &library.entries[candidate];
            let accepted = case == "normal" || (named && case == "wrong page");
            assert_eq!(
                updated.details().imdb_rating,
                if accepted { "6.1" } else { "" },
                "{case} named={named}"
            );
            let link = if accepted && named {
                if case == "normal" {
                    "tt1000111"
                } else {
                    "tt1000112"
                }
            } else {
                ""
            };
            assert_eq!(updated.title_imdb_id(), link);
            assert_eq!(library.entries[linked], original);
            assert_eq!(scan.omdb_problem.is_some(), case == "quota");
            let calls = seen.lock().unwrap();
            assert_eq!(
                calls.len(),
                if named { 2 } else { 4 } - usize::from(case == "wrong page")
            );
            assert!(calls.iter().all(|c| !c.target.contains("i=tt1000111")));
            fs::remove_dir_all(dir).unwrap();
        }
    }
}

pub(crate) const FIRST_LIGHT_PAGE: &str = r#"{"Type":"episode","Title":"First Light","Season":"1","Episode":"1","seriesID":"tt1000001","imdbID":"tt1000111","imdbRating":"7.9","Response":"True"}"#;

#[test]
fn cold_copy_refresh_keeps_a_later_live_score_for_the_same_page() {
    let dir = scratch_dir("cold-copy");
    let known = "A/Sweetpea.S01E01.mkv";
    let other = "B/Sweetpea.S01E01.mkv";
    let mut catalog = AxonDirectoryCatalog::default();
    for (key, bytes, last) in [(known, 31, 42), (other, 60, 0)] {
        let path = touch(&dir, key, bytes);
        // A zero lookup time sends the second copy through full resolution.
        let mut row = sweetpea_episode(&path, 1, "", last);
        assert!(row.set_episode_imdb_id("tt1000111"));
        row.set_manual_match(key == known);
        catalog.entries.insert(key.into(), row);
    }
    let page = r#"{"Type":"episode","Title":"First Light","Season":"1","Episode":"1","seriesID":"tt1000001","imdbID":"tt1000111","imdbRating":"7.9","Response":"True"}"#;
    let (base, seen) = test_server::serve(vec![
            ("GET", "i=tt1000111", 200, page.into()),
            ("GET", "Season=1&Episode=1", 200, page.replace("7.9", "6.1")),
            ("GET", "t=Sweetpea", 200, r#"{"Title":"Sweetpea","Year":"2024","Type":"series","totalSeasons":"1","imdbID":"tt1000001","imdbRating":"9.5","Response":"True"}"#.into()),
        ]);
    let mut req = request(&dir, snapshot_of(&catalog));
    req.now = crate::Core::unix_now() - 2;
    let scan = scan_with(req, local_omdb(&base), |_| {});
    assert!(scan.omdb_problem.is_none(), "{:?}", scan.omdb_problem);
    assert_eq!(seen.lock().unwrap().len(), 3);
    assert_eq!(scan.resolved.len(), 1);
    let (key, reply) = &scan.resolved[0];
    assert_eq!(key, other);
    assert_eq!(reply.title_imdb_id(), "tt1000111");
    let started = scan.started_unix_secs;
    for (when, same, expected) in [
        (started + 1, true, "8.9"),
        (started - 1, true, "7.9"),
        (started + 1, false, "7.9"),
    ] {
        let mut edited = catalog.clone();
        let row = edited.entries.get_mut(other).unwrap();
        if !same
            && let AxonCatalogRecord::TvSeriesEpisode {
                episode_imdb_id,
                episode_imdb_url,
                ..
            } = row
        {
            *episode_imdb_id = "tt1000999".into();
            *episode_imdb_url = omdb::imdb_title_url(episode_imdb_id);
        }
        row.set_imdb_rating("8.9".into(), when);
        for _ in 0..2 {
            merge::apply_scan_result(&mut edited, &scan);
            let copy = &edited.entries[other];
            assert_eq!(copy.details().imdb_rating, expected);
            assert_eq!(copy.title_imdb_id(), "tt1000111");
            assert_eq!(
                copy.last_lookup_unix_secs(),
                if expected == "8.9" { when } else { started }
            );
            assert_eq!(edited.entries[known].details().imdb_rating, "7.9");
            assert!(edited.entries[known].is_manual_match());
        }
    }
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn duplicate_title_score_agrees_in_both_orders_without_touching_saved_scores() {
    for linked in ["A", "B"] {
        for sparse in [false, true] {
            let dir = scratch_dir("duplicate-precedence");
            let key = |folder: &str| format!("{folder}/Sweetpea.S01E01.mkv");
            let mut catalog = AxonDirectoryCatalog::default();
            for (folder, bytes) in [("A", 42), ("B", 51), ("C", 60)] {
                let path = touch(&dir, &key(folder), bytes);
                let score = if folder == "C" { "8.6" } else { "" };
                let mut row = sweetpea_episode(&path, 1, score, 42);
                if let AxonCatalogRecord::TvSeriesEpisode { episode_name, .. } = &mut row {
                    *episode_name = "First Light".into();
                }
                if folder == linked || folder == "C" {
                    assert!(row.set_episode_imdb_id("tt1000111"));
                }
                row.set_imdb_rated_unix_secs(80);
                catalog.entries.insert(key(folder), row);
            }
            let saved = catalog.entries[&key("C")].clone();
            let listed_id = if sparse { "N/A" } else { "tt1000111" };
            let page = r#"{"Type":"episode","Title":"First Light","Season":"1","Episode":"1","seriesID":"tt1000001","imdbID":"tt1000111","imdbRating":"7.9","Response":"True"}"#;
            let (base, seen) = test_server::serve(vec![
                ("GET", "i=tt1000111", 200, page.into()),
                ("GET", "Season=1&Episode=1", 200, page.replace("7.9", "N/A")),
                (
                    "GET",
                    "Season=1",
                    200,
                    format!(
                        r#"{{"Season":"1","seriesID":"tt1000001","Episodes":[{{"Episode":"1","Title":"First Light","imdbID":"{listed_id}","imdbRating":"6.1"}}],"Response":"True"}}"#
                    ),
                ),
            ]);
            let scan = scan_with(
                request(&dir, snapshot_of(&catalog)),
                local_omdb(&base),
                |_| {},
            );
            assert!(scan.omdb_problem.is_none(), "{:?}", scan.omdb_problem);
            assert_eq!(seen.lock().unwrap().len(), if sparse { 3 } else { 2 });
            assert_eq!(
                seen.lock().unwrap()[0].target.contains("i=tt1000111"),
                linked == "A"
            );
            assert_eq!((scan.fetched_count, scan.cached_count), (2, 1));
            assert_eq!(scan.ratings.len(), 2);
            // A rating entered during the scan still wins over both replies.
            let by_title = key(if linked == "A" { "B" } else { "A" });
            let mut edited = catalog.clone();
            edited
                .entries
                .get_mut(&by_title)
                .unwrap()
                .set_imdb_rating("8.9".into(), scan.started_unix_secs + 1);
            merge::apply_scan_result(&mut edited, &scan);
            assert_eq!(edited.entries[&by_title].details().imdb_rating, "8.9");
            merge::apply_scan_result(&mut catalog, &scan);
            for folder in ["A", "B"] {
                let row = &catalog.entries[&key(folder)];
                assert_eq!(row.title_imdb_id(), "tt1000111");
                assert_eq!(
                    row.details().imdb_rating,
                    "7.9",
                    "{folder} linked={linked} sparse={sparse}"
                );
            }
            assert_eq!(catalog.entries[&key("C")], saved);
            fs::remove_dir_all(dir).unwrap();
        }
    }
}

#[test]
fn late_detail_scores_reach_a_verified_duplicate_in_either_order() {
    use crate::Core::test_server::serve;
    for linked in ["A", "B"] {
        let dir = scratch_dir("duplicate-order");
        let mut catalog = AxonDirectoryCatalog::default();
        for folder in ["A", "B"] {
            let key = format!("{folder}/Sweetpea.S01E01.mkv");
            let path = touch(&dir, &key, if folder == "A" { 42 } else { 51 });
            let mut row = sweetpea_episode(&path, 1, "", 42);
            if let AxonCatalogRecord::TvSeriesEpisode { episode_name, .. } = &mut row {
                *episode_name = "First Light".into();
            }
            if folder == linked {
                assert!(row.set_episode_imdb_id("tt1000111"));
            }
            row.set_imdb_rated_unix_secs(80);
            catalog.entries.insert(key, row);
        }
        let (base,seen)=serve(vec![
            ("GET","i=tt1000111",200,r#"{"Type":"episode","Title":"First Light","Season":"1","Episode":"1","seriesID":"tt1000001","imdbID":"tt1000111","imdbRating":"7.9","Response":"True"}"#.into()),
            ("GET","Season=1",200,r#"{"Season":"1","seriesID":"tt1000001","Episodes":[{"Episode":"1","Title":"First Light","imdbID":"tt1000111","imdbRating":"N/A"}],"Response":"True"}"#.into()),
        ]);
        let scan = scan_with(
            request(&dir, snapshot_of(&catalog)),
            local_omdb(&base),
            |_| {},
        );
        assert_eq!(seen.lock().unwrap().len(), 2);
        assert_eq!(scan.ratings.len(), 2);
        assert_eq!((scan.fetched_count, scan.cached_count), (2, 0));
        merge::apply_scan_result(&mut catalog, &scan);
        for row in catalog.entries.values() {
            assert_eq!(row.title_imdb_id(), "tt1000111");
            assert_eq!(row.details().imdb_rating, "7.9");
        }
        fs::remove_dir_all(dir).unwrap();
    }
}

#[test]
fn a_series_score_does_not_complete_thirteen_episode_checks() {
    let mut pending = Vec::new();
    for n in 1..=13 {
        let mut e = sweetpea_episode(
            Path::new("series.mkv"),
            n,
            if n <= 3 { "7.1" } else { "" },
            50,
        );
        e.set_series_imdb_rating("8.2");
        e.set_imdb_rated_unix_secs(80);
        if let Some(q) = episode_to_rate(&e) {
            pending.push(q.episode);
        }
    }
    assert_eq!(pending, (4..=13).collect::<Vec<_>>());
}

#[test]
fn absolute_episode_ids_survive_missing_omdb_scores_for_the_imdb_dataset() {
    use crate::Core::{
        imdb_data, omdb::OmdbClient, test_server::serve, tmdb::TmdbClient, tvdb::TvdbClient,
    };

    let dir = scratch_dir("absolute-ratings");
    let mut catalog = AxonDirectoryCatalog::default();
    let key = |n: u32| format!("Sweetpea/Episode {n:02}.mkv");
    let mut rows = Vec::new();
    let mut routes = Vec::new();
    let mut table = String::from("tconst\taverageRating\tnumVotes\ntt1000001\t8.2\t1000\n");
    let requests = [
        "Season=1&Episode=4",
        "Season=1&Episode=5",
        "Season=1&Episode=6",
        "Season=1&Episode=7",
        "Season=1&Episode=8",
        "Season=1&Episode=9",
        "Season=1&Episode=10",
        "Season=1&Episode=11",
        "Season=1&Episode=12",
        "Season=1&Episode=13",
    ];
    for n in 1..=13 {
        let path = touch(&dir, &key(n), 20 + n as usize);
        let mut record = sweetpea_episode(&path, n, if n <= 3 { "7.1" } else { "" }, 50);
        let id = format!("tt10001{n:02}");
        let title = format!("First Light {n}");
        if let AxonCatalogRecord::TvSeriesEpisode {
            season_number,
            episode_name,
            episode_tvdb_id,
            episode_tmdb_id,
            ..
        } = &mut record
        {
            *season_number = None;
            *episode_name = title.clone();
            // A TMDB episode can have an episode ID without a show ID.
            if n % 2 == 0 {
                *episode_tmdb_id = n.to_string();
            } else {
                *episode_tvdb_id = n.to_string();
            }
        }
        if n <= 3 {
            assert!(record.set_episode_imdb_id(&id));
        } else {
            routes.push(("GET", requests[(n - 4) as usize], 200, format!(
                r#"{{"Title":"{title}","Season":"1","Episode":"{n}","Type":"episode","imdbID":"{id}","imdbRating":"N/A","seriesID":"tt1000001","Response":"True"}}"#
            )));
            table.push_str(&format!("{id}\t6.{}\t100\n", n % 10));
        }
        rows.push(format!(
            r#"{{"Episode":"{n}","Title":"{title}","imdbID":"{id}"}}"#
        ));
        record.set_manual_match(true);
        record.set_series_imdb_rating("8.2");
        record.set_imdb_rated_unix_secs(80);
        catalog.entries.insert(key(n), record);
    }
    routes.push((
        "GET",
        "Season=1",
        200,
        format!(
            r#"{{"Season":"1","seriesID":"tt1000001","Episodes":[{}],"Response":"True"}}"#,
            rows.join(",")
        ),
    ));
    routes.push(("GET", "i=tt1000001", 200,
        r#"{"Title":"Sweetpea","Type":"series","imdbID":"tt1000001","imdbRating":"8.2","Response":"True"}"#.into()));
    let (base, seen) = serve(routes);
    let lookup = Lookup::with_clients(
        OmdbClient::with_endpoint("key".into(), None, format!("{base}/"), true),
        TvdbClient::with_endpoint(TvdbCredentials::default(), None, format!("{base}/v4"), true),
        TmdbClient::with_endpoint(TmdbToken::default(), None, format!("{base}/3"), true),
    );
    let req = request(&dir, snapshot_of(&catalog));
    let now = req.now;
    let result = scan_with(req, lookup, |_| {});
    assert_eq!(seen.lock().unwrap().len(), 12); // one series, one season, ten details
    assert!(result.omdb_problem.is_none());
    assert_eq!(result.episode_ids.len(), 10);
    assert!(result.ratings.is_empty());
    merge::apply_scan_result(&mut catalog, &result);
    for n in 4..=13 {
        let record = &catalog.entries[&key(n)];
        assert_eq!(record.title_imdb_id(), format!("tt10001{n:02}"));
        assert_eq!(record.imdb_rated_unix_secs(), 0);
        assert_eq!(record.imdb_listed_unix_secs(), now);
        assert!(record.details().imdb_rating.is_empty());
    }
    let wanted = imdb_data::wanted(&catalog, now);
    assert!(wanted.ratings && wanted.episodes.is_empty());
    let ratings = imdb_data::Ratings::read(table.as_bytes(), now).unwrap();
    let (found, problem) = imdb_data::ask(
        &wanted,
        Some(Arc::new(ratings)),
        now,
        &AtomicBool::new(false),
    )
    .unwrap();
    assert!(problem.is_none());
    assert!(imdb_data::apply(&mut catalog, &found).0);
    for n in 1..=13 {
        let record = &catalog.entries[&key(n)];
        let score = if n <= 3 {
            "7.1".to_owned()
        } else {
            format!("6.{}", n % 10)
        };
        assert_eq!(record.details().imdb_rating, score);
        assert_eq!(record.series_imdb_rating(), "8.2");
        assert!(record.is_manual_match());
        assert!(episode_to_rate(record).is_none());
    }
    fs::remove_dir_all(&dir).ok();
}

fn cached_title_scan(titles: [&str; 2]) -> (AxonDirectoryCatalog, ScanResult) {
    cached_title_scan_for(titles, "42")
}

fn cached_title_scan_for(titles: [&str; 2], tvdb_show: &str) -> (AxonDirectoryCatalog, ScanResult) {
    title_scan_until(titles, tvdb_show, false)
}

fn title_scan_until(
    titles: [&str; 2],
    tvdb_show: &str,
    cancel_second: bool,
) -> (AxonDirectoryCatalog, ScanResult) {
    use crate::Core::{omdb::OmdbClient, test_server::serve, tmdb::TmdbClient, tvdb::TvdbClient};
    let dir = scratch_dir("cached-title");
    let mut catalog = AxonDirectoryCatalog::default();
    for (n, title) in (1..).zip(titles) {
        let key = format!("Sweetpea S01E{n:02}.mkv");
        let path = touch(&dir, &key, 20 + n as usize);
        let mut row = sweetpea_episode(&path, n, "", 42);
        if let AxonCatalogRecord::TvSeriesEpisode {
            episode_name,
            series_tvdb_id,
            ..
        } = &mut row
        {
            *episode_name = title.into();
            *series_tvdb_id = tvdb_show.into();
        }
        row.set_series_imdb_rating("8.2");
        row.set_imdb_rated_unix_secs(80);
        assert!(NativeEpisode::from_record(&row).is_none());
        catalog.entries.insert(key, row);
    }
    // The provider's local order differs from IMDb's order.
    let (base, seen) = serve(vec![(
        "GET",
        "Season=1",
        200,
        r#"{
            "Season":"1", "seriesID":"tt1000001", "Response":"True", "Episodes":[
                {"Episode":"1","Title":"Second Tide","imdbID":"tt1000002","imdbRating":"N/A"},
                {"Episode":"2","Title":"First Light","imdbID":"tt1000003","imdbRating":"7.4"},
                {"Episode":"3","Title":"3","imdbID":"tt1000004","imdbRating":"8.4"}
            ]}"#
        .into(),
    )]);
    let lookup = Lookup::with_clients(
        OmdbClient::with_endpoint("key".into(), None, format!("{base}/"), true),
        TvdbClient::with_endpoint(TvdbCredentials::default(), None, format!("{base}/v4"), true),
        TmdbClient::with_endpoint(TmdbToken::default(), None, format!("{base}/3"), true),
    );
    let req = request(&dir, snapshot_of(&catalog));
    let cancel = req.cancel.clone();
    let result = scan_with(req, lookup, |event| {
        if cancel_second && event.total != 0 && event.current == 2 {
            cancel.store(true, Ordering::Relaxed);
        }
    });
    assert_eq!(seen.lock().unwrap().len(), 1);
    assert!(result.omdb_problem.is_none());
    fs::remove_dir_all(dir).unwrap();
    (catalog, result)
}

#[test]
fn cancelling_on_the_next_file_preserves_a_completed_title_score_and_its_link() {
    let (mut catalog, result) = title_scan_until(["First Light", "Second Tide"], "", true);
    assert!(result.cancelled);
    assert_eq!(result.ratings.len(), 1);
    assert_eq!(result.ratings[0].rating, "7.4");
    merge::apply_scan_result(&mut catalog, &result);
    assert_eq!(
        catalog.entries["Sweetpea S01E01.mkv"].title_imdb_id(),
        "tt1000003"
    );
}

#[test]
fn named_episodes_without_native_ids_use_unique_titles_and_recheck_the_live_name() {
    let (mut catalog, scan) = cached_title_scan_for(["First Light", "Second Tide"], "");
    let key = "Sweetpea S01E01.mkv";
    let other = "Sweetpea S01E02.mkv";
    assert_eq!(scan.episode_ids.len(), 2);
    assert_eq!(scan.ratings.len(), 1);
    let mut changed = catalog.clone();
    if let AxonCatalogRecord::TvSeriesEpisode { episode_name, .. } =
        changed.entries.get_mut(key).unwrap()
    {
        *episode_name = "Episode #1.1".into();
    }
    let before = changed.entries[key].clone();
    merge::apply_scan_result(&mut changed, &scan);
    assert_eq!(changed.entries[key], before);
    merge::apply_scan_result(&mut catalog, &scan);
    assert_eq!(catalog.entries[key].title_imdb_id(), "tt1000003");
    assert_eq!(catalog.entries[key].details().imdb_rating, "7.4");
    assert_eq!(catalog.entries[other].title_imdb_id(), "tt1000002");
    assert!(catalog.entries[other].details().imdb_rating.is_empty());
}

#[test]
fn unavailable_provider_ids_behave_like_empty_ids_for_episode_ratings() {
    let mut row = sweetpea_episode(Path::new("one.mkv"), 1, "", 42);
    let baseline = episode_to_rate(&row).unwrap();
    assert!(baseline.expected_title.is_none());
    if let AxonCatalogRecord::TvSeriesEpisode {
        series_tmdb_id,
        series_tvdb_id,
        episode_tmdb_id,
        episode_tvdb_id,
        ..
    } = &mut row
    {
        *series_tmdb_id = " N/A ".into();
        *series_tvdb_id = " ".into();
        *episode_tmdb_id = "\t".into();
        *episode_tvdb_id = "n/a".into();
    }
    assert_eq!(episode_to_rate(&row).unwrap(), baseline);
    if let AxonCatalogRecord::TvSeriesEpisode {
        episode_tvdb_id, ..
    } = &mut row
    {
        *episode_tvdb_id = "12345".into();
    }
    assert_eq!(
        episode_to_rate(&row).unwrap().expected_title.as_deref(),
        Some("Episode #1.1")
    );
}

#[test]
fn number_only_omdb_checks_require_matching_placeholders_without_native_ids() {
    let mut row = sweetpea_episode(Path::new("one.mkv"), 1, "", 42);
    for name in ["", " N/A ", "Episode", "Episode 01", "Episode #1.1"] {
        if let AxonCatalogRecord::TvSeriesEpisode { episode_name, .. } = &mut row {
            *episode_name = name.into();
        }
        assert_eq!(
            episode_to_rate(&row).unwrap().expected_title,
            None,
            "{name}"
        );
    }
    for name in ["Episode 02", "Episode #2.1", "3"] {
        if let AxonCatalogRecord::TvSeriesEpisode { episode_name, .. } = &mut row {
            *episode_name = name.into();
        }
        assert!(episode_to_rate(&row).is_none(), "{name}");
    }
    assert!(row.set_episode_imdb_id("tt1000003"));
    assert_eq!(
        episode_to_rate(&row).unwrap().expected_id.as_deref(),
        Some("tt1000003")
    );
}

#[test]
fn a_title_match_without_native_episode_id_survives_a_missing_omdb_score() {
    use crate::Core::imdb_data;
    let (mut catalog, result) = cached_title_scan(["First Light", "Second Tide"]);
    let now = result.started_unix_secs;
    assert_eq!(result.episode_ids.len(), 2);
    assert_eq!(result.ratings.len(), 1);
    assert_eq!(result.ratings[0].queried_id.as_deref(), Some("tt1000003"));
    assert_eq!(merge::apply_scan_result(&mut catalog, &result).updated, 2);
    let first = &catalog.entries["Sweetpea S01E01.mkv"];
    assert_eq!(first.title_imdb_id(), "tt1000003");
    assert_eq!(first.details().imdb_rating, "7.4");
    let second = &catalog.entries["Sweetpea S01E02.mkv"];
    assert_eq!(second.title_imdb_id(), "tt1000002");
    assert_eq!(second.imdb_listed_unix_secs(), now);
    assert_eq!(second.imdb_rated_unix_secs(), 0);
    assert!(second.details().imdb_rating.is_empty());
    assert!(!merge::apply_scan_result(&mut catalog, &result).changed());

    let wanted = imdb_data::wanted(&catalog, now);
    assert!(wanted.ratings && wanted.episodes.is_empty());
    let table =
        b"tconst\taverageRating\tnumVotes\ntt1000001\t8.2\t1000\ntt1000002\t6.7\t50\ntt1000003\t7.4\t50\n";
    let ratings = imdb_data::Ratings::read(table.as_slice(), now).unwrap();
    let (found, problem) = imdb_data::ask(
        &wanted,
        Some(Arc::new(ratings)),
        now,
        &AtomicBool::new(false),
    )
    .unwrap();
    assert!(problem.is_none());
    assert!(imdb_data::apply(&mut catalog, &found).0);
    let second = &catalog.entries["Sweetpea S01E02.mkv"];
    assert_eq!(second.details().imdb_rating, "6.7");
    assert_eq!(second.series_imdb_rating(), "8.2");
}

#[test]
fn a_remount_cannot_make_a_stale_title_match_look_current() {
    let (mut catalog, mut result) = cached_title_scan(["First Light", "Second Tide"]);
    let key = "Sweetpea S01E01.mkv";
    let row = catalog.entries.get_mut(key).unwrap();
    let observed = *row.fingerprint();
    let path = row.file_path().to_owned();
    result.refreshed.push((key.into(), path.clone(), observed));
    row.set_file_path("/old/mount/Sweetpea S01E01.mkv".into());
    row.set_fingerprint(FileFingerprint {
        object: None,
        ..observed
    });

    // A file with the same content stamp can still learn its number.
    let mut unchanged = catalog.clone();
    merge::apply_scan_result(&mut unchanged, &result);
    let accepted = &unchanged.entries[key];
    assert_eq!(accepted.fingerprint(), &observed);
    assert_eq!(accepted.file_path(), path);
    assert_eq!(accepted.title_imdb_id(), "tt1000003");
    assert_eq!(accepted.details().imdb_rating, "7.4");

    // A different file appeared at that key while the request was in flight.
    let replacement = catalog.entries.get_mut(key).unwrap();
    replacement.set_fingerprint(FileFingerprint {
        size_bytes: observed.size_bytes + 1,
        ..observed
    });
    let before = replacement.clone();
    for _ in 0..2 {
        merge::apply_scan_result(&mut catalog, &result);
        assert_eq!(catalog.entries[key], before);
    }
}

#[test]
fn title_links_and_scores_reject_stale_edits_and_hidden_conflicts() {
    let (catalog, result) = cached_title_scan(["First Light", "Second Tide"]);
    let key = "Sweetpea S01E01.mkv";
    for change in 0..10 {
        let mut live = catalog.clone();
        let row = live.entries.get_mut(key).unwrap();
        let AxonCatalogRecord::TvSeriesEpisode {
            episode_name,
            episode_tvdb_id,
            series_tvdb_id,
            episode_imdb_url,
            episode_number,
            fingerprint,
            last_lookup_unix_secs,
            ..
        } = row
        else {
            unreachable!()
        };
        match change {
            0 => *episode_name = "Changed".into(),
            1 => *episode_tvdb_id = "777".into(),
            2 => *series_tvdb_id = "888".into(),
            3 => *episode_imdb_url = omdb::imdb_title_url("tt1000099"),
            4 => *episode_number = 9,
            5 => fingerprint.size_bytes += 1,
            6 => *last_lookup_unix_secs += 1,
            7 => row.set_manual_match(true),
            8 => {
                row.set_imdb_listed_unix_secs(99);
            }
            _ => row.set_imdb_rating("8.8".into(), 99),
        }
        let before = row.clone();
        merge::apply_scan_result(&mut live, &result);
        assert_eq!(live.entries[key], before, "change {change}");
    }
    for (number, id) in [(7, "tt1000003"), (1, "tt1000099")] {
        let mut live = catalog.clone();
        let mut other = sweetpea_episode(Path::new("hidden.mkv"), number, "8.0", 42);
        assert!(other.set_episode_imdb_id(id));
        let hidden = BTreeMap::from([("hidden.mkv".to_owned(), other)]);
        merge::apply_scan_result_with_hidden(&mut live, &result, &hidden);
        assert_eq!(live.entries[key], catalog.entries[key]);
        assert_eq!(
            live.entries["Sweetpea S01E02.mkv"].title_imdb_id(),
            "tt1000002"
        );
    }
}

#[test]
fn a_shared_title_cannot_give_two_different_episodes_the_same_page_or_score() {
    let (mut catalog, mut result) = cached_title_scan(["First Light", "First Light"]);
    assert_eq!(result.episode_ids.len(), 2);
    assert_eq!(result.ratings.len(), 2);
    for _ in 0..2 {
        assert!(!merge::apply_scan_result(&mut catalog, &result).changed());
        result.episode_ids.reverse();
        result.ratings.reverse();
    }
    assert!(
        catalog
            .entries
            .values()
            .all(|row| row.title_imdb_id().is_empty() && row.details().imdb_rating.is_empty())
    );
}

#[test]
fn numeric_or_unmatched_titles_do_not_authorise_an_episode_link() {
    let (mut catalog, result) = cached_title_scan(["3", "No Match"]);
    assert!(result.episode_ids.is_empty() && result.ratings.is_empty());
    assert!(!merge::apply_scan_result(&mut catalog, &result).changed());
}

// Supply the same pair of answers the scanner records when a TVDb
// cross-reference is followed by an OMDb lookup of that exact ID.
fn native_replies(rows: &[(&str, u32, &str, &str)]) -> (AxonDirectoryCatalog, ScanResult) {
    let mut catalog = AxonDirectoryCatalog::default();
    let mut scan = ScanResult::default();
    for (i, &(key, number, native_id, imdb_id)) in rows.iter().enumerate() {
        let mut row = sweetpea_episode(Path::new(key), number, "", 42);
        if let AxonCatalogRecord::TvSeriesEpisode {
            series_tvdb_id,
            episode_tvdb_id,
            ..
        } = &mut row
        {
            *series_tvdb_id = "42".into();
            *episode_tvdb_id = native_id.into();
        }
        let fingerprint = FileFingerprint {
            size_bytes: 100 + i as u64,
            modified_unix_secs: 21,
            object: Some([8, 50 + i as u64]),
            ..Default::default()
        };
        row.set_fingerprint(fingerprint);
        scan.seen_keys.insert(key.into());
        scan.episode_ids.push(EpisodeIdChecked {
            key: key.into(),
            fingerprint,
            asked: EpisodeIdSource::Native(NativeEpisode::from_record(&row).unwrap()),
            imdb_id: Some(imdb_id.into()),
            checked: 100,
        });
        scan.ratings.push(OwnRatingFound {
            key: key.into(),
            fingerprint,
            asked: episode_to_rate(&row).unwrap(),
            queried_id: Some(imdb_id.into()),
            numbered_id: None,
            rating: "7.4".into(),
            looked_up_at: 100,
        });
        catalog.entries.insert(key.into(), row);
    }
    (catalog, scan)
}

#[test]
fn a_verified_native_episode_can_gain_its_page_without_an_imdb_series_link() {
    let (mut catalog, mut scan) = native_replies(&[("one", 1, "15", "tt1000002")]);
    let row = catalog.entries.get_mut("one").unwrap();
    if let AxonCatalogRecord::TvSeriesEpisode {
        series_imdb_id,
        series_imdb_url,
        ..
    } = row
    {
        series_imdb_id.clear();
        series_imdb_url.clear();
    }
    assert!(episode_to_rate(row).is_none());
    scan.ratings.clear();
    scan.episode_ids[0].asked = EpisodeIdSource::Native(NativeEpisode::from_record(row).unwrap());
    merge::apply_scan_result(&mut catalog, &scan);
    let saved = &catalog.entries["one"];
    assert_eq!(saved.title_imdb_id(), "tt1000002");
    assert_eq!(saved.imdb_listed_unix_secs(), 100);
    assert!(saved.series_imdb_id().is_empty());
    assert!(saved.details().imdb_rating.is_empty());
}

#[test]
fn native_series_slots_block_disputes_even_without_an_imdb_parent() {
    for tvdb in [true, false] {
        let (mut catalog, mut scan) = native_replies(&[
            ("one", 1, "15", "tt1000002"),
            ("rival", 1, "16", "tt1000003"),
            ("copy", 2, "17", "tt1000004"),
            ("duplicate", 2, "017", "tt1000004"),
            ("other provider", 1, "15", "tt1000005"),
            ("other season", 1, "18", "tt1000006"),
        ]);
        scan.ratings.clear();
        for check in &mut scan.episode_ids {
            let row = catalog.entries.get_mut(&check.key).unwrap();
            if let AxonCatalogRecord::TvSeriesEpisode {
                series_imdb_id,
                series_imdb_url,
                series_tvdb_id,
                series_tmdb_id,
                episode_tvdb_id,
                episode_tmdb_id,
                season_number,
                ..
            } = row
            {
                series_imdb_id.clear();
                series_imdb_url.clear();
                if check.key == "rival" {
                    *series_tvdb_id = "0042".into();
                }
                if check.key == "other season" {
                    *season_number = Some(2);
                }
                if tvdb == (check.key == "other provider") {
                    std::mem::swap(series_tvdb_id, series_tmdb_id);
                    std::mem::swap(episode_tvdb_id, episode_tmdb_id);
                }
            }
            check.asked = EpisodeIdSource::Native(NativeEpisode::from_record(row).unwrap());
        }
        for _ in 0..2 {
            let mut current = catalog.clone();
            merge::apply_scan_result(&mut current, &scan);
            for key in ["one", "rival"] {
                assert_eq!(current.entries[key], catalog.entries[key]);
            }
            for (key, id) in [
                ("copy", "tt1000004"),
                ("duplicate", "tt1000004"),
                ("other provider", "tt1000005"),
                ("other season", "tt1000006"),
            ] {
                assert_eq!(current.entries[key].title_imdb_id(), id, "{key}");
            }
            scan.episode_ids.reverse();
        }

        // A saved claim in the hidden files also reserves the native
        // position, whether or not that copy knows the IMDb parent.
        let mut rival = catalog.entries.remove("rival").unwrap();
        assert!(rival.set_episode_imdb_id("tt1000003"));
        scan.episode_ids.retain(|q| q.key != "rival");
        scan.seen_keys.remove("rival");
        for linked in [false, true] {
            if linked && let AxonCatalogRecord::TvSeriesEpisode { series_imdb_id, .. } = &mut rival
            {
                *series_imdb_id = "tt1000001".into();
            }
            let hidden = BTreeMap::from([("rival".into(), rival.clone())]);
            let mut current = catalog.clone();
            merge::apply_scan_result_with_hidden(&mut current, &scan, &hidden);
            assert_eq!(current.entries["one"], catalog.entries["one"]);
            assert_eq!(current.entries["copy"].title_imdb_id(), "tt1000004");
        }
    }
}

#[test]
fn hidden_episode_conflicts_block_native_links_and_their_scores() {
    let (catalog, scan) = native_replies(&[("one", 1, "15", "tt1000002")]);
    for (number, id, allowed) in [
        (2, "tt1000002", false),
        (1, "tt1000003", false),
        (1, "tt1000002", true),
    ] {
        let mut other = catalog.entries["one"].clone();
        if let AxonCatalogRecord::TvSeriesEpisode { episode_number, .. } = &mut other {
            *episode_number = number;
        }
        assert!(other.set_episode_imdb_id(id));
        let hidden = BTreeMap::from([("copy".into(), other)]);
        let mut current = catalog.clone();
        merge::apply_scan_result_with_hidden(&mut current, &scan, &hidden);
        let row = &current.entries["one"];
        if allowed {
            assert_eq!(row.title_imdb_id(), "tt1000002");
            assert_eq!(row.details().imdb_rating, "7.4");
        } else {
            assert_eq!(row, &catalog.entries["one"], "hidden {number} {id}");
        }
    }
}

#[test]
fn competing_native_replies_are_rejected_in_either_order_without_losing_good_copies() {
    for (number, native, imdb) in [
        (2, "16", "tt1000002"),
        (1, "16", "tt1000003"),
        (2, "15", "tt1000003"),
    ] {
        let (catalog, mut scan) = native_replies(&[
            ("one", 1, "15", "tt1000002"),
            ("other", number, native, imdb),
            ("three", 3, "17", "tt1000004"),
            ("copy", 3, "017", "tt1000004"),
        ]);
        for _ in 0..2 {
            let mut current = catalog.clone();
            merge::apply_scan_result(&mut current, &scan);
            for key in ["one", "other"] {
                assert_eq!(current.entries[key], catalog.entries[key]);
            }
            for key in ["three", "copy"] {
                assert_eq!(current.entries[key].title_imdb_id(), "tt1000004");
                assert_eq!(current.entries[key].details().imdb_rating, "7.4");
            }
            scan.episode_ids.reverse();
            scan.ratings.reverse();
        }
    }
}

#[test]
fn a_remount_cannot_reinstate_a_stale_native_episode_reply() {
    let (catalog, mut scan) = native_replies(&[("one", 1, "15", "tt1000002")]);
    let observed = *catalog.entries["one"].fingerprint();
    scan.refreshed
        .push(("one".into(), "/new/one".into(), observed));
    for stamp in [
        observed.with_object(Some([8, 99])),
        FileFingerprint {
            size_bytes: observed.size_bytes + 1,
            ..observed
        },
        observed.with_object(None),
    ] {
        let mut current = catalog.clone();
        current
            .entries
            .get_mut("one")
            .unwrap()
            .set_fingerprint(stamp);
        let before = current.entries["one"].clone();
        for _ in 0..2 {
            merge::apply_scan_result(&mut current, &scan);
            let row = &current.entries["one"];
            if stamp.object.is_none() {
                assert_eq!(*row.fingerprint(), observed);
                assert_eq!(row.title_imdb_id(), "tt1000002");
                assert_eq!(row.details().imdb_rating, "7.4");
            } else {
                assert_eq!(row, &before);
            }
        }
    }
}

#[test]
fn a_pinned_missing_score_uses_the_verified_episode_id() {
    let mut e = sweetpea_episode(Path::new("one.mkv"), 1, "", 15);
    e.set_manual_match(true);
    if let AxonCatalogRecord::TvSeriesEpisode {
        episode_imdb_id, ..
    } = &mut e
    {
        *episode_imdb_id = "tt1234567".into();
    }
    assert_eq!(
        episode_to_rate(&e).unwrap().expected_id.as_deref(),
        Some("tt1234567")
    );
}

#[test]
fn native_missing_score_requires_title_corroboration() {
    let mut e = sweetpea_episode(Path::new("two.mkv"), 2, "N/A", 15);
    if let AxonCatalogRecord::TvSeriesEpisode {
        episode_tmdb_id,
        episode_name,
        ..
    } = &mut e
    {
        *episode_tmdb_id = "444".into();
        *episode_name = "Second Chance".into();
    }
    assert_eq!(
        episode_to_rate(&e).unwrap().expected_title.as_deref(),
        Some("Second Chance")
    );
}

use super::*;
use crate::Core::{merge, models::ExtendedDetails, omdb, shelf, test_server, visibility};
use std::time::{SystemTime, UNIX_EPOCH as EPOCH};

pub(crate) fn scratch_dir(name: &str) -> PathBuf {
    let nanos = SystemTime::now().duration_since(EPOCH).unwrap().as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "kinochest-scanner-{name}-{}-{nanos}",
        std::process::id()
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// Writes `bytes` zero bytes to `rel` (parts joined with `/`) in `dir`. The path is joined
/// part by part, so on Windows it is spelt as a scan spells it, with backslashes.
pub(crate) fn touch(dir: &Path, rel: &str, bytes: usize) -> PathBuf {
    let path = rel
        .split('/')
        .fold(dir.to_path_buf(), |path, part| path.join(part));
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, vec![0u8; bytes]).unwrap();
    path
}

pub(crate) fn request(folder: &Path, snapshot: ScanSnapshot) -> ScanRequest {
    ScanRequest {
        folder: folder.to_path_buf(),
        snapshot,
        api_key: String::new(),
        omdb_key_added_unix_secs: 0,
        tvdb: TvdbCredentials::default(),
        tvdb_key_added_unix_secs: 0,
        tmdb: TmdbToken::default(),
        tmdb_token_added_unix_secs: 0,
        ignore_samples: true,
        cancel: Arc::new(AtomicBool::new(false)),
        now: 1_800_000_000,
    }
}

fn replace_with_same_stamp(path: &Path) {
    let before = compute_fingerprint(path).unwrap();
    let old = path.with_extension("previous");
    let stamp = fs::metadata(path).unwrap().modified().unwrap();
    fs::rename(path, old).unwrap();
    fs::write(path, vec![7; before.size_bytes as usize]).unwrap();
    fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(stamp)
        .unwrap();
    let after = compute_fingerprint(path).unwrap();
    assert_eq!(before.content_stamp(), after.content_stamp());
    assert_ne!(before.object, after.object);
}

#[test]
fn a_write_before_first_scan_merge_rechecks_the_new_row_without_discovery() {
    use crate::Core::folder_watch::{Left, WatchPaths, path_filter};
    let root = scratch_dir("write-before-merge");
    let identity = media_identity::root_id(&root).unwrap();
    let mut catalog = AxonDirectoryCatalog::default();
    let movie = "Film.mkv";
    let episode = "Show/Season 01/S01E03.mkv";
    touch(&root, movie, 12);
    touch(&root, episode, 25);
    touch(&root, "Other.mkv", 39);
    let scan = scan_directory(request(&root, snapshot_of(&catalog)), |_| {});

    // The worker has read the files, but the UI has no entries to check.
    let writes = vec![touch(&root, movie, 70), touch(&root, "New.mkv", 45)];
    assert!(visibility::arrival_scope(&root, &writes, catalog.entries.keys(), None).is_none());
    let mut changes = WatchPaths::default();
    changes.record(&Left::Arrivals(writes));
    let season = root.join("Show/Season 01");
    fs::remove_dir_all(&season).unwrap();
    changes.record(&Left::Paths(vec![season]));

    let summary = merge::apply_scan_result(&mut catalog, &scan);
    assert_eq!(summary.added, 3);
    assert!(!catalog.entries.contains_key("New.mkv"));
    let scope = visibility::visibility_after_scan(changes, &summary, false).unwrap();
    let includes = path_filter(&root, &scope);
    assert!(!includes("Other.mkv"));
    let candidates = catalog
        .entries
        .iter()
        .filter(|(key, _)| includes(key))
        .map(|(key, row)| (key.clone(), *row.fingerprint(), false))
        .collect();
    let hidden = check_video_paths(&root, &identity, candidates, &AtomicBool::new(false));
    assert_eq!(
        hidden,
        vec![
            (
                movie.to_owned(),
                *catalog.entries[movie].fingerprint(),
                true
            ),
            (
                episode.to_owned(),
                *catalog.entries[episode].fingerprint(),
                true
            ),
        ]
    );
    assert_eq!(
        visibility::visibility_after_scan(WatchPaths::default(), &summary, false),
        None
    );
    assert_eq!(
        visibility::visibility_after_scan(WatchPaths::default(), &summary, true),
        Some(vec![])
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn video_path_checks_hide_deleted_movies_and_missing_seasons_and_restore_only_originals() {
    let root = scratch_dir("check-video-paths");
    let identity = media_identity::root_id(&root).unwrap();
    let cancel = AtomicBool::new(false);
    let film = "Film.mkv";
    let episode = "Show/Season 01/S01E03.mkv";
    let film_path = touch(&root, film, 12);
    let film_fp = compute_fingerprint(&film_path).unwrap();
    let episode_fp = compute_fingerprint(&touch(&root, episode, 25)).unwrap();
    let present = compute_fingerprint(&touch(&root, "Here.mkv", 39)).unwrap();
    let check = |hidden| {
        check_video_paths(
            &root,
            &identity,
            vec![
                (film.into(), film_fp, hidden),
                (episode.into(), episode_fp, hidden),
                ("Here.mkv".into(), present, false),
                ("../Invalid.mkv".into(), present, false),
            ],
            &cancel,
        )
    };
    assert!(check(false).is_empty());
    fs::remove_file(&film_path).unwrap();
    let season = root.join("Show/Season 01");
    let moved = root.join("Moved");
    fs::rename(&season, &moved).unwrap();
    assert_eq!(
        check(false),
        vec![
            (film.into(), film_fp, true),
            (episode.into(), episode_fp, true)
        ]
    );
    assert!(check(true).is_empty());
    fs::rename(&moved, &season).unwrap();
    touch(&root, film, 40);
    assert_eq!(check(true), vec![(episode.into(), episode_fp, false)]);
    replace_with_same_stamp(&root.join(episode));
    assert!(check(true).is_empty());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn only_a_confirmed_change_can_hide_a_video_at_an_occupied_path() {
    let saved = FileFingerprint {
        size_bytes: 75,
        modified_unix_secs: 103,
        object: Some([1, 20]),
        ..Default::default()
    };
    let changed = FileFingerprint {
        size_bytes: 90,
        ..saved
    };
    assert!(confirmed_file_change(saved, changed));
    assert!(confirmed_file_change(
        saved,
        saved.with_object(Some([1, 21]))
    ));
    assert!(confirmed_file_change(saved.content_stamp(), changed));
    assert!(!confirmed_file_change(saved.content_stamp(), saved));
    assert!(!confirmed_file_change(
        saved,
        changed.with_object(Some([2, 21]))
    ));
    assert!(!confirmed_file_change(saved, changed.content_stamp()));
    assert!(!confirmed_file_change(Default::default(), saved));
    assert!(!confirmed_file_change(saved, Default::default()));
}

#[test]
fn a_same_size_and_time_replacement_cannot_stand_in_for_a_watched_file() {
    let root = scratch_dir("watch-identity");
    let identity = media_identity::root_id(&root).unwrap();
    let key = "Movie.2011.mkv";
    let file = touch(&root, key, 42);
    let saved = compute_fingerprint(&file).unwrap();
    let check = |hidden| {
        check_video_paths(
            &root,
            &identity,
            vec![(key.into(), saved, hidden)],
            &AtomicBool::new(false),
        )
    };
    assert!(check(false).is_empty());
    replace_with_same_stamp(&file);
    assert_eq!(check(false), [(key.into(), saved, true)]);
    assert!(check(true).is_empty());
    fs::remove_file(&file).unwrap();
    fs::rename(file.with_extension("previous"), &file).unwrap();
    assert_eq!(check(true), [(key.into(), saved, false)]);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_directory_replacing_a_video_hides_it_before_removal_review() {
    let root = scratch_dir("check-directory-replacement");
    let identity = media_identity::root_id(&root).unwrap();
    let key = "Movie.2011.mkv";
    let path = touch(&root, key, 7);
    let fp = compute_fingerprint(&path).unwrap();
    let cancel = AtomicBool::new(false);
    let check =
        |hidden| check_video_paths(&root, &identity, vec![(key.into(), fp, hidden)], &cancel);
    let saved = root.join("Archived.mkv");
    fs::rename(&path, &saved).unwrap();
    fs::create_dir(&path).unwrap();
    assert_eq!(check(false), vec![(key.into(), fp, true)]);
    assert!(check(true).is_empty());
    fs::remove_dir(&path).unwrap();
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&root, &path).unwrap();
        assert!(check(false).is_empty());
        fs::remove_file(&path).unwrap();
    }
    fs::rename(saved, path).unwrap();
    assert_eq!(check(true), vec![(key.into(), fp, false)]);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_reviewed_episode_on_an_unexpected_volume_keeps_its_visibility() {
    let root = scratch_dir("recording-other-volume");
    let identity = media_identity::root_id(&root).unwrap();
    let key = "Show/Season 02/S02E04.ts";
    let path = touch(&root, key, 72);
    assert!(!read_video_signature(&path).unwrap());
    let found = compute_fingerprint(&path).unwrap();
    let [volume, file] = found.object.unwrap_or_default();
    let saved = found.with_object(Some([volume ^ 1, file]));
    let check = |hidden| {
        check_video_paths_after_scan(
            &root,
            &identity,
            vec![(key.into(), saved, hidden)],
            &AtomicBool::new(false),
            &BTreeSet::from([key.into()]),
        )
    };
    assert!(check(false).is_empty());
    assert!(check(true).is_empty());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn reviewed_shared_recordings_need_a_video_signature_to_return_even_at_epoch() {
    let root = scratch_dir("check-shared-replacement");
    let identity = media_identity::root_id(&root).unwrap();
    let key = "Recording.2001.ts";
    let path = root.join(key);
    let mut packets = vec![0xff; 40 * 188];
    for packet in packets.as_chunks_mut::<188>().0 {
        packet[0] = 0x47;
    }
    let write = |bytes: &[u8]| {
        fs::write(&path, bytes).unwrap();
        fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH)
            .unwrap();
        compute_fingerprint(&path).unwrap()
    };
    let original = write(&packets);
    assert_eq!(original.modified_unix_secs, 0);
    let mut catalog = AxonDirectoryCatalog {
        library_root: root.to_string_lossy().into_owned(),
        root_identity: identity.clone(),
        ..Default::default()
    };
    let first = scan_directory(request(&root, ScanSnapshot::new()), |_| {});
    merge::apply_scan_result(&mut catalog, &first);
    assert!(catalog.entries.contains_key(key));
    // An in-place change can preserve the file number, length and time.
    assert_eq!(write(&vec![b' '; packets.len()]), original);
    let second = scan_directory(request(&root, snapshot_of(&catalog)), |_| {});
    assert!(second.can_remove(key));
    let reviewed = BTreeSet::from([key.to_owned()]);
    let check = |hidden, candidates: &BTreeSet<String>| {
        check_video_paths_after_scan(
            &root,
            &identity,
            vec![(key.to_owned(), original, hidden)],
            &AtomicBool::new(false),
            candidates,
        )
    };
    assert!(check(false, &BTreeSet::new()).is_empty());
    assert_eq!(
        check(false, &reviewed),
        vec![(key.to_owned(), original, true)]
    );
    assert!(check(true, &reviewed).is_empty());
    assert_eq!(write(&packets), original);
    assert!(check(false, &reviewed).is_empty());
    assert_eq!(
        check(true, &BTreeSet::new()),
        vec![(key.to_owned(), original, false)]
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn video_path_checks_preserve_offline_replaced_and_cancelled_libraries() {
    let dir = scratch_dir("check-video-drive");
    let root = dir.join("Library");
    let file = touch(&root, "Film.mkv", 90);
    let identity = media_identity::root_id(&root).unwrap();
    let fp = compute_fingerprint(&file).unwrap();
    let check = |cancel| {
        check_video_paths(
            &root,
            &identity,
            vec![("Film.mkv".into(), fp, false)],
            &AtomicBool::new(cancel),
        )
    };
    fs::remove_file(file).unwrap();
    assert!(check(true).is_empty());
    assert_eq!(check(false).len(), 1);
    fs::rename(&root, dir.join("Disconnected")).unwrap();
    assert!(check(false).is_empty());
    fs::create_dir(&root).unwrap();
    assert!(check(false).is_empty());
    fs::remove_dir_all(dir).unwrap();
}

#[cfg(unix)]
#[test]
fn a_restored_file_link_must_still_play_the_original_video_inside_the_library() {
    use std::os::unix::fs::symlink;
    let parent = scratch_dir("returning-file-link");
    let root = parent.join("Library");
    let original = touch(&root, "Original.mkv", 38);
    let key = "Film.mkv";
    let link = root.join(key);
    symlink(&original, &link).unwrap();
    let mut catalog = AxonDirectoryCatalog::default();
    let scan = scan_directory(request(&root, ScanSnapshot::new()), |_| {});
    merge::apply_scan_result(&mut catalog, &scan);
    let saved = *catalog.entries[key].fingerprint();
    let identity = media_identity::root_id(&root).unwrap();
    let check = |hidden| {
        check_video_paths(
            &root,
            &identity,
            vec![(key.to_owned(), saved, hidden)],
            &AtomicBool::new(false),
        )
    };
    fs::remove_file(&link).unwrap();
    assert_eq!(check(false), vec![(key.to_owned(), saved, true)]);
    let outside = parent.join("Outside.mkv");
    fs::hard_link(&original, &outside).unwrap();
    for target in [
        outside,
        root.join("Offline.mkv"),
        touch(&root, "Other.mkv", 72),
    ] {
        symlink(target, &link).unwrap();
        assert!(check(true).is_empty());
        fs::remove_file(&link).unwrap();
    }
    symlink(&original, &link).unwrap();
    assert_eq!(check(true), vec![(key.to_owned(), saved, false)]);
    fs::remove_dir_all(parent).unwrap();
}

#[cfg(unix)]
#[test]
fn a_video_link_switched_between_watch_events_hides_only_a_verified_replacement() {
    use std::os::unix::fs::symlink;
    let parent = scratch_dir("switching-link");
    let root = parent.join("Library");
    let key = "Film.mkv";
    let original = touch(&root, "Original.mkv", 24);
    let other = touch(&root, "Other.mkv", 24);
    fs::File::options()
        .write(true)
        .open(&other)
        .unwrap()
        .set_modified(fs::metadata(&original).unwrap().modified().unwrap())
        .unwrap();
    let link = root.join(key);
    symlink(&original, &link).unwrap();
    let saved = compute_fingerprint(&link).unwrap();
    let changed = compute_fingerprint(&other).unwrap();
    assert_eq!(saved.content_stamp(), changed.content_stamp());
    assert_ne!(saved.object, changed.object);
    let identity = media_identity::root_id(&root).unwrap();
    let check = |hidden| {
        check_video_paths(
            &root,
            &identity,
            vec![(key.to_owned(), saved, hidden)],
            &AtomicBool::new(false),
        )
    };
    let switch = |target: &Path| {
        let next = root.join("link.next");
        symlink(target, &next).unwrap();
        fs::rename(next, &link).unwrap();
    };
    assert!(check(false).is_empty());
    switch(&root.join("Unavailable.mkv"));
    assert!(check(false).is_empty());
    switch(&touch(&parent, "External.mkv", 30));
    assert!(check(false).is_empty());
    switch(&other);
    assert_eq!(check(false), [(key.to_owned(), saved, true)]);
    assert!(check(true).is_empty());
    switch(&original);
    assert_eq!(check(true), [(key.to_owned(), saved, false)]);
    assert!(check(false).is_empty());
    fs::remove_dir_all(parent).unwrap();
}

#[cfg(unix)]
#[test]
fn video_path_checks_do_not_assume_a_link_or_access_failure_means_deleted() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let root = scratch_dir("check-video-inaccessible");
    let identity = media_identity::root_id(&root).unwrap();
    let file = touch(&root, "Private/Film.mkv", 13);
    let fp = compute_fingerprint(&file).unwrap();
    let folder = root.join("Private");
    let old = fs::metadata(&folder).unwrap().permissions();
    fs::set_permissions(&folder, fs::Permissions::from_mode(0o0)).unwrap();
    symlink(root.join("Absent"), root.join("Show")).unwrap();
    symlink(root.join("Absent.mkv"), root.join("Film.mkv")).unwrap();
    let paths =
        ["Private/Film.mkv", "Show/S01E02.mkv", "Film.mkv"].map(|key| (key.to_owned(), fp, false));
    let changes = check_video_paths(&root, &identity, paths.into(), &AtomicBool::new(false));
    fs::set_permissions(&folder, old).unwrap();
    fs::remove_dir_all(root).unwrap();
    assert!(changes.is_empty());
}

#[test]
fn a_temporarily_hidden_video_remains_a_scan_source_for_renames() {
    let root = scratch_dir("check-video-rename");
    let name = "Film.2001.mkv";
    touch(&root, name, 42);
    touch(&root, "Here.mkv", 72);
    let mut catalog = AxonDirectoryCatalog::default();
    let first = scan_directory(request(&root, snapshot_of(&catalog)), |_| {});
    merge::apply_scan_result(&mut catalog, &first);
    let original = snapshot_of(&catalog);
    let hidden = BTreeMap::from([(name.to_owned(), catalog.entries.remove(name).unwrap())]);
    fs::create_dir(root.join("Movies")).unwrap();
    fs::rename(root.join(name), root.join("Movies/Film.2001.mkv")).unwrap();
    let snapshot = snapshot_with_missing(&catalog, &hidden);
    assert_eq!(snapshot, original);
    let scan = scan_directory(request(&root, snapshot), |_| {});
    assert!(
        scan.moved
            .iter()
            .any(|m| m.from == name && m.to == "Movies/Film.2001.mkv")
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_replacement_with_the_same_stamp_is_reviewed_after_the_catalogue_is_reopened() {
    use crate::Core::catalogue::{CATALOGUE_FOLDER, CatalogUpdate, Catalogue};
    let dir = scratch_dir("same-stamp-restart");
    let key = "Film.2001.mkv";
    let movie = touch(&dir, key, 42);
    let mut catalog = AxonDirectoryCatalog {
        library_root: dir.to_str().unwrap().to_owned(),
        root_identity: media_identity::root_id(&dir).unwrap(),
        ..Default::default()
    };
    let first = scan_directory(request(&dir, ScanSnapshot::new()), |_| {});
    merge::apply_scan_result(&mut catalog, &first);
    let row = catalog.entries.get_mut(key).unwrap();
    let old = *row.fingerprint();
    assert!(old.object.is_some());
    if let AxonCatalogRecord::Movie {
        imdb_id, imdb_url, ..
    } = row
    {
        *imdb_id = "tt0133093".into();
        *imdb_url = omdb::imdb_title_url(imdb_id);
    }
    row.set_watched(true);
    row.set_added_unix_secs(400);
    let catalogue_folder = dir.join(CATALOGUE_FOLDER);
    Catalogue::open(&catalogue_folder)
        .unwrap()
        .save(&CatalogUpdate::full(catalog))
        .unwrap();
    replace_with_same_stamp(&movie);
    let mut loaded = Catalogue::open(&catalogue_folder)
        .unwrap()
        .load(&dir)
        .unwrap()
        .catalog;
    assert_eq!(*loaded.entries[key].fingerprint(), old);
    let mut review = scan_directory(request(&dir, snapshot_of(&loaded)), |_| {});
    let replacement = compute_fingerprint(&movie).unwrap();
    assert_eq!(review.deferred_replacements[key], replacement);
    assert!(loaded.entries[key].has_match());
    assert!(review_still_valid(&review, &[], &AtomicBool::new(false)));
    accept_reviewed_replacements(&mut review);
    merge::apply_scan_result(&mut loaded, &review);
    Catalogue::open(&catalogue_folder)
        .unwrap()
        .save(&CatalogUpdate::full(loaded))
        .unwrap();
    let reopened = Catalogue::open(&catalogue_folder)
        .unwrap()
        .load(&dir)
        .unwrap()
        .catalog;
    let current = &reopened.entries[key];
    assert_eq!(*current.fingerprint(), replacement);
    // A review can update a temporarily hidden record. The post-scan
    // check must then admit this replacement under its new fingerprint.
    assert_eq!(
        check_video_paths(
            &dir,
            &reopened.root_identity,
            vec![(key.into(), replacement, true)],
            &AtomicBool::new(false),
        ),
        [(key.into(), replacement, false)]
    );
    assert!(current.is_watched() && !current.has_match());
    assert_eq!(current.added_unix_secs(), 400);
    assert!(
        scan_directory(request(&dir, snapshot_of(&reopened)), |_| {})
            .deferred_replacements
            .is_empty()
    );
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn an_approved_movie_survives_reopening_the_catalogue_and_an_episode_shaped_rename() {
    use crate::Core::catalogue::{CATALOGUE_FOLDER, CatalogUpdate, Catalogue};
    use std::io::Write;
    let dir = scratch_dir("approved-movie");
    let root = dir.join("Library");
    let first_key = "Films/Clouded Harbour (2012).mkv";
    let second_key = "Films/Clouded Harbour.S02E07.mkv";
    let original = touch(&root, first_key, 78);
    let mut catalog = AxonDirectoryCatalog {
        library_root: root.to_str().unwrap().to_owned(),
        root_identity: media_identity::root_id(&root).unwrap(),
        ..Default::default()
    };
    let first = scan_directory(request(&root, ScanSnapshot::new()), |_| {});
    merge::apply_scan_result(&mut catalog, &first);
    let row = catalog.entries.get_mut(first_key).unwrap();
    row.set_watched(true);
    row.set_shelf_genre("Mystery".into());
    let catalogue_folder = dir.join(CATALOGUE_FOLDER);
    let catalogue = Catalogue::open(&catalogue_folder).unwrap();
    catalogue
        .save(&CatalogUpdate::full(catalog.clone()))
        .unwrap();

    // The suggestion goes through the normal compressed data reader, file
    // verification and partial catalogue save before the first restart.
    let write = |name: &str, data: &[u8]| {
        let mut gzip = flate2::write::GzEncoder::new(
            fs::File::create(dir.join(name)).unwrap(),
            flate2::Compression::fast(),
        );
        gzip.write_all(data).unwrap();
        gzip.finish().unwrap();
    };
    write(
        "title.basics.tsv.gz",
        b"tconst\ttitleType\tprimaryTitle\toriginalTitle\tisAdult\tstartYear\tendYear\truntimeMinutes\tgenres\n\
          tt9700000004\tmovie\tClouded Harbour\tClouded Harbour\t0\t2012\t\\N\t94\tDrama\n",
    );
    write(
        "title.ratings.tsv.gz",
        b"tconst\taverageRating\tnumVotes\ntt9700000004\t7.4\t16\n",
    );
    let cancel = AtomicBool::new(false);
    let now = first.started_unix_secs + 2;
    let found = imdb_data::movies::find_in(&catalog, now, &cancel, &dir).unwrap();
    let choices = found
        .into_iter()
        .map(crate::Core::rematch::review::Proposal::Movie)
        .collect();
    let checked =
        crate::Core::rematch::review::verify(&root, &catalog.root_identity, choices, &cancel)
            .unwrap();
    assert_eq!(checked.len(), 1);
    let mut approved = checked[0].accepted(&catalog, now).unwrap();
    assert!(approved.is_manual_match() && approved.is_watched());
    assert_eq!(approved.details().imdb_rating, "7.4");
    assert_eq!(approved.shelf_genre(), "Mystery");
    catalogue
        .save(&CatalogUpdate {
            library_root: catalog.library_root,
            root_identity: catalog.root_identity,
            entries: Arc::new(BTreeMap::from([(first_key.to_owned(), approved.clone())])),
            amendments: None,
            complete: false,
        })
        .unwrap();
    drop(catalogue);

    let catalogue = Catalogue::open(&catalogue_folder).unwrap();
    let mut loaded = catalogue.load(&root).unwrap().catalog;
    assert_eq!(loaded.entries[first_key], approved);
    let renamed = models::library_path(&root, second_key);
    fs::rename(original, &renamed).unwrap();
    assert!(parse_video_path(&renamed, Some(&root)).is_episode());
    let scan = scan_directory(request(&root, snapshot_of(&loaded)), |_| {});
    assert_eq!(merge::apply_scan_result(&mut loaded, &scan).moved, 1);
    catalogue.save(&CatalogUpdate::full(loaded)).unwrap();
    drop(catalogue);

    let mut reopened = Catalogue::open(&catalogue_folder)
        .unwrap()
        .load(&root)
        .unwrap()
        .catalog;
    let again = scan_directory(request(&root, snapshot_of(&reopened)), |_| {});
    assert!(!merge::apply_scan_result(&mut reopened, &again).changed());
    approved.set_file_path(renamed.display().to_string());
    approved.set_raw_filename(file_name_of(&renamed));
    assert_eq!(reopened.entries.len(), 1);
    assert_eq!(reopened.entries[second_key], approved);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn approved_tv_episodes_keep_their_ids_and_recover_a_missing_score_on_the_rename_scan() {
    use crate::Core::rematch::review::{Proposal, verify};
    use crate::Core::{
        catalogue::{CATALOGUE_FOLDER, CatalogUpdate, Catalogue},
        imdb_data::{SearchScope, search_in},
        omdb::OmdbClient,
        test_server::serve,
        tmdb::TmdbClient,
        tvdb::TvdbClient,
    };
    use std::io::Write;

    let dir = scratch_dir("approved-television");
    let root = dir.join("Library");
    let missing = "Ashfall Compass.S01E01.mkv";
    let rated = "Ashfall Compass.S01E02.mkv";
    let renamed = "Unrelated Film (2020).mkv";
    let original = touch(&root, missing, 89);
    touch(&root, rated, 94);
    let mut catalog = AxonDirectoryCatalog {
        library_root: root.to_str().unwrap().to_owned(),
        root_identity: media_identity::root_id(&root).unwrap(),
        ..Default::default()
    };
    let first = scan_directory(request(&root, ScanSnapshot::new()), |_| {});
    merge::apply_scan_result(&mut catalog, &first);
    for row in catalog.entries.values_mut() {
        row.set_shelf_genre("Mystery".into());
    }
    catalog.entries.get_mut(missing).unwrap().set_watched(true);
    let catalogue_folder = dir.join(CATALOGUE_FOLDER);
    let catalogue = Catalogue::open(&catalogue_folder).unwrap();
    catalogue
        .save(&CatalogUpdate::full(catalog.clone()))
        .unwrap();

    for (name, text) in [
        (
            "title.basics.tsv.gz",
            "tconst\ttitleType\tprimaryTitle\toriginalTitle\tisAdult\tstartYear\tendYear\truntimeMinutes\tgenres\n\
             tt9800067000\ttvSeries\tAshfall Compass\tAshfall Compass\t0\t2017\t\\N\t44\tDrama\n\
             tt9800067001\ttvEpisode\tFirst Rain\tFirst Rain\t0\t2017\t\\N\t44\tDrama\n\
             tt9800067002\ttvEpisode\tSunset\tSunset\t0\t2017\t\\N\t44\tDrama\n",
        ),
        (
            "title.episode.tsv.gz",
            "tconst\tparentTconst\tseasonNumber\tepisodeNumber\n\
             tt9800067001\ttt9800067000\t1\t1\ntt9800067002\ttt9800067000\t1\t2\n",
        ),
        (
            "title.ratings.tsv.gz",
            "tconst\taverageRating\tnumVotes\ntt9800067000\t8.4\t100\ntt9800067002\t7.5\t30\n",
        ),
    ] {
        let mut gzip = flate2::write::GzEncoder::new(
            fs::File::create(dir.join(name)).unwrap(),
            flate2::Compression::fast(),
        );
        gzip.write_all(text.as_bytes()).unwrap();
        gzip.finish().unwrap();
    }
    let now = first.started_unix_secs + 1;
    let cancel = AtomicBool::new(false);
    let result = search_in(&catalog, SearchScope::Unmatched, now, &cancel, &dir).unwrap();
    let proposals = result
        .television
        .into_iter()
        .map(Proposal::Television)
        .collect();
    let checked = verify(&root, &catalog.root_identity, proposals, &cancel).unwrap();
    assert_eq!(checked.len(), 2);
    let approved: BTreeMap<_, _> = checked
        .iter()
        .map(|item| {
            let row = item.accepted(&catalog, now).unwrap();
            assert!(row.is_manual_match());
            assert_eq!(row.series_imdb_rating(), "8.4");
            assert_eq!(row.shelf_genre(), "Mystery");
            (row.raw_filename().to_owned(), row)
        })
        .collect();
    assert!(approved[missing].details().imdb_rating.is_empty());
    assert!(approved[missing].is_watched());
    assert_eq!(approved[rated].details().imdb_rating, "7.5");
    catalogue
        .save(&CatalogUpdate {
            library_root: catalog.library_root,
            root_identity: catalog.root_identity,
            entries: Arc::new(approved.clone()),
            amendments: None,
            complete: false,
        })
        .unwrap();
    drop(catalogue);

    let catalogue = Catalogue::open(&catalogue_folder).unwrap();
    let mut loaded = catalogue.load(&root).unwrap().catalog;
    assert_eq!(loaded.entries, approved);
    let new_path = root.join(renamed);
    fs::rename(original, &new_path).unwrap();
    assert!(!parse_video_path(&new_path, Some(&root)).is_episode());
    let (base, seen) = serve(vec![(
        "GET", "i=tt9800067001", 200,
        r#"{"Response":"True","Title":"First Rain","Type":"episode","imdbID":"tt9800067001","seriesID":"tt9800067000","imdbRating":"7.9"}"#.into(),
    )]);
    let lookup = || {
        Lookup::with_clients(
            OmdbClient::with_endpoint("key".into(), None, format!("{base}/"), true),
            TvdbClient::with_endpoint(TvdbCredentials::default(), None, format!("{base}/v4"), true),
            TmdbClient::with_endpoint(TmdbToken::default(), None, format!("{base}/3"), true),
        )
    };
    let mut req = request(&root, snapshot_of(&loaded));
    req.now = now + 1;
    let scan = scan_with(req, lookup(), |_| {});
    assert_eq!(seen.lock().unwrap().len(), 1);
    assert_eq!(scan.ratings.len(), 1);
    assert_eq!(scan.ratings[0].key, renamed);
    assert_eq!(scan.ratings[0].queried_id.as_deref(), Some("tt9800067001"));
    assert!(review_still_valid(&scan, &[missing.into()], &cancel));

    // A score filled in after the scan started must still win on a move.
    let mut edited = loaded.clone();
    edited
        .entries
        .get_mut(missing)
        .unwrap()
        .set_title_imdb_rating("8.0");
    merge::apply_scan_result(&mut edited, &scan);
    assert_eq!(edited.entries[renamed].details().imdb_rating, "8.0");

    assert_eq!(merge::apply_scan_result(&mut loaded, &scan).moved, 1);
    let mut expected = approved[missing].clone();
    expected.set_file_path(new_path.display().to_string());
    expected.set_raw_filename(renamed.into());
    expected.set_imdb_rating("7.9".into(), now + 1);
    assert_eq!(loaded.entries[renamed], expected);
    assert_eq!(loaded.entries[rated], approved[rated]);
    catalogue
        .save(&CatalogUpdate::full(loaded.clone()))
        .unwrap();
    drop(catalogue);

    let mut reopened = Catalogue::open(&catalogue_folder)
        .unwrap()
        .load(&root)
        .unwrap()
        .catalog;
    assert_eq!(reopened.entries, loaded.entries);
    let again = scan_with(request(&root, snapshot_of(&reopened)), lookup(), |_| {});
    assert!(!merge::apply_scan_result(&mut reopened, &again).changed());
    assert_eq!(seen.lock().unwrap().len(), 1);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn an_imported_pin_without_a_lookup_date_can_be_rated_by_native_identity() {
    let mut row = sweetpea_episode(Path::new("unknown.mkv"), 2, "", 0);
    row.set_manual_match(true);
    assert!(episode_to_rate(&row).is_none());
    if let AxonCatalogRecord::TvSeriesEpisode {
        series_tmdb_id,
        episode_tmdb_id,
        episode_name,
        ..
    } = &mut row
    {
        *episode_name = "The Crossing".into();
        *series_tmdb_id = "240".into();
        *episode_tmdb_id = "0".into();
    }
    assert!(episode_to_rate(&row).is_none());
    if let AxonCatalogRecord::TvSeriesEpisode {
        episode_tmdb_id, ..
    } = &mut row
    {
        *episode_tmdb_id = "545".into();
    }
    let asked = episode_to_rate(&row).unwrap();
    assert_eq!(asked.expected_title.as_deref(), Some("The Crossing"));
    assert!(asked.expected_id.is_none());
}

#[test]
fn a_native_refresh_without_external_ids_keeps_the_episode_rating_after_reopening() {
    use crate::Core::{
        catalogue::{CATALOGUE_FOLDER, CatalogUpdate, Catalogue},
        omdb::OmdbClient,
        test_server::serve,
        tmdb::TmdbClient,
        tvdb::TvdbClient,
    };
    let dir = scratch_dir("empty-native-id");
    let root = dir.join("Library");
    let key = "Harbour.S01E01.mkv";
    let path = touch(&root, key, 48);
    // An offline rename left the title due for a fresh provider check.
    let mut row = sweetpea_episode(&path, 1, "7.6", 0);
    if let AxonCatalogRecord::TvSeriesEpisode {
        series_tvdb_id,
        episode_tvdb_id,
        ..
    } = &mut row
    {
        *series_tvdb_id = "42".into();
        *episode_tvdb_id = "15".into();
    }
    assert!(row.set_episode_imdb_id("tt1000002"));
    row.set_imdb_rated_unix_secs(80);
    row.set_imdb_listed_unix_secs(70);
    row.set_series_imdb_rating("8.4");
    row.set_shelf_genre("Mystery".into());
    let mut catalog = AxonDirectoryCatalog {
        library_root: root.to_string_lossy().into_owned(),
        root_identity: media_identity::root_id(&root).unwrap(),
        entries: BTreeMap::from([(key.to_owned(), row)]),
        ..Default::default()
    };
    let (base, requests) = serve(vec![
        ("POST", "/v4/login", 200, r#"{"status":"success","data":{"token":"local"}}"#.into()),
        ("GET", "/v4/search", 200, r#"{"status":"success","data":[{"tvdb_id":"42","name":"Harbour","year":"2024","translations":{"eng":"Harbour"}}]}"#.into()),
        ("GET", "/v4/series/42/extended", 200, r#"{"status":"success","data":{"id":42,"name":"Harbour","firstAired":"2024-01-01","remoteIds":[{"sourceName":"IMDb","id":"tt1000001"}]}}"#.into()),
        ("GET", "/v4/series/42/episodes/official/eng", 200, r#"{"status":"success","data":{"episodes":[{"id":15,"seasonNumber":1,"number":1,"name":"The Pier"}]},"links":{"next":null}}"#.into()),
        ("GET", "/v4/episodes/15/extended", 200, r#"{"status":"success","data":{"id":15,"seriesId":42,"remoteIds":[]}}"#.into()),
    ]);
    let scan = |catalog: &AxonDirectoryCatalog| {
        let mut req = request(&root, snapshot_of(catalog));
        req.tvdb = TvdbCredentials::new("test", "");
        let lookup = Lookup::with_clients(
            OmdbClient::with_endpoint(String::new(), None, format!("{base}/"), true),
            TvdbClient::with_endpoint(req.tvdb.clone(), None, format!("{base}/v4"), true),
            TmdbClient::with_endpoint(TmdbToken::default(), None, format!("{base}/3"), true),
        );
        scan_with(req, lookup, |_| {})
    };
    let result = scan(&catalog);
    assert_eq!(requests.lock().unwrap().len(), 5);
    let incoming = &result.resolved[0].1;
    assert!(incoming.title_imdb_id().is_empty());
    assert_eq!(incoming.imdb_listed_unix_secs(), result.started_unix_secs);
    merge::apply_scan_result(&mut catalog, &result);
    let catalogue_folder = dir.join(CATALOGUE_FOLDER);
    Catalogue::open(&catalogue_folder)
        .unwrap()
        .save(&CatalogUpdate::full(catalog))
        .unwrap();
    let reopened = Catalogue::open(&catalogue_folder)
        .unwrap()
        .load(&root)
        .unwrap()
        .catalog;
    let saved = &reopened.entries[key];
    assert_eq!(saved.title_imdb_id(), "tt1000002");
    assert_eq!(saved.details().imdb_rating, "7.6");
    assert_eq!(saved.series_imdb_rating(), "8.4");
    assert_eq!(saved.imdb_rated_unix_secs(), 80);
    assert_eq!(saved.imdb_listed_unix_secs(), result.started_unix_secs);
    assert!(saved.is_watched());
    assert_eq!(saved.shelf_genre(), "Mystery");
    assert!(
        matches!(saved, AxonCatalogRecord::TvSeriesEpisode { episode_name, .. } if episode_name == "The Pier")
    );
    assert_eq!(scan(&reopened).cached_count, 1);
    assert_eq!(requests.lock().unwrap().len(), 5);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_moved_native_match_can_acquire_its_own_id_and_rating_in_one_scan() {
    use crate::Core::{omdb::OmdbClient, test_server::serve, tmdb::TmdbClient, tvdb::TvdbClient};

    let root = scratch_dir("moved-native");
    let old = "Library/Story.S01E01.mkv";
    let new = "Different Title (2001).mkv";
    let path = touch(&root, old, 72);
    let mut row = sweetpea_episode(&path, 1, "", 0);
    if let AxonCatalogRecord::TvSeriesEpisode {
        series_tvdb_id,
        episode_tvdb_id,
        ..
    } = &mut row
    {
        *series_tvdb_id = "42".into();
        *episode_tvdb_id = "15".into();
    }
    row.set_manual_match(true);
    row.set_series_imdb_rating("8.1");
    row.set_shelf_genre("Mystery".into());
    row.set_added_unix_secs(99);
    let mut catalog = AxonDirectoryCatalog::default();
    catalog.entries.insert(old.into(), row);
    fs::rename(path, root.join(new)).unwrap();

    let (base, log) = serve(vec![
        ("POST", "/v4/login", 200, r#"{"status":"success","data":{"token":"local"}}"#.into()),
        ("GET", "/v4/episodes/15/extended", 200,
            r#"{"status":"success","data":{"id":15,"seriesId":42,"remoteIds":[{"sourceName":"IMDb","id":"tt1000002"}]}}"#.into()),
        ("GET", "i=tt1000002", 200,
            r#"{"Response":"True","Title":"Pilot","Type":"episode","imdbID":"tt1000002","seriesID":"tt1000001","imdbRating":"7.6"}"#.into()),
    ]);
    let lookup = || {
        Lookup::with_clients(
            OmdbClient::with_endpoint("key".into(), None, format!("{base}/"), true),
            TvdbClient::with_endpoint(
                TvdbCredentials::new("test", ""),
                None,
                format!("{base}/v4"),
                true,
            ),
            TmdbClient::with_endpoint(TmdbToken::default(), None, format!("{base}/3"), true),
        )
    };
    let scan = scan_with(request(&root, snapshot_of(&catalog)), lookup(), |_| {});
    assert_eq!(log.lock().unwrap().len(), 3);
    assert_eq!(scan.episode_ids.len(), 1);
    assert_eq!(scan.ratings.len(), 1);
    assert_eq!(scan.ratings[0].queried_id.as_deref(), Some("tt1000002"));
    assert!(review_still_valid(
        &scan,
        &[old.into()],
        &AtomicBool::new(false)
    ));

    // A different native choice made during review takes priority.
    let mut edited = catalog.clone();
    if let AxonCatalogRecord::TvSeriesEpisode {
        episode_tvdb_id, ..
    } = edited.entries.get_mut(old).unwrap()
    {
        *episode_tvdb_id = "16".into();
    }
    merge::apply_scan_result(&mut edited, &scan);
    assert!(edited.entries[new].title_imdb_id().is_empty());
    assert!(edited.entries[new].details().imdb_rating.is_empty());

    assert_eq!(merge::apply_scan_result(&mut catalog, &scan).moved, 1);
    let moved = &catalog.entries[new];
    assert_eq!(moved.title_imdb_id(), "tt1000002");
    assert_eq!(moved.details().imdb_rating, "7.6");
    assert_eq!(moved.series_imdb_rating(), "8.1");
    assert!(moved.is_manual_match() && moved.is_watched());
    assert_eq!(moved.shelf_genre(), "Mystery");
    assert_eq!(moved.added_unix_secs(), 99);
    let again = scan_with(request(&root, snapshot_of(&catalog)), lookup(), |_| {});
    assert!(!merge::apply_scan_result(&mut catalog, &again).changed());
    assert_eq!(log.lock().unwrap().len(), 3);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_native_move_without_an_imdb_id_does_not_guess_by_number() {
    use crate::Core::{omdb::OmdbClient, test_server::serve, tmdb::TmdbClient, tvdb::TvdbClient};

    let root = scratch_dir("native-move-without-imdb");
    let old = "Library/Series.S01E01.mkv";
    let new = "Another show.S02E05.mkv";
    let path = touch(&root, old, 61);
    let mut row = sweetpea_episode(&path, 1, "", 37);
    row.set_manual_match(true);
    if let AxonCatalogRecord::TvSeriesEpisode {
        episode_tvdb_id, ..
    } = &mut row
    {
        *episode_tvdb_id = "19".into();
    }
    let mut catalog = AxonDirectoryCatalog::default();
    catalog.entries.insert(old.into(), row);
    fs::rename(path, root.join(new)).unwrap();
    let (base, log) = serve(vec![
        (
            "POST",
            "/v4/login",
            200,
            r#"{"status":"success","data":{"token":"local"}}"#.into(),
        ),
        (
            "GET",
            "/v4/episodes/19/extended",
            200,
            r#"{"status":"success","data":{"id":19,"seriesId":42,"remoteIds":[]}}"#.into(),
        ),
    ]);
    let lookup = Lookup::with_clients(
        OmdbClient::with_endpoint("key".into(), None, format!("{base}/"), true),
        TvdbClient::with_endpoint(
            TvdbCredentials::new("test", ""),
            None,
            format!("{base}/v4"),
            true,
        ),
        TmdbClient::with_endpoint(TmdbToken::default(), None, format!("{base}/3"), true),
    );
    let scan = scan_with(request(&root, snapshot_of(&catalog)), lookup, |_| {});
    assert_eq!(log.lock().unwrap().len(), 2);
    assert_eq!(scan.episode_ids.len(), 1);
    assert!(scan.ratings.is_empty() && scan.resolved.is_empty());
    merge::apply_scan_result(&mut catalog, &scan);
    let moved = &catalog.entries[new];
    assert_eq!(moved.episode_numbers(), Some((Some(1), 1)));
    assert_eq!(moved.imdb_listed_unix_secs(), scan.started_unix_secs);
    assert!(moved.title_imdb_id().is_empty() && moved.details().imdb_rating.is_empty());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn replacing_a_file_preserves_a_manual_choice_but_invalidates_a_negative_lookup() {
    let dir = scratch_dir("same-stamp-pinned");
    let pinned = touch(&dir, "Pinned.mkv", 50);
    let negative = touch(&dir, "Unmatched.mkv", 51);
    let mut catalog = AxonDirectoryCatalog::default();
    let initial = scan_directory(request(&dir, ScanSnapshot::new()), |_| {});
    merge::apply_scan_result(&mut catalog, &initial);
    for (key, row) in &mut catalog.entries {
        if let AxonCatalogRecord::Movie {
            last_lookup_unix_secs,
            tmdb_id,
            manual_match,
            ..
        } = row
        {
            *last_lookup_unix_secs = 1_799_999_999;
            if key == "Pinned.mkv" {
                *tmdb_id = "501".into();
                *manual_match = true;
            }
        }
    }
    replace_with_same_stamp(&pinned);
    replace_with_same_stamp(&negative);
    let scan = scan_directory(request(&dir, snapshot_of(&catalog)), |_| {});
    assert!(scan.deferred_replacements.is_empty());
    merge::apply_scan_result(&mut catalog, &scan);
    let kept = &catalog.entries["Pinned.mkv"];
    assert!(kept.is_manual_match() && kept.has_match());
    assert_eq!(kept.last_lookup_unix_secs(), 1_799_999_999);
    assert_eq!(*kept.fingerprint(), compute_fingerprint(&pinned).unwrap());
    let retry = &catalog.entries["Unmatched.mkv"];
    assert_eq!(retry.last_lookup_unix_secs(), 0);
    assert_eq!(
        *retry.fingerprint(),
        compute_fingerprint(&negative).unwrap()
    );
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn equal_stamps_alone_do_not_move_a_match_to_a_different_file_on_the_same_volume() {
    let dir = scratch_dir("same-stamp-different-file");
    let original = touch(&dir, "Source.mkv", 21);
    let mut catalog = AxonDirectoryCatalog::default();
    let initial = scan_directory(request(&dir, ScanSnapshot::new()), |_| {});
    merge::apply_scan_result(&mut catalog, &initial);
    let source = catalog.entries.get_mut("Source.mkv").unwrap();
    source.set_manual_match(true);
    source.set_watched(true);
    replace_with_same_stamp(&original);
    fs::rename(original, dir.join("Destination.mkv")).unwrap();
    let scan = scan_directory(request(&dir, snapshot_of(&catalog)), |_| {});
    assert!(scan.moved.is_empty() && scan.renamed_from.is_empty());
    assert!(review_still_valid(
        &scan,
        &["Source.mkv".into()],
        &AtomicBool::new(false)
    ));
    merge::apply_scan_result(&mut catalog, &scan);
    let added = &catalog.entries["Destination.mkv"];
    assert!(!added.is_manual_match() && !added.is_watched());
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_temporarily_missing_file_id_cannot_establish_an_unchanged_match() {
    let fp = FileFingerprint {
        size_bytes: 23,
        modified_unix_secs: 19,
        ..Default::default()
    };
    let known = fp.with_object(Some([4, 3]));
    assert!(!cached_file(known, fp));
    assert!(!cached_file(known, fp.with_object(Some([4, 6]))));
    assert!(cached_file(known, known));
    assert!(cached_file(fp, known));
    assert!(cached_file(fp, fp));
}

#[test]
fn a_cached_local_record_is_not_refreshed_after_the_file_is_replaced() {
    let root = scratch_dir("cached-swap");
    let movie = touch(&root, "Movie.mkv", 21);
    let mut library = AxonDirectoryCatalog::default();
    let first = scan_directory(request(&root, ScanSnapshot::new()), |_| {});
    merge::apply_scan_result(&mut library, &first);
    let result = scan_directory(request(&root, snapshot_of(&library)), |progress| {
        if progress.total > 0 {
            replace_with_same_stamp(&movie);
        }
    });
    assert!(result.walk_incomplete);
    assert!(result.resolved.is_empty() && result.refreshed.is_empty());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn replacing_a_moved_file_without_changing_the_timestamp_invalidates_review() {
    let root = scratch_dir("review-swap");
    let movie = touch(&root, "Movie.mkv", 21);
    let mut library = AxonDirectoryCatalog::default();
    let first = scan_directory(request(&root, ScanSnapshot::new()), |_| {});
    merge::apply_scan_result(&mut library, &first);
    fs::create_dir(root.join("New")).unwrap();
    let moved = root.join("New/Movie.mkv");
    fs::rename(movie, &moved).unwrap();
    let result = scan_directory(request(&root, snapshot_of(&library)), |_| {});
    assert_eq!(result.moved.len(), 1);
    let missing = ["Movie.mkv".to_owned()];
    let cancel = AtomicBool::new(false);
    assert!(review_still_valid(&result, &missing, &cancel));
    replace_with_same_stamp(&moved);
    assert!(!review_still_valid(&result, &missing, &cancel));
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_new_alias_of_a_surviving_file_cannot_inherit_another_movies_edits() {
    let root = scratch_dir("alias");
    let removed = touch(&root, "Original.mkv", 21);
    let survivor = touch(&root, "Survivor.mkv", 21);
    let stamp = fs::metadata(&removed).unwrap().modified().unwrap();
    fs::File::options()
        .write(true)
        .open(&survivor)
        .unwrap()
        .set_modified(stamp)
        .unwrap();
    let mut library = AxonDirectoryCatalog::default();
    let first = scan_directory(request(&root, ScanSnapshot::new()), |_| {});
    merge::apply_scan_result(&mut library, &first);
    library
        .entries
        .get_mut("Original.mkv")
        .unwrap()
        .set_manual_match(true);
    fs::remove_file(removed).unwrap();
    fs::hard_link(survivor, root.join("Alias.mkv")).unwrap();
    let result = scan_directory(request(&root, snapshot_of(&library)), |_| {});
    assert!(result.moved.is_empty() && result.renamed_from.is_empty());
    assert!(result.resolved.iter().any(|(key, _)| key == "Alias.mkv"));
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_replacement_and_its_new_hard_link_are_not_a_unique_move() {
    let root = scratch_dir("replaced-alias");
    let original = touch(&root, "Original.mkv", 21);
    let occupied = touch(&root, "Occupied.mkv", 37);
    let mut library = AxonDirectoryCatalog::default();
    let first = scan_directory(request(&root, ScanSnapshot::new()), |_| {});
    merge::apply_scan_result(&mut library, &first);
    let old = library.entries.get_mut("Original.mkv").unwrap();
    old.set_manual_match(true);
    old.set_watched(true);

    // Both names now identify Original. Occupied's old size differs,
    // so its old stamp alone cannot reveal the ambiguity.
    fs::rename(&occupied, root.join("Occupied.previous")).unwrap();
    fs::rename(original, &occupied).unwrap();
    fs::hard_link(&occupied, root.join("Alias.mkv")).unwrap();
    let scan = scan_directory(request(&root, snapshot_of(&library)), |_| {});
    assert!(scan.moved.is_empty() && scan.renamed_from.is_empty());
    assert!(review_still_valid(
        &scan,
        &["Original.mkv".into()],
        &AtomicBool::new(false)
    ));
    let summary = merge::apply_scan_result(&mut library, &scan);
    assert_eq!((summary.added, summary.pruned), (1, 1));
    let alias = &library.entries["Alias.mkv"];
    assert!(!alias.is_manual_match() && !alias.is_watched());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_reused_path_keeps_its_previous_id_out_of_unrelated_stamp_matches() {
    let root = scratch_dir("reused-path");
    let missing = touch(&root, "Missing.mkv", 21);
    let occupied = touch(&root, "Occupied.mkv", 21);
    let stamp = fs::metadata(&missing).unwrap().modified().unwrap();
    fs::File::options()
        .write(true)
        .open(&occupied)
        .unwrap()
        .set_modified(stamp)
        .unwrap();
    let mut library = AxonDirectoryCatalog::default();
    let first = scan_directory(request(&root, ScanSnapshot::new()), |_| {});
    merge::apply_scan_result(&mut library, &first);
    let old = library.entries.get_mut("Missing.mkv").unwrap();
    // This drive previously supplied a stamp without a file number.
    old.set_fingerprint(old.fingerprint().content_stamp());
    old.set_watched(true);

    fs::rename(missing, root.join("Missing.previous")).unwrap();
    fs::rename(occupied, root.join("Moved.mkv")).unwrap();
    touch(&root, "Occupied.mkv", 37);
    let scan = scan_directory(request(&root, snapshot_of(&library)), |_| {});
    assert!(scan.moved.is_empty() && scan.renamed_from.is_empty());
    assert!(review_still_valid(
        &scan,
        &["Missing.mkv".into()],
        &AtomicBool::new(false)
    ));
    merge::apply_scan_result(&mut library, &scan);
    assert!(!library.entries["Moved.mkv"].is_watched());
    fs::remove_dir_all(root).unwrap();
}

#[cfg(unix)]
#[test]
fn moving_a_parent_outside_the_root_and_linking_it_back_invalidates_the_scan() {
    let dir = scratch_dir("linked-parent");
    let root = dir.join("Library");
    touch(&root, "Movies/Film.mkv", 16);
    let movies = root.join("Movies");
    let outside = dir.join("Moved");
    let result = scan_directory(request(&root, ScanSnapshot::new()), |progress| {
        if progress.total > 0 {
            fs::rename(&movies, &outside).unwrap();
            std::os::unix::fs::symlink(&outside, &movies).unwrap();
        }
    });
    assert!(result.walk_incomplete && result.resolved.is_empty());
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn walks_videos_and_skips_extras_hidden_and_trash() {
    let dir = scratch_dir("walk");
    touch(&dir, "The.Matrix.1999.mkv", 10);
    touch(&dir, "Chernobyl/Season 01/01 - 1.23.45.mkv", 11);
    touch(&dir, "The.Matrix.1999-sample.mkv", 3);
    touch(&dir, "Movie (2010)/Featurettes/Making Of.mkv", 4);
    touch(&dir, ".Trash-1000/files/Deleted.Movie.mkv", 5);
    touch(&dir, "$RECYCLE.BIN/S-1-5/$R123.mkv", 6);
    touch(&dir, "notes.txt", 7);

    let result = scan_directory(request(&dir, ScanSnapshot::new()), |_| {});
    let keys: Vec<&str> = result.seen_keys.iter().map(String::as_str).collect();
    assert_eq!(
        keys,
        vec![
            "Chernobyl/Season 01/01 - 1.23.45.mkv",
            "The.Matrix.1999.mkv"
        ]
    );
    assert_eq!(result.resolved.len(), 2);
    assert!(!result.walk_incomplete && !result.cancelled);
    let chernobyl = &result
        .resolved
        .iter()
        .find(|(k, _)| k.starts_with("Chernobyl"))
        .unwrap()
        .1;
    assert!(matches!(
        chernobyl,
        AxonCatalogRecord::TvSeriesEpisode {
            season_number: Some(1),
            episode_number: 1,
            ..
        }
    ));
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn names_read_from_the_file_alone_are_read_again_without_a_key() {
    // Previously identified as a movie named "1. Crossroads - Northern Lanterns";
    // the file is unchanged and there is no key, so nothing is looked up, but the name is
    // read again: it is the show's first episode, with no season.
    let dir = scratch_dir("reread");
    let rel = "Lanterns/1. Crossroads - Northern Lanterns (1988) Episode 1 [1080p].mkv";
    let path = touch(&dir, rel, 12);
    let fingerprint = compute_fingerprint(&path).unwrap();
    let old = AxonCatalogRecord::Movie {
        title: "1. Crossroads - Northern Lanterns".into(),
        year: "1988".into(),
        imdb_id: String::new(),
        imdb_url: String::new(),
        raw_filename: file_name_of(&path),
        file_path: path.display().to_string(),
        watched: true,
        fingerprint,
        details: Default::default(),
        manual_match: false,
        last_lookup_unix_secs: 0,
        shelf_genre: String::new(),
        tmdb_id: String::new(),
        omdb_pending: false,
        imdb_rated_unix_secs: 0,
        collection: String::new(),
        collection_tmdb_id: String::new(),
        collection_checked_unix_secs: 0,
        scores_checked_unix_secs: 0,
        added_unix_secs: 0,
    };
    let mut catalog = AxonDirectoryCatalog::default();
    catalog.entries.insert(rel.to_string(), old);
    // A file Fix Match chose by hand is never read again.
    let manual_rel = "Lanterns/2. Driftwood - Northern Lanterns (1988) Episode 2 [1080p].mkv";
    let manual_path = touch(&dir, manual_rel, 13);
    let mut manual = unmatched_record(
        &parse_video_path(&manual_path, Some(&dir)),
        FileFacts {
            raw_filename: file_name_of(&manual_path),
            file_path: manual_path.display().to_string(),
            fingerprint: compute_fingerprint(&manual_path).unwrap(),
        },
        0,
    );
    manual.set_manual_match(true);
    catalog
        .entries
        .insert(manual_rel.to_string(), manual.clone());

    let result = scan_directory(request(&dir, snapshot_of(&catalog)), |_| {});
    assert_eq!(result.fetched_count, 0);
    assert_eq!(result.resolved.len(), 1, "only the filename-only record");
    let summary = merge::apply_scan_result(&mut catalog, &result);
    assert_eq!(summary.updated, 1);
    match &catalog.entries[rel] {
        AxonCatalogRecord::TvSeriesEpisode {
            show_name,
            year_display,
            episode_name,
            season_number,
            episode_number,
            watched,
            ..
        } => {
            assert_eq!(show_name, "Northern Lanterns");
            assert_eq!(year_display, "1988");
            assert_eq!(episode_name, "Crossroads");
            assert_eq!(*season_number, None);
            assert_eq!(*episode_number, 1);
            assert!(*watched, "the watched flag is kept");
        }
        other => panic!("expected an episode, got {other:?}"),
    }
    assert_eq!(catalog.entries[manual_rel], manual);

    // Read again with nothing new to learn, nothing changes.
    let again = scan_directory(request(&dir, snapshot_of(&catalog)), |_| {});
    assert!(!merge::apply_scan_result(&mut catalog, &again).changed());
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn which_known_files_are_looked_up_again() {
    let now = 10 * UNMATCHED_RETRY_SECS;
    let entry = |has_match: bool, last: u64, manual: bool, omdb_pending: bool| SnapshotEntry {
        fingerprint: FileFingerprint::default(),
        file_path: String::new(),
        raw_filename: String::new(),
        has_match,
        manual,
        last_lookup_unix_secs: last,
        omdb_pending,
        is_episode: false,
        episode_to_rate: None,
        absolute_page: None,
        native_episode: None,
        misread: false,
        added_unix_secs: 0,
    };
    let both = Asking {
        now,
        any_key: true,
        omdb_key: true,
        omdb_since: None,
        tvdb_since: None,
        tmdb_since: None,
    };
    let matched = entry(true, now - 1, false, false);
    // Unchanged and matched: left alone; changed: looked up.
    assert!(!looked_up_again(&matched, true, both));
    assert!(looked_up_again(&matched, false, both));
    // Unmatched: once its retry window has passed, or when it was never answered.
    assert!(!looked_up_again(
        &entry(false, now - 1, false, false),
        true,
        both
    ));
    assert!(looked_up_again(
        &entry(false, now - UNMATCHED_RETRY_SECS, false, false),
        true,
        both
    ));
    assert!(looked_up_again(&entry(false, 0, false, false), true, both));
    // Relative retry times work even with a clock set far in the past.
    let earlier = Asking { now: 3600, ..both };
    assert!(!looked_up_again(
        &entry(false, 3599, false, false),
        true,
        earlier
    ));
    assert!(!looked_up_again(&entry(true, 1, false, false), true, both));
    assert!(looked_up_again(
        &entry(false, now + 1, false, false),
        true,
        both
    ));
    // TVDb's match still waiting for IMDb's data: on the next scan with an OMDb key.
    let waiting = entry(true, now - 1, false, true);
    assert!(looked_up_again(&waiting, true, both));
    let tvdb_only = Asking {
        omdb_key: false,
        ..both
    };
    assert!(!looked_up_again(&waiting, true, tvdb_only));
    // An unmatched episode last looked up before a TVDb key was added: TVDb was never
    // asked. Not a movie, not an episode asked since, and not once the key is gone.
    let with_tvdb = Asking {
        tvdb_since: Some(now - 5),
        ..both
    };
    let unasked = SnapshotEntry {
        is_episode: true,
        ..entry(false, now - 10, false, false)
    };
    assert!(looked_up_again(&unasked, true, with_tvdb));
    assert!(!looked_up_again(&unasked, true, both));
    assert!(!looked_up_again(
        &entry(false, now - 10, false, false),
        true,
        with_tvdb
    ));
    let asked = SnapshotEntry {
        is_episode: true,
        ..entry(false, now - 1, false, false)
    };
    assert!(!looked_up_again(&asked, true, with_tvdb));
    // Any unmatched video last looked up before a TMDB token was added, movies included:
    // TMDB was never asked. Not one asked since, and not a matched one.
    let with_tmdb = Asking {
        tmdb_since: Some(now - 5),
        ..both
    };
    assert!(looked_up_again(
        &entry(false, now - 10, false, false),
        true,
        with_tmdb
    ));
    assert!(looked_up_again(&unasked, true, with_tmdb));
    assert!(!looked_up_again(&asked, true, with_tmdb));
    assert!(!looked_up_again(
        &entry(true, now - 10, false, false),
        true,
        with_tmdb
    ));
    // Any unmatched video last looked up before an OMDb key was added (by TVDb or TMDB
    // alone), movies and episodes alike: OMDb was never asked. Not one asked since, not a
    // matched one, and not once the key is gone.
    let with_omdb = Asking {
        omdb_since: Some(now - 5),
        ..both
    };
    assert!(looked_up_again(
        &entry(false, now - 10, false, false),
        true,
        with_omdb
    ));
    assert!(looked_up_again(&unasked, true, with_omdb));
    assert!(!looked_up_again(&asked, true, with_omdb));
    assert!(!looked_up_again(
        &entry(true, now - 10, false, false),
        true,
        with_omdb
    ));
    assert!(!looked_up_again(
        &entry(false, now - 10, false, false),
        true,
        both
    ));
    // Never a manual match, and never without any key.
    assert!(!looked_up_again(
        &entry(true, now - 1, true, true),
        false,
        both
    ));
    let keyless = Asking {
        any_key: false,
        omdb_key: false,
        ..both
    };
    assert!(!looked_up_again(
        &entry(false, 0, false, false),
        false,
        keyless
    ));
}

/// Sweetpea's episode `number` of season 1, catalogued with `rating` and last looked up at
/// `last`, for the file at `path`.
pub(crate) fn sweetpea_episode(
    path: &Path,
    number: u32,
    rating: &str,
    last: u64,
) -> AxonCatalogRecord {
    AxonCatalogRecord::TvSeriesEpisode {
        show_name: "Sweetpea".into(),
        year_display: "2024 - Present".into(),
        series_imdb_id: "tt1000001".into(),
        series_imdb_url: "https://www.imdb.com/title/tt1000001/".into(),
        episode_name: format!("Episode #1.{number}"),
        season_number: Some(1),
        episode_number: number,
        episode_imdb_id: String::new(),
        episode_imdb_url: String::new(),
        raw_filename: file_name_of(path),
        file_path: path.display().to_string(),
        watched: number == 1,
        fingerprint: compute_fingerprint(path).unwrap_or_default(),
        details: ExtendedDetails {
            imdb_rating: rating.into(),
            genre: "Crime, Drama, Thriller".into(),
            ..ExtendedDetails::default()
        },
        manual_match: false,
        last_lookup_unix_secs: last,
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

#[test]
fn which_episodes_have_their_own_rating_asked_for() {
    let path = Path::new("/nowhere/Sweetpea.S01E01.mkv");
    let before = 0;
    // Only a pinned, unverified score can be checked independently.
    let mut episode = sweetpea_episode(path, 1, "7.2", before);
    let asked = Some(EpisodeToRate {
        series_imdb_id: "tt1000001".into(),
        season: Some(1),
        episode: 1,
        expected_title: None,
        title_source: None,
        expected_id: None,
        previous_rating: "7.2".into(),
    });
    assert_eq!(episode_to_rate(&episode), None);
    episode.set_manual_match(true);
    assert_eq!(episode_to_rate(&episode), asked);
    let mut rated = episode.clone();
    rated.set_imdb_rating("7.8".into(), 1);
    assert_eq!(episode_to_rate(&rated), None);
    let mut from_imdb = episode.clone();
    from_imdb.set_imdb_rated_unix_secs(1);
    assert_eq!(episode_to_rate(&from_imdb), None);
    let mut blank = sweetpea_episode(path, 1, "", before);
    blank.set_manual_match(true);
    assert_eq!(episode_to_rate(&blank), None);
    let mut no_series_id = episode;
    if let AxonCatalogRecord::TvSeriesEpisode {
        series_imdb_id,
        series_imdb_url,
        ..
    } = &mut no_series_id
    {
        series_imdb_id.clear();
        series_imdb_url.clear();
    }
    assert_eq!(episode_to_rate(&no_series_id), None);
    // Never a movie.
    let movie = AxonCatalogRecord::Movie {
        title: "Arrival".into(),
        year: "2016".into(),
        imdb_id: "tt2543164".into(),
        imdb_url: String::new(),
        raw_filename: String::new(),
        file_path: String::new(),
        watched: false,
        fingerprint: FileFingerprint::default(),
        details: ExtendedDetails {
            imdb_rating: "7.9".into(),
            ..ExtendedDetails::default()
        },
        manual_match: false,
        last_lookup_unix_secs: before,
        shelf_genre: String::new(),
        tmdb_id: String::new(),
        omdb_pending: false,
        imdb_rated_unix_secs: 0,
        collection: String::new(),
        collection_tmdb_id: String::new(),
        collection_checked_unix_secs: 0,
        scores_checked_unix_secs: 0,
        added_unix_secs: 0,
    };
    assert_eq!(episode_to_rate(&movie), None);
}

#[test]
fn rescan_rates_a_saved_episode_by_id_without_an_imdb_series_link() {
    let dir = scratch_dir("episode-without-imdb-series");
    let key = "Sweetpea.S01E03.mkv";
    let path = touch(&dir, key, 77);
    let mut row = sweetpea_episode(&path, 1, "", 42);
    row.set_manual_match(true);
    row.set_shelf_genre("Mystery".into());
    row.set_added_unix_secs(40);
    assert!(row.set_episode_imdb_id("tt0959621"));
    if let AxonCatalogRecord::TvSeriesEpisode {
        series_imdb_id,
        series_imdb_url,
        series_tmdb_id,
        episode_tmdb_id,
        ..
    } = &mut row
    {
        series_imdb_id.clear();
        series_imdb_url.clear();
        *series_tmdb_id = "1396".into();
        *episode_tmdb_id = "62085".into();
    }
    let mut catalog = AxonDirectoryCatalog::default();
    catalog.entries.insert(key.into(), row.clone());
    // The saved episode, filename and OMDb give three different positions.
    let reply = r#"{"Response":"True","Title":"Pilot","Season":"2","Episode":"9","Type":"episode","imdbID":"tt0959621","seriesID":"tt0903747","imdbRating":"7.6"}"#;
    let (base, seen) = test_server::serve(vec![
        ("GET", "i=tt0959621", 200, reply.replace("7.6", "N/A")),
        ("GET", "i=tt0959621", 200, reply.into()),
    ]);
    let rescan = |catalog: &AxonDirectoryCatalog| {
        let mut req = request(&dir, snapshot_of(catalog));
        req.api_key = "key".into();
        req.omdb_key_added_unix_secs = 50;
        scan_with(req, local_omdb(&base), |_| {})
    };
    let unrated = rescan(&catalog);
    assert!(unrated.ratings.is_empty());
    assert_eq!(seen.lock().unwrap().len(), 1);
    merge::apply_scan_result(&mut catalog, &unrated);
    assert_eq!(catalog.entries[key], row);

    let result = rescan(&catalog);
    assert!(result.resolved.is_empty() && result.episode_ids.is_empty());
    assert_eq!(result.ratings.len(), 1);
    let found = &result.ratings[0];
    assert_eq!(found.queried_id.as_deref(), Some("tt0959621"));
    assert!(found.asked.series_imdb_id.is_empty() && found.numbered_id.is_none());
    for change_parent in [false, true] {
        let mut edited = catalog.clone();
        let current = edited.entries.get_mut(key).unwrap();
        if let AxonCatalogRecord::TvSeriesEpisode {
            series_imdb_id,
            episode_imdb_id,
            episode_imdb_url,
            ..
        } = current
        {
            if change_parent {
                *series_imdb_id = "tt1000002".into();
            } else {
                *episode_imdb_id = "tt0959622".into();
                *episode_imdb_url = omdb::imdb_title_url(episode_imdb_id);
            }
        }
        assert!(!found.matches_episode(current));
        merge::apply_scan_result(&mut edited, &result);
        assert!(edited.entries[key].details().imdb_rating.is_empty());
    }
    merge::apply_scan_result(&mut catalog, &result);
    row.set_imdb_rating("7.6".into(), result.started_unix_secs);
    assert_eq!(catalog.entries[key], row);
    assert!(rescan(&catalog).ratings.is_empty());
    let requests = seen.lock().unwrap();
    assert_eq!(requests.len(), 2);
    assert!(requests.iter().all(|r| r.target.contains("i=tt0959621")
        && !r.target.contains("Season=")
        && !r.target.contains("Episode=")));
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_missing_series_requires_an_unambiguous_episode_page_or_id() {
    let mut row = sweetpea_episode(Path::new("Sweetpea.S01E03.mkv"), 3, "", 42);
    if let AxonCatalogRecord::TvSeriesEpisode {
        series_imdb_id,
        series_imdb_url,
        ..
    } = &mut row
    {
        series_imdb_id.clear();
        series_imdb_url.clear();
    }
    assert!(episode_to_rate(&row).is_none());
    if let AxonCatalogRecord::TvSeriesEpisode {
        episode_imdb_url, ..
    } = &mut row
    {
        *episode_imdb_url = omdb::imdb_title_url("tt0959621");
    }
    let asked = episode_to_rate(&row).unwrap();
    assert_eq!(asked.expected_id.as_deref(), Some("tt0959621"));
    assert!(asked.series_imdb_id.is_empty());
    for (series, page, episode) in [
        ("tt1000001", "https://www.imdb.com/title/tt1000002/", ""),
        ("invalid", "", ""),
        ("", "https://example.org/title/tt1000001/", ""),
        ("tt0959621", "", ""),
        ("", "", "tt0959622"),
    ] {
        let mut invalid = row.clone();
        if let AxonCatalogRecord::TvSeriesEpisode {
            series_imdb_id,
            series_imdb_url,
            episode_imdb_id,
            ..
        } = &mut invalid
        {
            *series_imdb_id = series.into();
            *series_imdb_url = page.into();
            *episode_imdb_id = episode.into();
        }
        assert!(
            episode_to_rate(&invalid).is_none(),
            "{series} {page} {episode}"
        );
    }
}

#[test]
fn a_page_only_episode_is_rated_by_id_and_a_late_page_edit_wins() {
    use crate::Core::{omdb::OmdbClient, test_server::serve, tmdb::TmdbClient, tvdb::TvdbClient};
    let dir = scratch_dir("page-only-rating");
    let key = "Series/Light.S01E03.mkv";
    let path = touch(&dir, key, 77);
    let mut row = sweetpea_episode(&path, 3, "", 42);
    row.set_manual_match(true);
    row.set_watched(true);
    row.set_series_imdb_rating("8.4");
    if let AxonCatalogRecord::TvSeriesEpisode {
        series_imdb_id,
        episode_imdb_url,
        ..
    } = &mut row
    {
        series_imdb_id.clear();
        *episode_imdb_url = "https://www.imdb.com/title/tt9700000001/?ref_=tt9700000002".into();
    }
    let mut catalog = AxonDirectoryCatalog::default();
    catalog.entries.insert(key.into(), row.clone());
    // A different episode order on IMDb must not turn this into a lookup by number.
    let (base, seen) = serve(vec![(
        "GET", "i=tt9700000001", 200,
        r#"{"Response":"True","Title":"The Turning Tide","Season":"1","Episode":"9","Type":"episode","imdbID":"tt9700000001","seriesID":"tt1000001","imdbRating":"7.6"}"#.into(),
    )]);
    let lookup = Lookup::with_clients(
        OmdbClient::with_endpoint("key".into(), None, format!("{base}/"), true),
        TvdbClient::with_endpoint(TvdbCredentials::default(), None, format!("{base}/v4"), true),
        TmdbClient::with_endpoint(TmdbToken::default(), None, format!("{base}/3"), true),
    );
    let result = scan_with(request(&dir, snapshot_of(&catalog)), lookup, |_| {});
    assert_eq!(seen.lock().unwrap().len(), 1);
    assert_eq!(result.ratings.len(), 1);
    assert_eq!(
        result.ratings[0].queried_id.as_deref(),
        Some("tt9700000001")
    );
    assert!(result.resolved.is_empty() && result.episode_ids.is_empty());
    let mut changed = catalog.clone();
    if let AxonCatalogRecord::TvSeriesEpisode {
        episode_imdb_url, ..
    } = changed.entries.get_mut(key).unwrap()
    {
        *episode_imdb_url = omdb::imdb_title_url("tt9700000002");
    }
    assert!(!merge::apply_scan_result(&mut changed, &result).changed());
    assert!(changed.entries[key].details().imdb_rating.is_empty());
    assert_eq!(merge::apply_scan_result(&mut catalog, &result).updated, 1);
    row.set_imdb_rating("7.6".into(), result.started_unix_secs);
    assert_eq!(catalog.entries[key], row);
    assert!(episode_to_rate(&row).is_none());
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_conflicting_or_malformed_imdb_page_cannot_fall_back_to_episode_number() {
    for (parent, id, page) in [
        (
            "tt1000002",
            "tt9700000001",
            "https://www.imdb.com/title/tt9700000001/",
        ),
        (
            "tt1000001",
            "tt9700000001",
            "https://www.imdb.com/title/tt9700000002/",
        ),
        ("tt1000001", "", "https://www.imdb.com/title/tt1000001/"),
        ("tt1000001", "tt1000001", ""),
        ("tt1000001", "", "https://example.org/title/tt9700000001/"),
        (
            "tt1000001",
            "unverified",
            "https://www.imdb.com/title/tt9700000001/",
        ),
    ] {
        let mut row = sweetpea_episode(Path::new("missing.mkv"), 3, "", 42);
        row.set_imdb_rated_unix_secs(50);
        if let AxonCatalogRecord::TvSeriesEpisode {
            series_imdb_id,
            episode_imdb_id,
            episode_imdb_url,
            ..
        } = &mut row
        {
            *series_imdb_id = parent.into();
            *episode_imdb_id = id.into();
            *episode_imdb_url = page.into();
        }
        assert!(episode_to_rate(&row).is_none(), "{parent} {id} {page}");
    }
}

#[test]
fn a_new_file_number_does_not_discard_a_rating_for_an_unchanged_episode() {
    let key = "Light.S01E02.mkv";
    let mut row = sweetpea_episode(Path::new(key), 2, "", 35);
    row.set_manual_match(true);
    assert!(row.set_episode_imdb_id("tt9700000003"));
    let stamp = FileFingerprint {
        size_bytes: 999,
        modified_unix_secs: 234,
        ..Default::default()
    };
    row.set_fingerprint(stamp);
    let observed = stamp.with_object(Some([1, 9]));
    let mut result = ScanResult::default();
    result.seen_keys.insert(key.into());
    result.ratings.push(OwnRatingFound {
        key: key.into(),
        fingerprint: observed,
        asked: episode_to_rate(&row).unwrap(),
        queried_id: Some("tt9700000003".into()),
        numbered_id: None,
        rating: "7.8".into(),
        looked_up_at: 70,
    });
    let mut catalog = AxonDirectoryCatalog::default();
    for changed in [
        stamp.with_object(Some([1, 10])),
        FileFingerprint {
            size_bytes: 1000,
            ..stamp
        },
    ] {
        row.set_fingerprint(changed);
        catalog.entries.insert(key.into(), row.clone());
        assert!(!merge::apply_scan_result(&mut catalog, &result).changed());
    }
    row.set_fingerprint(stamp);
    catalog.entries.insert(key.into(), row);
    result.refreshed.push((key.into(), key.into(), observed));
    merge::apply_scan_result(&mut catalog, &result);
    assert_eq!(*catalog.entries[key].fingerprint(), observed);
    assert_eq!(catalog.entries[key].details().imdb_rating, "7.8");
}

#[test]
fn unverified_pinned_episode_scores_are_checked_once() {
    use crate::Core::omdb::OmdbClient;
    use crate::Core::test_server::serve;
    use crate::Core::tmdb::TmdbClient;
    use crate::Core::tvdb::TvdbClient;

    let dir = scratch_dir("ratings");
    let before = 0;
    let mut catalog = AxonDirectoryCatalog::default();
    let key = |number: u32| format!("Sweetpea/Sweetpea.S01E0{number}.mkv");
    for (number, last) in [(1, before), (2, before), (3, 1), (4, before), (5, before)] {
        let path = touch(&dir, &key(number), 20 + number as usize);
        let mut record = sweetpea_episode(&path, number, "7.2", last);
        record.set_manual_match(true);
        catalog.entries.insert(key(number), record);
    }
    let series = r#"{"Title":"Sweetpea","Year":"2024–","Type":"series","imdbID":"tt1000001","imdbRating":"7.2","Genre":"Crime, Drama, Thriller","Response":"True"}"#;
    let episode = |number: u32, rating: &str| {
        format!(
            r#"{{"Title":"Episode #1.{number}","Season":"1","Episode":"{number}","Type":"episode","imdbID":"tt100001{number}","imdbRating":"{rating}","seriesID":"tt1000001","Response":"True"}}"#
        )
    };
    let not_found = r#"{"Response":"False","Error":"Series or episode not found!"}"#;
    let (base, seen) = serve(vec![
        ("GET", "Season=1&Episode=1", 200, episode(1, "7.8")),
        ("GET", "Season=1&Episode=2", 200, episode(2, "7.3")),
        ("GET", "Season=1&Episode=4", 200, not_found.to_string()),
        ("GET", "Season=1&Episode=5", 200, episode(5, "7.5")),
        ("GET", "i=tt1000001", 200, series.to_string()),
    ]);
    let lookup = || {
        Lookup::with_clients(
            OmdbClient::with_endpoint("key".into(), None, format!("{base}/"), true),
            TvdbClient::with_endpoint(
                TvdbCredentials::default(),
                None,
                "http://127.0.0.1:9/v4".into(),
                true,
            ),
            TmdbClient::with_endpoint(
                TmdbToken::default(),
                None,
                "http://127.0.0.1:9/3".into(),
                true,
            ),
        )
    };
    let req = request(&dir, snapshot_of(&catalog));
    let now = req.now;
    let result = scan_with(req, lookup(), |_| {});
    // Episode 3 already has a lookup timestamp. Other pins keep their chosen title.
    assert_eq!(seen.lock().unwrap().len(), 5);
    assert_eq!((result.fetched_count, result.cached_count), (4, 1));
    assert!(result.resolved.is_empty());
    assert!(result.omdb_problem.is_none());
    let ratings: Vec<(&str, &str)> = result
        .ratings
        .iter()
        .map(|found| (found.key.as_str(), found.rating.as_str()))
        .collect();
    assert_eq!(
        ratings,
        vec![
            ("Sweetpea/Sweetpea.S01E01.mkv", "7.8"),
            ("Sweetpea/Sweetpea.S01E02.mkv", "7.3"),
            ("Sweetpea/Sweetpea.S01E04.mkv", ""),
            ("Sweetpea/Sweetpea.S01E05.mkv", "7.5"),
        ]
    );

    // While the scan ran, episode 5 was chosen again with Fix Match: that choice is newer.
    let chosen = catalog.entries.get_mut(&key(5)).unwrap();
    chosen.set_manual_match(true);
    chosen.set_imdb_rating("8.1".into(), now + 5);
    let summary = merge::apply_scan_result(&mut catalog, &result);
    assert_eq!(summary.updated, 3);
    let rating_of = |number: u32| catalog.entries[&key(number)].details().imdb_rating.clone();
    assert_eq!(
        (1..=5).map(rating_of).collect::<Vec<_>>(),
        vec!["7.8", "7.3", "7.2", "", "8.1"]
    );
    // Only the rating changed: the episode stays the one chosen, watched, unlinked.
    let first = &catalog.entries[&key(1)];
    assert!(first.is_watched());
    assert_eq!(first.last_lookup_unix_secs(), now);
    assert!(first.episode_imdb_url_effective().is_empty());
    assert!(catalog.entries[&key(2)].is_manual_match());

    // Asked once: the next scan asks OMDb nothing.
    let again = scan_with(request(&dir, snapshot_of(&catalog)), lookup(), |_| {});
    assert!(again.ratings.is_empty());
    assert_eq!(seen.lock().unwrap().len(), 5);
    assert!(!merge::apply_scan_result(&mut catalog, &again).changed());
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn episodes_keep_their_rating_for_a_later_scan_when_omdb_is_out_of_requests() {
    use crate::Core::omdb::OmdbClient;
    use crate::Core::test_server::serve;
    use crate::Core::tmdb::TmdbClient;
    use crate::Core::tvdb::TvdbClient;

    let dir = scratch_dir("ratings-limit");
    let before = 0;
    let mut catalog = AxonDirectoryCatalog::default();
    for number in 1..=3 {
        let key = format!("Sweetpea.S01E0{number}.mkv");
        let path = touch(&dir, &key, 30 + number as usize);
        let mut record = sweetpea_episode(&path, number, "7.2", before);
        record.set_manual_match(true);
        catalog.entries.insert(key, record);
    }
    let (base, seen) = serve(vec![(
        "GET",
        "i=tt1000001",
        401,
        r#"{"Response":"False","Error":"Request limit reached!"}"#.to_string(),
    )]);
    let lookup = Lookup::with_clients(
        OmdbClient::with_endpoint("key".into(), None, format!("{base}/"), true),
        TvdbClient::with_endpoint(
            TvdbCredentials::default(),
            None,
            "http://127.0.0.1:9/v4".into(),
            true,
        ),
        TmdbClient::with_endpoint(
            TmdbToken::default(),
            None,
            "http://127.0.0.1:9/3".into(),
            true,
        ),
    );
    let result = scan_with(request(&dir, snapshot_of(&catalog)), lookup, |_| {});
    // OMDb was asked once, then given up for the rest of the scan; nothing was changed.
    assert_eq!(seen.lock().unwrap().len(), 1);
    assert!(
        result
            .omdb_problem
            .as_deref()
            .is_some_and(|p| p.contains("Request limit"))
    );
    assert!(result.ratings.is_empty() && result.resolved.is_empty());
    assert_eq!((result.fetched_count, result.cached_count), (0, 3));
    assert!(!merge::apply_scan_result(&mut catalog, &result).changed());
    // Still due: a later scan asks.
    assert!(
        snapshot_of(&catalog)
            .values()
            .all(|entry| entry.episode_to_rate.is_some())
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn videos_in_sub_folders_at_any_depth_are_found() {
    let dir = scratch_dir("depth");
    touch(&dir, "Top.Level.2001.mkv", 10);
    touch(&dir, "Movies/Arrival.2016.mkv", 11);
    touch(
        &dir,
        "Movies/Sci-Fi/1999/The Matrix (1999)/The.Matrix.1999.mkv",
        12,
    );
    touch(
        &dir,
        "Backups/Old Drive/Films/Classics/Noir/Double.Indemnity.1944.avi",
        13,
    );
    touch(&dir, "TV/Chernobyl/Season 01/Chernobyl.S01E02.mkv", 14);
    // A folder with nothing but more folders, and one with no videos, add nothing.
    fs::create_dir_all(dir.join("Empty/Deeper/Deepest")).unwrap();
    touch(&dir, "Documents/notes.txt", 15);

    let result = scan_directory(request(&dir, ScanSnapshot::new()), |_| {});
    let keys: Vec<&str> = result.seen_keys.iter().map(String::as_str).collect();
    assert_eq!(
        keys,
        vec![
            "Backups/Old Drive/Films/Classics/Noir/Double.Indemnity.1944.avi",
            "Movies/Arrival.2016.mkv",
            "Movies/Sci-Fi/1999/The Matrix (1999)/The.Matrix.1999.mkv",
            "TV/Chernobyl/Season 01/Chernobyl.S01E02.mkv",
            "Top.Level.2001.mkv",
        ]
    );
    assert_eq!(result.resolved.len(), 5);
    assert!(!result.walk_incomplete && !result.cancelled);
    fs::remove_dir_all(&dir).ok();
}

/// Linux and macOS allow `\` in a file name; it must stay part of the name, so Play, Reveal,
/// and Fix find the file again from its key.
#[cfg(unix)]
#[test]
fn a_backslash_in_a_file_name_is_not_a_folder() {
    let dir = scratch_dir("backslash");
    touch(&dir, "Movies/AC\\DC.Live.1991.mkv", 10);
    let result = scan_directory(request(&dir, ScanSnapshot::new()), |_| {});
    let keys: Vec<&str> = result.seen_keys.iter().map(String::as_str).collect();
    assert_eq!(keys, vec!["Movies/AC\\DC.Live.1991.mkv"]);
    assert!(models::library_path(&dir, keys[0]).is_file());
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_nas_share_is_scanned_except_its_housekeeping_folders() {
    // A share laid out as a Synology or QNAP NAS keeps it: the videos, plus the NAS's
    // recycle bins, snapshot copies of the whole share, and thumbnail folders, which hold
    // deleted files and second copies (a NetApp's snapshots and the trash a Mac leaves on a
    // share too). Only the videos themselves are catalogued.
    let dir = scratch_dir("nas");
    touch(&dir, "Movies/The Matrix (1999)/The.Matrix.1999.mkv", 10);
    touch(&dir, "TV/Chernobyl/Season 01/Chernobyl.S01E01.mkv", 11);
    touch(&dir, "#recycle/Movies/Deleted.Movie.2001.mkv", 12);
    touch(&dir, "@Recycle/Old.Movie.1990.mkv", 13);
    touch(
        &dir,
        "#snapshot/GMT-07_2026.11.01-00.00.00/Movies/The Matrix (1999)/The.Matrix.1999.mkv",
        14,
    );
    touch(
        &dir,
        "@Recently-Snapshot/GMT-07_2026-11-01_0000/TV/Chernobyl/Chernobyl.S01E01.mkv",
        15,
    );
    touch(
        &dir,
        "Movies/The Matrix (1999)/@eaDir/The.Matrix.1999.mkv/SYNOPHOTO_FILM_M.mp4",
        16,
    );
    touch(&dir, "Movies/.@__thumb/The.Matrix.1999.mkv", 17);
    touch(
        &dir,
        "~snapshot/daily.2026-11-01_0010/Movies/The Matrix (1999)/The.Matrix.1999.mkv",
        18,
    );
    touch(&dir, "Network Trash Folder/Old.Movie.1990.mkv", 19);
    touch(&dir, "Temporary Items/folders.501/Old.Movie.1990.mkv", 20);

    let result = scan_directory(request(&dir, ScanSnapshot::new()), |_| {});
    let keys: Vec<&str> = result.seen_keys.iter().map(String::as_str).collect();
    assert_eq!(
        keys,
        vec![
            "Movies/The Matrix (1999)/The.Matrix.1999.mkv",
            "TV/Chernobyl/Season 01/Chernobyl.S01E01.mkv",
        ]
    );
    assert!(!result.walk_incomplete && !result.cancelled);
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_negative_online_search_cannot_silently_clear_a_replaced_movies_match() {
    use crate::Core::{omdb::OmdbClient, test_server::serve, tmdb::TmdbClient, tvdb::TvdbClient};
    let root = scratch_dir("online-replacement");
    let key = "Northbound.mkv";
    let path = touch(&root, key, 42);
    let mut library = AxonDirectoryCatalog::default();
    let initial = scan_directory(request(&root, ScanSnapshot::new()), |_| {});
    merge::apply_scan_result(&mut library, &initial);
    let old = library.entries.get_mut(key).unwrap();
    let AxonCatalogRecord::Movie {
        tmdb_id, details, ..
    } = old
    else {
        panic!("expected a movie");
    };
    *tmdb_id = "98901".into();
    details.genre = "Adventure".into();
    old.set_watched(true);
    let saved = old.clone();
    replace_with_same_stamp(&path);
    let (base, seen) = serve(vec![(
        "GET",
        "/3/search/movie",
        200,
        r#"{"results":[]}"#.into(),
    )]);
    let mut req = request(&root, snapshot_of(&library));
    req.tmdb = TmdbToken::new("test-token");
    let lookup = Lookup::with_clients(
        OmdbClient::with_endpoint(String::new(), None, format!("{base}/"), true),
        TvdbClient::with_endpoint(TvdbCredentials::default(), None, format!("{base}/v4"), true),
        TmdbClient::with_endpoint(req.tmdb.clone(), None, format!("{base}/3"), true),
    );
    let mut scan = scan_with(req, lookup, |_| {});
    assert_eq!(seen.lock().unwrap().len(), 1);
    assert!(scan.tmdb_problem.is_none());
    assert_eq!((scan.fetched_count, scan.pending_lookups), (1, 0));
    assert_eq!(
        scan.deferred_replacements[key],
        compute_fingerprint(&path).unwrap()
    );
    assert!(scan.resolved.is_empty());
    // A partial scan cannot obtain approval, even if a lookup finished.
    scan.walk_incomplete = true;
    accept_reviewed_replacements(&mut scan);
    assert!(!merge::apply_scan_result(&mut library, &scan).changed());
    assert_eq!(library.entries[key], saved);
    scan.walk_incomplete = false;
    assert!(review_still_valid(&scan, &[], &AtomicBool::new(false)));
    accept_reviewed_replacements(&mut scan);
    assert!(merge::apply_scan_result(&mut library, &scan).changed());
    let fresh = &library.entries[key];
    assert!(!fresh.has_match() && fresh.is_watched());
    assert_eq!(fresh.added_unix_secs(), saved.added_unix_secs());
    assert_eq!(Some(*fresh.fingerprint()), compute_fingerprint(&path));
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn negative_episode_lookup_after_a_rename_keeps_the_match() {
    check_renamed_episode(false);
}

#[test]
fn offline_episode_rename_survives_an_online_miss_after_reopening() {
    check_renamed_episode(true);
}

fn check_renamed_episode(offline_first: bool) {
    use crate::Core::{
        catalogue::{CATALOGUE_FOLDER, CatalogUpdate, Catalogue},
        omdb::OmdbClient,
        test_server::serve,
        tmdb::TmdbClient,
        tvdb::TvdbClient,
    };
    let dir = scratch_dir("renamed-episode");
    let root = dir.join("Library");
    let catalogue_folder = dir.join(CATALOGUE_FOLDER);
    let reopen = |catalog| {
        Catalogue::open(&catalogue_folder)
            .unwrap()
            .save(&CatalogUpdate::full(catalog))
            .unwrap();
        Catalogue::open(&catalogue_folder)
            .unwrap()
            .load(&root)
            .unwrap()
            .catalog
    };
    let old = "Sweetpea.S01E01.mkv";
    let new = "Harbour.1x1.mkv";
    let path = touch(&root, old, 48);
    let mut row = sweetpea_episode(&path, 1, "8.3", 123);
    assert!(row.set_episode_imdb_id("tt1000002"));
    row.set_imdb_rated_unix_secs(77);
    row.set_series_imdb_rating("7.1");
    row.set_added_unix_secs(44);
    row.set_shelf_genre("Drama".into());
    row.set_poster_url("https://example.org/art.jpg".into());
    let mut catalog = AxonDirectoryCatalog {
        library_root: root.to_str().unwrap().to_owned(),
        root_identity: media_identity::root_id(&root).unwrap(),
        entries: BTreeMap::from([(old.to_owned(), row)]),
        ..Default::default()
    };
    fs::rename(&path, root.join(new)).unwrap();
    if offline_first {
        let scan = scan_directory(request(&root, snapshot_of(&catalog)), |_| {});
        let summary = merge::apply_scan_result(&mut catalog, &scan);
        assert_eq!(summary.relocated[old].key, new);
        catalog = reopen(catalog);
        assert_eq!(catalog.entries[new].last_lookup_unix_secs(), 0);
        assert!(catalog.entries[new].has_match());
    }
    let (base, seen) = serve(vec![(
        "GET",
        "/3/search/tv",
        200,
        r#"{"results":[]}"#.into(),
    )]);
    let online = |catalog: &AxonDirectoryCatalog| {
        let mut req = request(&root, snapshot_of(catalog));
        req.tmdb = TmdbToken::new("test-token");
        let lookup = Lookup::with_clients(
            OmdbClient::with_endpoint(String::new(), None, format!("{base}/"), true),
            TvdbClient::with_endpoint(TvdbCredentials::default(), None, format!("{base}/v4"), true),
            TmdbClient::with_endpoint(req.tmdb.clone(), None, format!("{base}/3"), true),
        );
        scan_with(req, lookup, |_| {})
    };
    let scan = online(&catalog);
    assert!(scan.tmdb_problem.is_none());
    assert_eq!(scan.fetched_count, 1);
    assert!(!scan.resolved[0].1.has_match());
    let summary = merge::apply_scan_result(&mut catalog, &scan);
    assert_eq!(summary.moved, usize::from(!offline_first));
    assert_eq!(summary.updated, usize::from(offline_first));
    assert!(summary.edits.old_posters.is_empty());
    catalog = reopen(catalog);
    let saved = &catalog.entries[new];
    assert_eq!(saved.raw_filename(), new);
    assert!(saved.is_watched() && !saved.is_manual_match());
    assert_eq!(saved.added_unix_secs(), 44);
    assert_eq!(saved.series_imdb_id(), "tt1000001");
    assert_eq!(saved.title_imdb_id(), "tt1000002");
    assert_eq!(saved.details().imdb_rating, "8.3");
    assert_eq!(saved.series_imdb_rating(), "7.1");
    assert_eq!(saved.imdb_rated_unix_secs(), 77);
    assert_eq!(saved.shelf_genre(), "Drama");
    assert_eq!(saved.poster_url(), "https://example.org/art.jpg");
    assert_eq!(saved.last_lookup_unix_secs(), scan.started_unix_secs);
    assert_eq!(online(&catalog).cached_count, 1);
    assert_eq!(seen.lock().unwrap().len(), 1);

    // A different file with the same size and time still requires review.
    replace_with_same_stamp(&root.join(new));
    let mut replacement = scan_directory(request(&root, snapshot_of(&catalog)), |_| {});
    assert!(replacement.deferred_replacements.contains_key(new));
    assert!(review_still_valid(
        &replacement,
        &[],
        &AtomicBool::new(false)
    ));
    accept_reviewed_replacements(&mut replacement);
    merge::apply_scan_result(&mut catalog, &replacement);
    assert!(!catalog.entries[new].has_match());
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn offline_replacement_requires_review_then_survives_reopening() {
    use crate::Core::catalogue::{CATALOGUE_FOLDER, CatalogUpdate, Catalogue};
    let dir = scratch_dir("offline-replacement");
    let key = "Film.2001.mkv";
    let path = touch(&dir, key, 42);
    let initial = compute_fingerprint(&path).unwrap();
    let mut movie = unmatched_record(
        &parse_video_path(&path, Some(&dir)),
        FileFacts::new(&path, initial),
        123,
    );
    if let AxonCatalogRecord::Movie {
        imdb_id, imdb_url, ..
    } = &mut movie
    {
        *imdb_id = "tt0133093".into();
        *imdb_url = omdb::imdb_title_url(imdb_id);
    }
    movie.set_watched(true);
    movie.set_added_unix_secs(500);
    assert!(movie.has_match());
    let mut library = AxonDirectoryCatalog {
        library_root: dir.to_str().unwrap().to_owned(),
        root_identity: media_identity::root_id(&dir).unwrap(),
        entries: BTreeMap::from([(key.to_owned(), movie.clone())]),
        ..Default::default()
    };
    touch(&dir, key, 100);
    let mut scan = scan_directory(request(&dir, snapshot_of(&library)), |_| {});
    assert_eq!(scan.deferred_replacements.len(), 1);
    assert_eq!(library.entries[key], movie);
    let cancel = AtomicBool::new(false);
    assert!(review_still_valid(&scan, &[], &cancel));
    touch(&dir, key, 101);
    assert!(!review_still_valid(&scan, &[], &cancel));
    scan = scan_directory(request(&dir, snapshot_of(&library)), |_| {});
    assert!(review_still_valid(&scan, &[], &cancel));
    accept_reviewed_replacements(&mut scan);
    let changes = merge::apply_scan_result(&mut library, &scan);
    assert_eq!(changes.updated, 1);
    let db_path = dir.join(CATALOGUE_FOLDER);
    Catalogue::open(&db_path)
        .unwrap()
        .save(&CatalogUpdate::full(library))
        .unwrap();
    let loaded = Catalogue::open(&db_path)
        .unwrap()
        .load(&dir)
        .unwrap()
        .catalog;
    let current = &loaded.entries[key];
    assert_eq!(Some(*current.fingerprint()), compute_fingerprint(&path));
    assert!(current.is_watched());
    assert_eq!(current.added_unix_secs(), 500);
    assert_eq!(current.last_lookup_unix_secs(), 0);
    assert!(!current.has_match());
    assert!(
        scan_directory(request(&dir, snapshot_of(&loaded)), |_| {})
            .deferred_replacements
            .is_empty()
    );
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn same_size_files_within_a_second_keep_distinct_modification_times() {
    let dir = scratch_dir("subsecond");
    let path = touch(&dir, "Short.mkv", 6);
    let file = fs::OpenOptions::new().write(true).open(&path).unwrap();
    let tick = EPOCH + std::time::Duration::from_secs(1_730_000_000);
    file.set_modified(tick + std::time::Duration::from_millis(120))
        .unwrap();
    let first = compute_fingerprint(&path).unwrap();
    file.set_modified(tick + std::time::Duration::from_millis(750))
        .unwrap();
    let second = compute_fingerprint(&path).unwrap();
    assert_eq!(first.modified_unix_secs, second.modified_unix_secs);
    assert_ne!(first, second);
    drop(file);
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn unchanged_files_are_cached_and_stale_paths_refreshed() {
    let dir = scratch_dir("cached");
    let path = touch(&dir, "Film.2001.mkv", 42);
    let fp = compute_fingerprint(&path).unwrap();
    let mut snapshot = ScanSnapshot::new();
    snapshot.insert(
        "Film.2001.mkv".into(),
        SnapshotEntry {
            fingerprint: fp,
            file_path: "/old/mount/Film.2001.mkv".into(),
            raw_filename: "Film.2001.mkv".into(),
            has_match: true,
            manual: false,
            last_lookup_unix_secs: 1,
            omdb_pending: false,
            is_episode: false,
            episode_to_rate: None,
            absolute_page: None,
            native_episode: None,
            misread: false,
            added_unix_secs: 0,
        },
    );
    let result = scan_directory(request(&dir, snapshot), |_| {});
    assert_eq!(result.cached_count, 1);
    assert!(result.resolved.is_empty());
    assert_eq!(result.refreshed.len(), 1);
    assert_eq!(result.refreshed[0].1, path.display().to_string());
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn moved_file_keeps_its_record_and_renamed_file_keeps_watched() {
    let dir = scratch_dir("moved");
    let moved = touch(&dir, "Movies/Film.2001.mkv", 50);
    let renamed = touch(&dir, "Other.Name.2002.mkv", 60);
    let mut snapshot = ScanSnapshot::new();
    let entry = |path: &Path, name: &str| SnapshotEntry {
        fingerprint: compute_fingerprint(path).unwrap(),
        file_path: format!("/x/{name}"),
        raw_filename: name.into(),
        has_match: true,
        manual: false,
        last_lookup_unix_secs: 5,
        omdb_pending: false,
        is_episode: false,
        episode_to_rate: None,
        absolute_page: None,
        native_episode: None,
        misread: false,
        added_unix_secs: 0,
    };
    snapshot.insert("Film.2001.mkv".into(), entry(&moved, "Film.2001.mkv"));
    snapshot.insert("Old.Name.mkv".into(), entry(&renamed, "Old.Name.mkv"));

    let result = scan_directory(request(&dir, snapshot), |_| {});
    assert_eq!(result.moved.len(), 1);
    assert_eq!(result.moved[0].from, "Film.2001.mkv");
    assert_eq!(result.moved[0].to, "Movies/Film.2001.mkv");
    assert_eq!(
        result.renamed_from,
        BTreeMap::from([(
            "Other.Name.2002.mkv".to_string(),
            "Old.Name.mkv".to_string()
        )])
    );
    assert!(
        result
            .resolved
            .iter()
            .any(|(k, _)| k == "Other.Name.2002.mkv")
    );
    fs::remove_dir_all(&dir).ok();
}

/// Three occupied paths, identical stamps and a mixture of pinned
/// and filename-only entries. A path-based match gets every row wrong.
fn rotated_library(root: &Path) -> AxonDirectoryCatalog {
    let names = ["Alpine.2001.mkv", "Birch.2002.mkv", "Cedar.2003.mkv"];
    let stamp = EPOCH + std::time::Duration::from_secs(1_700_000_000);
    for name in names {
        let path = touch(root, name, 63);
        fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(stamp)
            .unwrap();
    }
    let mut library = AxonDirectoryCatalog {
        library_root: root.to_str().unwrap().to_owned(),
        root_identity: media_identity::root_id(root).unwrap(),
        ..Default::default()
    };
    let first = scan_directory(request(root, ScanSnapshot::new()), |_| {});
    merge::apply_scan_result(&mut library, &first);
    for (i, name) in names.iter().enumerate() {
        let record = library.entries.get_mut(*name).unwrap();
        record.set_added_unix_secs(100 + i as u64);
        if i == 1 {
            record.set_manual_match(true);
            record.set_shelf_genre("Mystery".into());
        }
    }
    let temp = root.join("holding.tmp");
    fs::rename(root.join(names[2]), &temp).unwrap();
    fs::rename(root.join(names[1]), root.join(names[2])).unwrap();
    fs::rename(root.join(names[0]), root.join(names[1])).unwrap();
    fs::rename(temp, root.join(names[0])).unwrap();
    library
}

#[cfg(unix)]
#[test]
fn an_unreadable_middle_of_a_rename_chain_preserves_both_ends() {
    use std::os::unix::fs::symlink;
    for offline in ["Birch.mkv", "Cedar.mkv"] {
        let root = scratch_dir("interrupted-chain");
        let names = ["Alpine.mkv", "Birch.mkv", "Cedar.mkv", "Delta.mkv"];
        for (i, name) in names[..3].iter().enumerate() {
            touch(&root, name, 32 + i);
        }
        let mut library = AxonDirectoryCatalog::default();
        let first = scan_directory(request(&root, ScanSnapshot::new()), |_| {});
        merge::apply_scan_result(&mut library, &first);
        for (i, &name) in names[..3].iter().enumerate() {
            let row = library.entries.get_mut(name).unwrap();
            row.set_added_unix_secs(370 + i as u64);
            row.set_watched(i == 0);
            row.set_manual_match(i == 1);
        }
        let before = library.entries.clone();
        for pair in names.windows(2).rev() {
            fs::rename(root.join(pair[0]), root.join(pair[1])).unwrap();
        }
        let away = root.join("offline.tmp");
        fs::rename(root.join(offline), &away).unwrap();
        symlink(root.join("unavailable"), root.join(offline)).unwrap();
        let partial = scan_directory(request(&root, snapshot_of(&library)), |_| {});
        assert!(!partial.can_remove(names[0]), "{offline}");
        assert!(!merge::apply_scan_result(&mut library, &partial).changed());
        assert_eq!(library.entries, before);
        fs::remove_file(root.join(offline)).unwrap();
        fs::rename(away, root.join(offline)).unwrap();
        let ready = scan_directory(request(&root, snapshot_of(&library)), |_| {});
        assert!(review_still_valid(
            &ready,
            &[names[0].into()],
            &AtomicBool::new(false)
        ));
        assert_eq!(merge::apply_scan_result(&mut library, &ready).moved, 3);
        for (i, &to) in names[1..].iter().enumerate() {
            assert_eq!(library.entries[to].added_unix_secs(), 370 + i as u64);
            assert_eq!(library.entries[to].is_watched(), i == 0);
            assert_eq!(library.entries[to].is_manual_match(), i == 1);
        }
        fs::remove_dir_all(root).unwrap();
    }
}

#[test]
fn a_temporary_alias_anywhere_in_a_chain_cannot_steal_a_history() {
    for linked in ["Birch.2002.mkv", "Cedar.2003.mkv", "Delta.2004.mkv"] {
        let root = scratch_dir("alias-chain");
        let mut library = rotated_library(&root);
        let start = "Alpine.2001.mkv";
        library.entries.get_mut(start).unwrap().set_watched(true);
        let before = library.entries.clone();
        fs::rename(root.join(start), root.join("Delta.2004.mkv")).unwrap();
        let alias = root.join("Alias.mkv");
        fs::hard_link(root.join(linked), &alias).unwrap();
        let partial = scan_directory(request(&root, snapshot_of(&library)), |_| {});
        assert!(partial.exchanged.is_empty());
        assert!(!partial.can_remove(start), "{linked}");
        assert!(partial.is_protected("Alias.mkv"), "{linked}");
        assert!(!merge::apply_scan_result(&mut library, &partial).changed());
        assert_eq!(library.entries, before);
        fs::remove_file(alias).unwrap();
        let ready = scan_directory(request(&root, snapshot_of(&library)), |_| {});
        assert!(review_still_valid(
            &ready,
            &[start.into()],
            &AtomicBool::new(false)
        ));
        assert_eq!(merge::apply_scan_result(&mut library, &ready).moved, 3);
        assert!(library.entries["Birch.2002.mkv"].is_watched());
        assert!(library.entries["Cedar.2003.mkv"].is_manual_match());
        assert_eq!(library.entries["Delta.2004.mkv"].added_unix_secs(), 102);
        fs::remove_dir_all(root).unwrap();
    }
}

#[cfg(unix)]
#[test]
fn an_unrelated_unavailable_video_cannot_hide_a_verified_equal_stamp_move() {
    let root = scratch_dir("independent-unavailable");
    let old = touch(&root, "Before.mkv", 73);
    let other = touch(&root, "Offline.mkv", 73);
    let stamp = fs::metadata(&old).unwrap().modified().unwrap();
    fs::File::options()
        .write(true)
        .open(&other)
        .unwrap()
        .set_modified(stamp)
        .unwrap();
    let mut library = AxonDirectoryCatalog::default();
    let first = scan_directory(request(&root, ScanSnapshot::new()), |_| {});
    merge::apply_scan_result(&mut library, &first);
    library
        .entries
        .get_mut("Before.mkv")
        .unwrap()
        .set_watched(true);
    fs::rename(&old, root.join("After.mkv")).unwrap();
    fs::rename(&other, root.join("offline.tmp")).unwrap();
    std::os::unix::fs::symlink(root.join("unavailable"), other).unwrap();
    let mut ambiguous = snapshot_of(&library);
    let same_file = ambiguous["Before.mkv"].fingerprint;
    ambiguous.get_mut("Offline.mkv").unwrap().fingerprint = same_file;
    let uncertain = scan_directory(request(&root, ambiguous), |_| {});
    assert!(uncertain.renamed_from.is_empty() && !uncertain.can_remove("Before.mkv"));
    let scan = scan_directory(request(&root, snapshot_of(&library)), |_| {});
    assert!(scan.is_protected("Offline.mkv") && !scan.walk_incomplete);
    assert_eq!(scan.renamed_from["After.mkv"], "Before.mkv");
    assert!(review_still_valid(
        &scan,
        &["Before.mkv".into()],
        &AtomicBool::new(false)
    ));
    let summary = merge::apply_scan_result(&mut library, &scan);
    assert_eq!((summary.moved, summary.pruned, summary.added), (1, 0, 0));
    assert!(library.entries["After.mkv"].is_watched());
    assert!(!library.entries["Offline.mkv"].is_watched());
    fs::remove_dir_all(root).unwrap();
}

#[cfg(unix)]
#[test]
fn a_playable_link_inside_a_rename_chain_keeps_every_original_record() {
    for linked in ["Birch.2002.mkv", "Cedar.2003.mkv", "Delta.2004.mkv"] {
        let root = scratch_dir("linked-chain");
        let mut library = rotated_library(&root);
        let start = "Alpine.2001.mkv";
        library.entries.get_mut(start).unwrap().set_watched(true);
        fs::rename(root.join(start), root.join("Delta.2004.mkv")).unwrap();
        let before = library.entries.clone();
        fs::create_dir(root.join(".store")).unwrap();
        let real = root.join(".store/Real.mkv");
        let link = root.join(linked);
        fs::rename(&link, &real).unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let pending = scan_directory(request(&root, snapshot_of(&library)), |_| {});
        assert!(pending.linked_targets.contains_key(linked));
        assert!(!pending.can_remove(start), "{linked}");
        assert!(pending.exchanged.is_empty());
        assert!(!merge::apply_scan_result(&mut library, &pending).changed());
        assert_eq!(library.entries, before);
        fs::remove_file(&link).unwrap();
        fs::rename(&real, &link).unwrap();
        let scan = scan_directory(request(&root, snapshot_of(&library)), |_| {});
        assert!(review_still_valid(
            &scan,
            &[start.into()],
            &AtomicBool::new(false)
        ));
        assert_eq!(merge::apply_scan_result(&mut library, &scan).moved, 3);
        assert!(library.entries["Birch.2002.mkv"].is_watched());
        assert!(library.entries["Cedar.2003.mkv"].is_manual_match());
        assert_eq!(library.entries["Delta.2004.mkv"].added_unix_secs(), 102);
        fs::remove_dir_all(root).unwrap();
    }
}

#[test]
fn a_new_link_during_an_earlier_lookup_cannot_redirect_a_later_move() {
    for pinned in [false, true] {
        let root = scratch_dir("link-before-move");
        let original = touch(&root, "Original.mkv", 71);
        let mut library = AxonDirectoryCatalog::default();
        let first = scan_directory(request(&root, ScanSnapshot::new()), |_| {});
        merge::apply_scan_result(&mut library, &first);
        let row = library.entries.get_mut("Original.mkv").unwrap();
        row.set_watched(true);
        row.set_manual_match(pinned);
        row.set_added_unix_secs(123);

        let moved = root.join("Moved.mkv");
        fs::rename(original, &moved).unwrap();
        touch(&root, "Independent.mkv", 19);
        let alias = root.join("Second name.mkv");
        let partial = scan_directory(request(&root, snapshot_of(&library)), |event| {
            if event.total > 0 && event.filename == "Independent.mkv" {
                fs::hard_link(&moved, &alias).unwrap();
            }
        });
        assert!(alias.exists());
        assert!(partial.walk_incomplete);
        assert!(partial.moved.is_empty() && partial.renamed_from.is_empty());
        let summary = merge::apply_scan_result(&mut library, &partial);
        assert_eq!((summary.added, summary.moved, summary.pruned), (1, 0, 0));
        assert!(library.entries.contains_key("Independent.mkv"));
        assert!(library.entries["Original.mkv"].is_watched());

        fs::remove_file(alias).unwrap();
        let ready = scan_directory(request(&root, snapshot_of(&library)), |_| {});
        assert!(review_still_valid(
            &ready,
            &["Original.mkv".into()],
            &AtomicBool::new(false)
        ));
        assert_eq!(merge::apply_scan_result(&mut library, &ready).moved, 1);
        let row = &library.entries["Moved.mkv"];
        assert!(row.is_watched());
        assert_eq!(row.is_manual_match(), pinned);
        assert_eq!(row.added_unix_secs(), 123);
        fs::remove_dir_all(root).unwrap();
    }
}

#[test]
fn a_new_link_during_a_rotation_leaves_all_three_records_recoverable() {
    let root = scratch_dir("link-during-rotation");
    let mut library = rotated_library(&root);
    let before = library.entries.clone();
    let alias = root.join("Temporary.mkv");
    let scan = scan_directory(request(&root, snapshot_of(&library)), |event| {
        if event.total > 0 && event.filename == "Alpine.2001.mkv" {
            fs::hard_link(root.join("Cedar.2003.mkv"), &alias).unwrap();
        }
    });
    assert!(alias.exists() && scan.walk_incomplete);
    assert!(!merge::apply_scan_result(&mut library, &scan).changed());
    assert_eq!(library.entries, before);
    fs::remove_file(alias).unwrap();
    let ready = scan_directory(request(&root, snapshot_of(&library)), |_| {});
    assert!(review_still_valid(&ready, &[], &AtomicBool::new(false)));
    assert_eq!(merge::apply_scan_result(&mut library, &ready).moved, 3);
    let pinned = &library.entries["Cedar.2003.mkv"];
    assert!(pinned.is_manual_match());
    assert_eq!(pinned.shelf_genre(), "Mystery");
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn an_extra_link_during_review_invalidates_the_pending_exchange() {
    let root = scratch_dir("review-link-count");
    let library = rotated_library(&root);
    let path = root.join("Birch.2002.mkv");
    let alias = root.join("New Alias.mkv");
    let other = root.join(".unrelated");
    // Another hard link can already exist outside the scan.
    fs::hard_link(&path, &other).unwrap();
    let scan = scan_directory(request(&root, snapshot_of(&library)), |_| {});
    let cancel = AtomicBool::new(false);
    assert_eq!(scan.exchanged.len(), 3);
    assert!(review_still_valid(&scan, &[], &cancel));
    fs::hard_link(&path, &alias).unwrap();
    assert!(!review_still_valid(&scan, &[], &cancel));
    fs::remove_file(alias).unwrap();
    assert!(review_still_valid(&scan, &[], &cancel));
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn historical_aliases_cannot_turn_a_rotation_into_unrelated_replacements() {
    let root = scratch_dir("shared-before-rotation");
    let mut library = rotated_library(&root);
    let key = "Stable.mkv";
    fs::hard_link(root.join("Birch.2002.mkv"), root.join(key)).unwrap();
    let mut alias = library.entries["Alpine.2001.mkv"].clone();
    alias.set_file_path(root.join(key).display().to_string());
    alias.set_raw_filename(key.into());
    library.entries.insert(key.into(), alias);
    let before = library.entries.clone();
    let scan = scan_directory(request(&root, snapshot_of(&library)), |_| {});
    assert!(scan.exchanged.is_empty());
    assert!(!merge::apply_scan_result(&mut library, &scan).changed());
    assert_eq!(library.entries, before);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_partial_scan_defers_ambiguous_moves_but_keeps_independent_additions() {
    for stop in [true, false] {
        let root = scratch_dir("partial-alias");
        let old = touch(&root, "Before.mkv", 41);
        let mut library = AxonDirectoryCatalog::default();
        let first = scan_directory(request(&root, ScanSnapshot::new()), |_| {});
        merge::apply_scan_result(&mut library, &first);
        let row = library.entries.get_mut("Before.mkv").unwrap();
        row.set_watched(true);
        row.set_added_unix_secs(202);
        let after = root.join("After.mkv");
        let alias = root.join("Other.mkv");
        fs::rename(old, &after).unwrap();
        fs::hard_link(&after, &alias).unwrap();
        touch(&root, "Independent.mkv", 73);
        let req = request(&root, snapshot_of(&library));
        let cancel = req.cancel.clone();
        let partial = scan_directory(req, |progress| {
            if progress.total == 0 {
                return;
            }
            if stop && progress.current == progress.total {
                cancel.store(true, Ordering::Relaxed);
            } else if !stop && progress.filename == "Other.mkv" {
                fs::remove_file(&alias).unwrap();
            }
        });
        assert_eq!(partial.cancelled, stop);
        assert!(partial.cancelled || partial.walk_incomplete);
        merge::apply_scan_result(&mut library, &partial);
        assert!(library.entries.contains_key("Independent.mkv"));
        assert_eq!(library.entries.len(), 2);
        assert!(library.entries["Before.mkv"].is_watched());
        if stop {
            fs::remove_file(&alias).unwrap();
        }
        let complete = scan_directory(request(&root, snapshot_of(&library)), |_| {});
        assert!(review_still_valid(
            &complete,
            &["Before.mkv".into()],
            &AtomicBool::new(false)
        ));
        assert_eq!(merge::apply_scan_result(&mut library, &complete).moved, 1);
        assert!(library.entries["After.mkv"].is_watched());
        assert_eq!(library.entries["After.mkv"].added_unix_secs(), 202);
        fs::remove_dir_all(root).unwrap();
    }
}

#[test]
fn a_reused_equal_stamp_path_prevents_an_ambiguous_cross_volume_pair() {
    let root = scratch_dir("remount-chain");
    let a = touch(&root, "Alpine.mkv", 73);
    let b = touch(&root, "Birch.mkv", 73);
    let stamp = fs::metadata(&a).unwrap().modified().unwrap();
    fs::File::options()
        .write(true)
        .open(&b)
        .unwrap()
        .set_modified(stamp)
        .unwrap();
    let mut library = AxonDirectoryCatalog::default();
    let initial = scan_directory(request(&root, ScanSnapshot::new()), |_| {});
    merge::apply_scan_result(&mut library, &initial);
    library
        .entries
        .get_mut("Alpine.mkv")
        .unwrap()
        .set_watched(true);
    for row in library.entries.values_mut() {
        let fp = *row.fingerprint();
        let [drive, id] = fp.object.unwrap();
        row.set_fingerprint(fp.with_object(Some([drive ^ 1, id])));
    }
    let before = library.entries.clone();
    fs::rename(&b, root.join("Cedar.mkv")).unwrap();
    fs::rename(&a, &b).unwrap();
    let scan = scan_directory(request(&root, snapshot_of(&library)), |_| {});
    assert!(scan.moved.is_empty() && scan.renamed_from.is_empty());
    assert!(!scan.can_remove("Alpine.mkv"));
    assert!(!merge::apply_scan_result(&mut library, &scan).changed());
    assert_eq!(library.entries, before);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_reused_path_competes_for_a_move_even_if_its_old_size_was_different() {
    let root = scratch_dir("different-size-remount");
    let first = touch(&root, "Before.mkv", 89);
    let occupied = touch(&root, "Occupied.mkv", 37);
    let stamp = fs::metadata(&first).unwrap().modified().unwrap();
    let mut library = AxonDirectoryCatalog::default();
    let initial = scan_directory(request(&root, ScanSnapshot::new()), |_| {});
    merge::apply_scan_result(&mut library, &initial);
    let row = library.entries.get_mut("Before.mkv").unwrap();
    row.set_manual_match(true);
    row.set_watched(true);
    let fp = *row.fingerprint();
    let [drive, id] = fp.object.unwrap();
    row.set_fingerprint(fp.with_object(Some([drive ^ 1, id])));
    let before = library.entries.clone();
    fs::rename(&occupied, root.join("hidden.tmp")).unwrap();
    fs::rename(first, &occupied).unwrap();
    let unrelated = touch(&root, "Other.mkv", 89);
    fs::File::options()
        .write(true)
        .open(unrelated)
        .unwrap()
        .set_modified(stamp)
        .unwrap();
    let pending = scan_directory(request(&root, snapshot_of(&library)), |_| {});
    assert!(!pending.can_remove("Before.mkv"));
    assert!(pending.is_protected("Occupied.mkv") && pending.is_protected("Other.mkv"));
    assert!(!merge::apply_scan_result(&mut library, &pending).changed());
    assert_eq!(library.entries, before);
    fs::rename(occupied, root.join("After.mkv")).unwrap();
    fs::rename(root.join("hidden.tmp"), root.join("Occupied.mkv")).unwrap();
    fs::remove_file(root.join("Other.mkv")).unwrap();
    let ready = scan_directory(request(&root, snapshot_of(&library)), |_| {});
    assert_eq!(merge::apply_scan_result(&mut library, &ready).moved, 1);
    assert!(library.entries["After.mkv"].is_watched());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn unrelated_same_volume_replacements_with_equal_stamps_are_not_held_as_renames() {
    let root = scratch_dir("distinct-ids");
    let first = touch(&root, "Before.mkv", 89);
    let occupied = touch(&root, "Occupied.mkv", 89);
    let stamp = fs::metadata(&first).unwrap().modified().unwrap();
    fs::File::options()
        .write(true)
        .open(&occupied)
        .unwrap()
        .set_modified(stamp)
        .unwrap();
    let mut library = AxonDirectoryCatalog::default();
    let initial = scan_directory(request(&root, ScanSnapshot::new()), |_| {});
    merge::apply_scan_result(&mut library, &initial);
    library
        .entries
        .get_mut("Before.mkv")
        .unwrap()
        .set_watched(true);
    replace_with_same_stamp(&first);
    replace_with_same_stamp(&occupied);
    fs::rename(first, root.join("Other.mkv")).unwrap();
    let scan = scan_directory(request(&root, snapshot_of(&library)), |_| {});
    assert!(scan.deferred_renames.is_empty());
    assert!(review_still_valid(
        &scan,
        &["Before.mkv".into()],
        &AtomicBool::new(false)
    ));
    let summary = merge::apply_scan_result(&mut library, &scan);
    assert_eq!((summary.moved, summary.pruned, summary.added), (0, 1, 1));
    assert!(!library.entries["Other.mkv"].is_watched());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn exchanged_names_commit_together_with_live_choices_and_survive_restart() {
    use crate::Core::catalogue::{CATALOGUE_FOLDER, CatalogUpdate, Catalogue};
    let root = scratch_dir("rotation");
    let mut library = rotated_library(&root);
    let catalogue_folder = root.join(CATALOGUE_FOLDER);
    Catalogue::open(&catalogue_folder)
        .unwrap()
        .save(&CatalogUpdate::full(library.clone()))
        .unwrap();
    let result = scan_directory(request(&root, snapshot_of(&library)), |_| {});
    assert_eq!(result.exchanged.len(), 3);
    assert!(result.exchanged.keys().all(|key| !result.can_remove(key)));
    assert!(review_still_valid(&result, &[], &AtomicBool::new(false)));
    library
        .entries
        .get_mut("Alpine.2001.mkv")
        .unwrap()
        .set_watched(true);
    let summary = merge::apply_scan_result(&mut library, &result);
    assert_eq!(summary.relocated.len(), result.exchanged.len());
    for (to, from) in &result.exchanged {
        assert_eq!(summary.relocated.get(from).map(|m| &m.key), Some(to));
    }
    assert_eq!(
        (
            summary.moved,
            summary.added,
            summary.pruned,
            summary.updated
        ),
        (3, 0, 0, 0)
    );
    assert!(summary.needs_full_save());
    Catalogue::open(&catalogue_folder)
        .unwrap()
        .save(&CatalogUpdate::full(library))
        .unwrap();
    let reopened = Catalogue::open(&catalogue_folder)
        .unwrap()
        .load(&root)
        .unwrap()
        .catalog;
    assert_eq!(reopened.entries.len(), 3);
    for (key, date) in [
        ("Alpine.2001.mkv", 102),
        ("Birch.2002.mkv", 100),
        ("Cedar.2003.mkv", 101),
    ] {
        let row = &reopened.entries[key];
        assert_eq!(row.raw_filename(), key);
        assert_eq!(
            row.fingerprint(),
            &compute_fingerprint(&root.join(key)).unwrap()
        );
        assert_eq!(row.added_unix_secs(), date);
        assert_eq!(row.is_watched(), date == 100);
        assert_eq!(row.is_manual_match(), date == 101);
        assert_eq!(row.shelf_genre(), if date == 101 { "Mystery" } else { "" });
    }
    let next = scan_directory(request(&root, snapshot_of(&reopened)), |_| {});
    assert!(next.exchanged.is_empty());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn chained_renames_keep_history_on_the_file_through_reopening_the_catalogue() {
    use crate::Core::catalogue::{CATALOGUE_FOLDER, CatalogUpdate, Catalogue};
    let root = scratch_dir("rename-chain");
    let mut library = rotated_library(&root);
    let names = [
        "Alpine.2001.mkv",
        "Birch.2002.mkv",
        "Cedar.2003.mkv",
        "Delta.2004.mkv",
    ];
    fs::rename(root.join(names[0]), root.join(names[3])).unwrap();
    let catalogue_folder = root.join(CATALOGUE_FOLDER);
    Catalogue::open(&catalogue_folder)
        .unwrap()
        .save(&CatalogUpdate::full(library.clone()))
        .unwrap();
    let scan = scan_directory(request(&root, snapshot_of(&library)), |_| {});
    assert_eq!(scan.exchanged.len(), 3);
    for pair in names.windows(2) {
        assert_eq!(scan.exchanged[pair[1]], pair[0]);
    }
    assert!(review_still_valid(
        &scan,
        &[names[0].into()],
        &AtomicBool::new(false)
    ));
    library.entries.get_mut(names[0]).unwrap().set_watched(true);
    let summary = merge::apply_scan_result(&mut library, &scan);
    assert_eq!((summary.moved, summary.added, summary.pruned), (3, 0, 0));
    for pair in names.windows(2) {
        assert_eq!(summary.relocated[pair[0]].key, pair[1]);
    }
    assert!(summary.needs_full_save());
    Catalogue::open(&catalogue_folder)
        .unwrap()
        .save(&CatalogUpdate::full(library))
        .unwrap();
    let reopened = Catalogue::open(&catalogue_folder)
        .unwrap()
        .load(&root)
        .unwrap()
        .catalog;
    assert_eq!(reopened.entries.len(), 3);
    for (i, &name) in names[1..].iter().enumerate() {
        let row = &reopened.entries[name];
        assert_eq!(row.raw_filename(), name);
        assert_eq!(
            row.fingerprint(),
            &compute_fingerprint(&root.join(name)).unwrap()
        );
        assert_eq!(row.added_unix_secs(), 100 + i as u64);
        assert_eq!(row.is_watched(), i == 0);
        assert_eq!(row.is_manual_match(), i == 1);
        assert_eq!(row.shelf_genre(), if i == 1 { "Mystery" } else { "" });
    }
    let next = scan_directory(request(&root, snapshot_of(&reopened)), |_| {});
    assert!(next.exchanged.is_empty());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_stale_rename_chain_neither_reassigns_nor_prunes_the_missing_source() {
    let root = scratch_dir("rename-chain-interrupt");
    let mut library = rotated_library(&root);
    let (first, last) = ("Alpine.2001.mkv", "Delta.2004.mkv");
    fs::rename(root.join(first), root.join(last)).unwrap();
    let mut scan = scan_directory(request(&root, snapshot_of(&library)), |_| {});
    assert_eq!(scan.exchanged.len(), 3);
    let before = library.entries.clone();
    scan.cancelled = true;
    assert!(!merge::apply_scan_result(&mut library, &scan).changed());
    scan.cancelled = false;
    scan.walk_incomplete = true;
    assert!(!merge::apply_scan_result(&mut library, &scan).changed());
    scan.walk_incomplete = false;
    assert_eq!(library.entries, before);
    let missing = [first.to_owned()];
    let cancel = AtomicBool::new(false);
    touch(&root, first, 17);
    assert!(!review_still_valid(&scan, &missing, &cancel));
    fs::remove_file(root.join(first)).unwrap();
    assert!(review_still_valid(&scan, &missing, &cancel));
    replace_with_same_stamp(&root.join(last));
    assert!(!review_still_valid(&scan, &missing, &cancel));
    library.entries.insert(last.into(), before[first].clone());
    let occupied = library.entries.clone();
    assert!(!merge::apply_scan_result(&mut library, &scan).changed());
    assert_eq!(library.entries, occupied);
    library.entries.remove(last);
    library.entries.remove("Birch.2002.mkv");
    let remaining = library.entries.clone();
    assert!(!merge::apply_scan_result(&mut library, &scan).changed());
    assert_eq!(library.entries, remaining);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_partial_or_stale_exchange_cannot_reassign_even_one_entry() {
    let root = scratch_dir("rotation-interrupt");
    let mut library = rotated_library(&root);
    let mut result = scan_directory(request(&root, snapshot_of(&library)), |_| {});
    assert_eq!(result.exchanged.len(), 3);
    let before = library.entries.clone();
    result.cancelled = true;
    assert!(!merge::apply_scan_result(&mut library, &result).changed());
    assert_eq!(library.entries, before);
    result.cancelled = false;
    result.walk_incomplete = true;
    assert!(!merge::apply_scan_result(&mut library, &result).changed());
    assert_eq!(library.entries, before);
    result.walk_incomplete = false;
    replace_with_same_stamp(&root.join("Alpine.2001.mkv"));
    assert!(!review_still_valid(&result, &[], &AtomicBool::new(false)));
    library.entries.remove("Cedar.2003.mkv");
    let remaining = library.entries.clone();
    assert!(!merge::apply_scan_result(&mut library, &result).changed());
    assert_eq!(library.entries, remaining);
    fs::remove_dir_all(root).unwrap();
}

#[cfg(unix)]
#[test]
fn one_unreadable_exchange_member_keeps_the_whole_chain_recoverable() {
    let root = scratch_dir("rotation-offline");
    let mut library = rotated_library(&root);
    let before = library.entries.clone();
    let name = root.join("Cedar.2003.mkv");
    let away = root.join("offline.tmp");
    fs::rename(&name, &away).unwrap();
    std::os::unix::fs::symlink(root.join("unavailable"), &name).unwrap();
    let partial = scan_directory(request(&root, snapshot_of(&library)), |_| {});
    assert!(partial.exchanged.is_empty());
    assert!(before.keys().all(|key| partial.is_protected(key)));
    assert!(!merge::apply_scan_result(&mut library, &partial).changed());
    assert_eq!(library.entries, before);
    fs::remove_file(&name).unwrap();
    fs::rename(away, name).unwrap();
    let complete = scan_directory(request(&root, snapshot_of(&library)), |_| {});
    assert!(review_still_valid(&complete, &[], &AtomicBool::new(false)));
    assert_eq!(merge::apply_scan_result(&mut library, &complete).moved, 3);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn hard_links_or_unavailable_file_ids_cannot_prove_a_filename_exchange() {
    let root = scratch_dir("rotation-ambiguity");
    let library = rotated_library(&root);
    let mut snapshot = snapshot_of(&library);
    snapshot
        .get_mut("Birch.2002.mkv")
        .unwrap()
        .fingerprint
        .object = None;
    let scan = scan_directory(request(&root, snapshot), |_| {});
    assert!(scan.exchanged.is_empty());
    fs::hard_link(root.join("Cedar.2003.mkv"), root.join("Other.mkv")).unwrap();
    let scan = scan_directory(request(&root, snapshot_of(&library)), |_| {});
    assert!(scan.exchanged.is_empty());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn file_numbers_preserve_choices_when_a_directory_move_exchanges_two_names() {
    use crate::Core::catalogue::{CATALOGUE_FOLDER, CatalogUpdate, Catalogue};
    let root = scratch_dir("crossed-filenames");
    let alpha = "Before/Alpha.2001.mkv";
    let beta = "Before/Beta.2002.mkv";
    let a = touch(&root, alpha, 55);
    let b = touch(&root, beta, 55);
    let stamp = fs::metadata(&a).unwrap().modified().unwrap();
    fs::File::options()
        .write(true)
        .open(&b)
        .unwrap()
        .set_modified(stamp)
        .unwrap();
    let mut library = AxonDirectoryCatalog {
        library_root: root.to_str().unwrap().to_owned(),
        root_identity: media_identity::root_id(&root).unwrap(),
        ..Default::default()
    };
    let first = scan_directory(request(&root, ScanSnapshot::new()), |_| {});
    merge::apply_scan_result(&mut library, &first);
    let first = library.entries.get_mut(alpha).unwrap();
    first.set_manual_match(true);
    first.set_added_unix_secs(135);
    first.set_shelf_genre("Mystery".into());
    let original = *first.fingerprint();
    assert_eq!(
        original.content_stamp(),
        library.entries[beta].fingerprint().content_stamp()
    );
    let catalogue_folder = root.join(CATALOGUE_FOLDER);
    Catalogue::open(&catalogue_folder)
        .unwrap()
        .save(&CatalogUpdate::full(library))
        .unwrap();

    let new_a = "After/Beta.2002.mkv";
    let new_b = "After/Alpha.2001.mkv";
    fs::create_dir(root.join("After")).unwrap();
    fs::rename(a, root.join(new_a)).unwrap();
    fs::rename(b, root.join(new_b)).unwrap();
    let mut library = Catalogue::open(&catalogue_folder)
        .unwrap()
        .load(&root)
        .unwrap()
        .catalog;
    let scan = scan_directory(request(&root, snapshot_of(&library)), |_| {});
    assert!(review_still_valid(
        &scan,
        &[alpha.into(), beta.into()],
        &AtomicBool::new(false)
    ));
    library.entries.get_mut(beta).unwrap().set_watched(true);
    let summary = merge::apply_scan_result(&mut library, &scan);
    assert_eq!((summary.moved, summary.added, summary.pruned), (2, 0, 0));
    Catalogue::open(&catalogue_folder)
        .unwrap()
        .save(&CatalogUpdate::full(library))
        .unwrap();
    let reopened = Catalogue::open(&catalogue_folder)
        .unwrap()
        .load(&root)
        .unwrap()
        .catalog;
    let a = &reopened.entries[new_a];
    assert_eq!(*a.fingerprint(), original);
    assert!(a.is_manual_match() && !a.is_watched());
    assert_eq!(a.shelf_genre(), "Mystery");
    assert_eq!(a.added_unix_secs(), 135);
    let b = &reopened.entries[new_b];
    assert!(b.is_watched() && !b.is_manual_match());
    assert!(b.shelf_genre().is_empty());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn one_verified_move_survives_an_incomplete_group_of_equal_stamps() {
    let root = scratch_dir("partial-equal-stamps");
    let a = touch(&root, "Alpha.mkv", 67);
    let b = touch(&root, "Beta.mkv", 67);
    let stamp = fs::metadata(&a).unwrap().modified().unwrap();
    fs::File::options()
        .write(true)
        .open(&b)
        .unwrap()
        .set_modified(stamp)
        .unwrap();
    let mut library = AxonDirectoryCatalog::default();
    let first = scan_directory(request(&root, ScanSnapshot::new()), |_| {});
    merge::apply_scan_result(&mut library, &first);
    library
        .entries
        .get_mut("Beta.mkv")
        .unwrap()
        .set_watched(true);
    fs::rename(a, root.join("Alpha.previous")).unwrap();
    fs::rename(b, root.join("New Name.mkv")).unwrap();
    let scan = scan_directory(request(&root, snapshot_of(&library)), |_| {});
    assert_eq!(scan.renamed_from["New Name.mkv"], "Beta.mkv");
    let summary = merge::apply_scan_result(&mut library, &scan);
    assert_eq!((summary.moved, summary.added, summary.pruned), (1, 0, 1));
    assert!(library.entries["New Name.mkv"].is_watched());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_shared_file_number_cannot_assign_edits_between_hard_links() {
    let root = scratch_dir("ambiguous-aliases");
    let source = touch(&root, "Before/Alpha.mkv", 32);
    fs::hard_link(source, root.join("Before/Beta.mkv")).unwrap();
    let mut library = AxonDirectoryCatalog::default();
    let first = scan_directory(request(&root, ScanSnapshot::new()), |_| {});
    merge::apply_scan_result(&mut library, &first);
    library
        .entries
        .get_mut("Before/Alpha.mkv")
        .unwrap()
        .set_watched(true);
    fs::rename(root.join("Before"), root.join("After")).unwrap();
    let scan = scan_directory(request(&root, snapshot_of(&library)), |_| {});
    assert!(scan.moved.is_empty() && scan.renamed_from.is_empty());
    assert_eq!(scan.resolved.len(), 2);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn an_unambiguous_cross_volume_move_can_still_change_file_number() {
    let root = scratch_dir("cross-volume-id");
    let old = touch(&root, "Before/Alpha.mkv", 67);
    let mut library = AxonDirectoryCatalog::default();
    let first = scan_directory(request(&root, ScanSnapshot::new()), |_| {});
    merge::apply_scan_result(&mut library, &first);
    let row = library.entries.get_mut("Before/Alpha.mkv").unwrap();
    let fp = *row.fingerprint();
    let [drive, index] = fp.object.unwrap();
    row.set_fingerprint(fp.with_object(Some([drive ^ 1, index ^ 1])));
    row.set_watched(true);
    fs::rename(old, root.join("Alpha.mkv")).unwrap();
    let scan = scan_directory(request(&root, snapshot_of(&library)), |_| {});
    let summary = merge::apply_scan_result(&mut library, &scan);
    assert_eq!((summary.moved, summary.added, summary.pruned), (1, 0, 0));
    assert_eq!(*library.entries["Alpha.mkv"].fingerprint(), fp);
    assert!(library.entries["Alpha.mkv"].is_watched());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_library_on_a_fat32_drive_is_compared_without_file_numbers() {
    let root = scratch_dir("fat32");
    let films = ["Blade Runner (1982).mkv", "Alien (1979).mkv"];
    let mut library = AxonDirectoryCatalog::default();
    for (n, film) in films.iter().enumerate() {
        touch(&root, &format!("Movies/{film}"), 70 + n);
    }
    let first = scan_directory(request(&root, ScanSnapshot::new()), |_| {});
    merge::apply_scan_result(&mut library, &first);
    for (n, row) in library.entries.values_mut().enumerate() {
        let stamp = *row.fingerprint();
        let [drive, number] = stamp
            .object
            .expect("a number, as earlier versions saved it");
        row.set_fingerprint(stamp.with_object(Some([drive, number ^ 8])));
        row.set_watched(true);
        row.set_shelf_genre("Science Fiction".into());
        row.set_added_unix_secs(40 + n as u64);
        let AxonCatalogRecord::Movie {
            tmdb_id,
            last_lookup_unix_secs,
            ..
        } = row
        else {
            panic!("a film")
        };
        *tmdb_id = format!("{}", 78 + n);
        *last_lookup_unix_secs = 1_799_999_999;
    }
    media_identity::pretend_fat(&root);
    let rescan = |library: &mut AxonDirectoryCatalog| {
        let scan = scan_with_hidden(
            request(&root, snapshot_of(library)),
            HiddenSnapshot::new(),
            true,
            |_| {},
        );
        assert!(scan.without_numbers);
        let merged = crate::Core::visibility::merge_available_files(
            library,
            &mut BTreeMap::new(),
            &mut BTreeMap::new(),
            &scan,
            true,
        );
        (scan, merged)
    };
    // The first scan only drops the numbers.
    let (scan, merged) = rescan(&mut library);
    assert!(scan.resolved.is_empty() && scan.unreadable_dirs.is_empty());
    assert_eq!((merged.refreshed, merged.updated, merged.added), (2, 0, 0));
    assert!(merged.needs_full_save());
    assert!(
        library
            .entries
            .values()
            .all(|row| row.fingerprint().object.is_none())
    );
    // The next one has nothing to do.
    let (scan, merged) = rescan(&mut library);
    assert!(!merged.changed() && scan.resolved.is_empty() && scan.refreshed.is_empty());
    // Moving a file gives it another number there. It is still the same film.
    fs::create_dir(root.join("Science Fiction")).unwrap();
    for film in films {
        fs::rename(
            root.join("Movies").join(film),
            root.join("Science Fiction").join(film),
        )
        .unwrap();
    }
    let (_, merged) = rescan(&mut library);
    assert_eq!((merged.moved, merged.added, merged.pruned), (2, 0, 0));
    for (n, film) in films.iter().rev().enumerate() {
        let row = &library.entries[&format!("Science Fiction/{film}")];
        assert!(row.is_watched());
        assert_eq!(row.shelf_genre(), "Science Fiction");
        assert_eq!(row.added_unix_secs(), 40 + n as u64);
    }
    // Another file in its place still shows by its size.
    let replaced = format!("Science Fiction/{}", films[0]);
    touch(&root, &replaced, 500);
    let (scan, _) = rescan(&mut library);
    assert_eq!(
        scan.deferred_replacements.keys().collect::<Vec<_>>(),
        [&replaced],
        "resolved {:?}, refreshed {:?}",
        scan.resolved,
        scan.refreshed
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_library_that_came_to_a_fat32_drive_from_another_one_keeps_its_history() {
    let root = scratch_dir("fat32-from-elsewhere");
    touch(&root, "Movies/Alien (1979).mkv", 70);
    touch(&root, "Extras/Interview.mkv", 71);
    let mut library = AxonDirectoryCatalog::default();
    let first = scan_directory(request(&root, ScanSnapshot::new()), |_| {});
    merge::apply_scan_result(&mut library, &first);
    let row = library.entries.values_mut().next().unwrap();
    let on_ntfs = row.fingerprint().with_object(Some([0xc0ff_ee00, 7]));
    row.set_fingerprint(on_ntfs);
    row.set_watched(true);
    let mut extra = row.clone();
    extra.set_file_path(root.join("Extras/Interview.mkv").to_str().unwrap().into());
    extra.set_raw_filename("Interview.mkv".into());
    extra.set_fingerprint(
        compute_fingerprint(&root.join("Extras/Interview.mkv"))
            .unwrap()
            .with_object(Some([0xc0ff_ee00, 8])),
    );
    let mut extras = BTreeMap::from([("Extras/Interview.mkv".to_owned(), extra)]);
    media_identity::pretend_fat(&root);
    fs::rename(
        root.join("Movies/Alien (1979).mkv"),
        root.join("Alien (1979).mkv"),
    )
    .unwrap();
    let scan = scan_with_hidden(
        request(&root, snapshot_of(&library)),
        hidden_snapshot(&extras),
        true,
        |_| {},
    );
    let merged = crate::Core::visibility::merge_available_files(
        &mut library,
        &mut BTreeMap::new(),
        &mut extras,
        &scan,
        true,
    );
    assert_eq!((merged.moved, merged.added, merged.pruned), (1, 0, 0));
    let row = &library.entries["Alien (1979).mkv"];
    assert!(row.is_watched());
    assert_eq!(row.fingerprint().object, None);
    assert_eq!(extras.values().next().unwrap().fingerprint().object, None);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn extra_folder_round_trip_preserves_order_and_history_across_read_windows() {
    use crate::Core::merge::{apply_reviewed_scan, apply_scan_result};
    let root = scratch_dir("extra-read-windows");
    let count = 259;
    for i in 0..count {
        touch(&root, &format!("Films/Film.{i:03}.mkv"), i + 1);
    }
    let mut catalog = AxonDirectoryCatalog::default();
    apply_scan_result(
        &mut catalog,
        &scan_directory(request(&root, ScanSnapshot::new()), |_| {}),
    );
    assert_eq!(catalog.entries.len(), count);
    for (i, row) in catalog.entries.values_mut().enumerate() {
        row.set_added_unix_secs(i as u64 + 7);
        row.set_watched(i % 2 == 0);
    }
    fs::rename(root.join("Films"), root.join("Extras")).unwrap();
    let mut hidden = BTreeMap::new();
    let req = request(&root, snapshot_of(&catalog));
    let scan = |workers| {
        let mut result = ScanResult {
            folder: root.clone(),
            filtered_keys: (0..count)
                .map(|i| format!("Extras/Film.{i:03}.mkv"))
                .collect(),
            ..ScanResult::default()
        };
        moves_into_extras(&req, &HiddenSnapshot::new(), true, &mut result, workers);
        result
    };
    let review = scan(8);
    assert_eq!(review.moved.len(), count);
    assert_eq!(review.moved, scan(1).moved);
    assert!(review.moved.windows(2).all(|w| w[0].to < w[1].to));
    req.cancel.store(true, Ordering::Relaxed);
    assert!(scan(8).moved.is_empty());
    assert_eq!(
        apply_reviewed_scan(&mut catalog, &review, &mut hidden, true).moved,
        count
    );
    assert!(catalog.entries.is_empty());
    fs::rename(root.join("Extras"), root.join("Films")).unwrap();
    touch(&root, "Extras/Film.258.mkv", 500);
    let back = scan_with_hidden(
        request(&root, snapshot_of(&catalog)),
        hidden_snapshot(&hidden),
        true,
        |_| {},
    );
    assert_eq!(back.hidden_sources.len(), count);
    assert!(back.reused_hidden_paths.contains_key("Extras/Film.258.mkv"));
    let keys: Vec<_> = hidden.keys().cloned().collect();
    assert!(review_still_valid(&back, &keys, &AtomicBool::new(false)));
    assert_eq!(
        apply_reviewed_scan(&mut catalog, &back, &mut hidden, true).moved,
        count
    );
    assert!(hidden.is_empty());
    for i in 0..count {
        let row = &catalog.entries[&format!("Films/Film.{i:03}.mkv")];
        assert_eq!(row.added_unix_secs(), i as u64 + 7);
        assert_eq!(row.is_watched(), i % 2 == 0);
    }
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn hidden_aliases_across_windows_veto_history_even_when_other_moves_are_deferred() {
    let template = sweetpea_episode(Path::new("Episode.mkv"), 1, "", 0);
    let mut hidden = BTreeMap::new();
    let mut resolved = Vec::new();
    for i in 0..parallel::ROW_BATCH + 2 {
        let mut row = template.clone();
        row.set_fingerprint(FileFingerprint {
            modified_unix_secs: 1,
            object: Some([4, i as u64]),
            ..FileFingerprint::default()
        });
        row.set_added_unix_secs(i as u64 + 1);
        hidden.insert(format!("Extras/Film.{i:04}.mkv"), row.clone());
        resolved.push((format!("Film.{i:04}.mkv"), row));
    }
    // Both aliases occur after the first window. One duplicates an
    // owner, the other duplicates a destination.
    hidden.insert("Extras/Z.mkv".into(), resolved[0].1.clone());
    resolved.push(("Z.mkv".into(), resolved[1].1.clone()));
    let snapshot = hidden_snapshot(&hidden);
    assert_eq!(snapshot.len(), hidden.len());
    for (key, row) in &hidden {
        assert_eq!(snapshot[key], (*row.fingerprint(), row.added_unix_secs()));
    }
    let req = request(Path::new("."), ScanSnapshot::new());
    for (workers, cancelled) in [(1, false), (8, true)] {
        let mut result = ScanResult {
            resolved: resolved.clone(),
            ..ScanResult::default()
        };
        req.cancel.store(cancelled, Ordering::Relaxed);
        moves_from_extras(&req, &snapshot, cancelled, &mut result, workers);
        assert!(result.hidden_sources.is_empty() && result.renamed_from.is_empty());
        let keys: Vec<_> = result
            .resolved
            .iter()
            .map(|(key, _)| key.as_str())
            .collect();
        assert_eq!(keys, ["Film.0000.mkv", "Film.0001.mkv", "Z.mkv"]);
    }
}

#[test]
fn a_late_duplicate_file_number_vetoes_an_earlier_pair_in_a_large_move() {
    let mut catalog = AxonDirectoryCatalog::default();
    let mut row = sweetpea_episode(Path::new("Episode.mkv"), 1, "", 0);
    let count = parallel::ROW_BATCH + 3;
    for i in 0..count {
        row.set_fingerprint(FileFingerprint {
            modified_unix_secs: 1,
            object: Some([4, i as u64]),
            ..FileFingerprint::default()
        });
        catalog
            .entries
            .insert(format!("Old/Film.{i:04}.mkv"), row.clone());
    }
    let snapshot = snapshot_of(&catalog);
    let old: Vec<_> = snapshot.keys().collect();
    let new: Vec<_> = (0..count).map(|i| format!("New/Film.{i:04}.mkv")).collect();
    let stamp = snapshot[old[0]].fingerprint.content_stamp();
    let mut observed: HashMap<_, _> = new
        .iter()
        .zip(&old)
        .map(|(to, &from)| (to.as_str(), Some(snapshot[from].fingerprint)))
        .collect();
    observed.insert(new[count - 1].as_str(), Some(snapshot[old[0]].fingerprint));
    let pairs = identify_moves(
        &HashMap::from([(stamp, old.clone())]),
        HashMap::from([(stamp, new.iter().collect())]),
        &snapshot,
        &observed,
        HashSet::new(),
    );
    assert_eq!(pairs.len(), count - 2);
    assert!(!pairs.contains_key(new[0].as_str()));
    assert!(!pairs.contains_key(new[count - 1].as_str()));
    for i in 1..count - 1 {
        assert_eq!(pairs[new[i].as_str()], old[i]);
    }
}

#[test]
fn reviewed_round_trip_through_extras_keeps_the_original_history() {
    use crate::Core::merge::{apply_reviewed_scan, apply_scan_result};
    let root = scratch_dir("extras-round-trip");
    let from = "Movie.mkv";
    let to = "Extras/Movie.mkv";
    let original = touch(&root, from, 43);
    touch(&root, "Extras/Unrelated.mkv", 99);
    let after = root.join(to);
    let mut catalog = AxonDirectoryCatalog::default();
    apply_scan_result(
        &mut catalog,
        &scan_directory(request(&root, ScanSnapshot::new()), |_| {}),
    );
    assert_eq!(catalog.entries.len(), 1);
    catalog
        .entries
        .get_mut(from)
        .unwrap()
        .set_added_unix_secs(123);
    let mut hidden = BTreeMap::new();
    let scan = |c: &AxonDirectoryCatalog, h: &BTreeMap<String, AxonCatalogRecord>, verified| {
        scan_with_hidden(
            request(&root, snapshot_of(c)),
            hidden_snapshot(h),
            verified,
            |_| {},
        )
    };
    fs::rename(&original, &after).unwrap();
    let unknown = scan(&catalog, &hidden, false);
    assert!(unknown.moved.is_empty() && !unknown.can_remove(from));
    let mut review = scan(&catalog, &hidden, true);
    assert_eq!(review.moved.len(), 1);
    assert_eq!(review.moved[0].to, to);
    assert!(review.resolved.is_empty());
    assert!(!apply_reviewed_scan(&mut catalog, &review, &mut hidden, false).changed());
    review.cancelled = true;
    assert!(!apply_reviewed_scan(&mut catalog, &review, &mut hidden, true).changed());
    review.cancelled = false;
    review.walk_incomplete = true;
    assert!(!apply_reviewed_scan(&mut catalog, &review, &mut hidden, true).changed());
    review.walk_incomplete = false;
    assert!(hidden.is_empty() && catalog.entries.contains_key(from));
    let cancel = AtomicBool::new(false);
    let missing = [from.to_string()];
    let alias = root.join("Extras/alias.mkv");
    fs::hard_link(&after, &alias).unwrap();
    assert!(!review_still_valid(&review, &missing, &cancel));
    let ambiguous = scan(&catalog, &hidden, true);
    assert!(ambiguous.moved.is_empty() && !ambiguous.can_remove(from));
    fs::remove_file(alias).unwrap();
    let hold = root.join("hold.tmp");
    fs::rename(&after, &hold).unwrap();
    touch(&root, to, 44);
    assert!(!review_still_valid(&review, &missing, &cancel));
    fs::remove_file(&after).unwrap();
    fs::rename(&hold, &after).unwrap();
    assert!(review_still_valid(&review, &missing, &cancel));
    catalog.entries.get_mut(from).unwrap().set_watched(true);
    let summary = apply_reviewed_scan(&mut catalog, &review, &mut hidden, true);
    assert_eq!((summary.moved, summary.added, summary.pruned), (1, 0, 0));
    assert!(summary.needs_full_save() && catalog.entries.is_empty());
    assert_eq!(summary.relocated[from].key, to);
    assert_eq!(hidden.len(), 1);
    assert!(hidden[to].is_watched());
    assert_eq!(hidden[to].added_unix_secs(), 123);
    fs::rename(&after, &original).unwrap();
    let back = scan(&catalog, &hidden, true);
    assert!(review_still_valid(&back, &[to.to_string()], &cancel));
    let summary = apply_reviewed_scan(&mut catalog, &back, &mut hidden, true);
    assert_eq!((summary.moved, summary.added, summary.pruned), (1, 0, 0));
    assert!(hidden.is_empty() && catalog.entries.len() == 1);
    assert!(catalog.entries[from].is_watched());
    assert_eq!(catalog.entries[from].added_unix_secs(), 123);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_reused_hidden_name_keeps_history_on_the_reviewed_visible_file() {
    use crate::Core::merge::{apply_reviewed_scan, apply_scan_result};
    for visible_neighbour in [false, true] {
        let root = scratch_dir("extra-replaced");
        let from = "Extras/Movie.mkv";
        let to = "Movie.mkv";
        let original = touch(&root, from, 53);
        if visible_neighbour {
            touch(&root, "Other.mkv", 97);
        }
        let mut req = request(&root, ScanSnapshot::new());
        req.ignore_samples = false;
        let mut catalog = AxonDirectoryCatalog::default();
        apply_scan_result(&mut catalog, &scan_directory(req, |_| {}));
        let mut record = catalog.entries.remove(from).unwrap();
        record.set_added_unix_secs(123);
        record.set_watched(true);
        let mut hidden = BTreeMap::from([(from.to_owned(), record)]);
        let path = root.join(to);
        let modified = fs::metadata(&original).unwrap().modified().unwrap();
        fs::rename(&original, &path).unwrap();
        touch(&root, from, 53);
        fs::File::options()
            .write(true)
            .open(&original)
            .unwrap()
            .set_modified(modified)
            .unwrap();
        let scan = |c: &AxonDirectoryCatalog, h: &BTreeMap<String, AxonCatalogRecord>| {
            scan_with_hidden(
                request(&root, snapshot_of(c)),
                hidden_snapshot(h),
                true,
                |_| {},
            )
        };
        let missing = [from.to_string()];
        let cancel = AtomicBool::new(false);
        let first = scan(&catalog, &hidden);
        assert_eq!(first.renamed_from[to], from);
        assert!(first.can_remove(from));
        assert_eq!(
            first.reused_hidden_paths[from],
            compute_fingerprint(&original).unwrap()
        );
        assert!(review_still_valid(&first, &missing, &cancel));
        assert!(!apply_reviewed_scan(&mut catalog, &first, &mut hidden, false).changed());
        assert!(hidden[from].is_watched() && !catalog.entries.contains_key(to));
        // The replacement can itself be replaced while the review is open.
        replace_with_same_stamp(&original);
        assert!(!review_still_valid(&first, &missing, &cancel));
        let second = scan(&catalog, &hidden);
        assert!(review_still_valid(&second, &missing, &cancel));
        let summary = apply_reviewed_scan(&mut catalog, &second, &mut hidden, true);
        assert_eq!((summary.moved, summary.added, summary.pruned), (1, 0, 0));
        assert!(hidden.is_empty() && !catalog.entries.contains_key(from));
        assert_eq!(catalog.entries[to].added_unix_secs(), 123);
        assert!(catalog.entries[to].is_watched());
        assert_eq!(
            *catalog.entries[to].fingerprint(),
            compute_fingerprint(&path).unwrap()
        );
        assert!(original.is_file());
        fs::remove_dir_all(root).unwrap();
    }
}

#[test]
fn a_visible_hard_link_to_a_hidden_video_is_listed_without_taking_its_history() {
    use crate::Core::merge::{apply_reviewed_scan, apply_scan_result};
    let root = scratch_dir("extra-alias");
    let from = "Extras/Movie.mkv";
    let to = "Movie.mkv";
    let original = touch(&root, from, 53);
    touch(&root, "Other.mkv", 97);
    let mut req = request(&root, ScanSnapshot::new());
    req.ignore_samples = false;
    let mut catalog = AxonDirectoryCatalog::default();
    apply_scan_result(&mut catalog, &scan_directory(req, |_| {}));
    let mut record = catalog.entries.remove(from).unwrap();
    record.set_added_unix_secs(123);
    record.set_watched(true);
    let mut hidden = BTreeMap::from([(from.to_owned(), record)]);
    fs::hard_link(original, root.join(to)).unwrap();
    let result = scan_with_hidden(
        request(&root, snapshot_of(&catalog)),
        hidden_snapshot(&hidden),
        true,
        |_| {},
    );
    assert!(result.filtered_keys.contains(from) && !result.can_remove(from));
    assert!(result.hidden_sources.is_empty() && result.reused_hidden_paths.is_empty());
    let summary = apply_reviewed_scan(&mut catalog, &result, &mut hidden, false);
    assert_eq!((summary.moved, summary.added, summary.pruned), (0, 1, 0));
    assert!(!catalog.entries[to].is_watched());
    assert_ne!(catalog.entries[to].added_unix_secs(), 123);
    assert!(hidden[from].is_watched());
    assert_eq!(hidden[from].added_unix_secs(), 123);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_hidden_extra_can_move_out_of_a_directory_replaced_by_a_regular_file() {
    let root = scratch_dir("hidden-parent");
    let from = "Extras/Movie.mkv";
    let to = "Movie.mkv";
    let before = touch(&root, from, 27);
    let mut req = request(&root, ScanSnapshot::new());
    req.ignore_samples = false;
    let mut catalog = AxonDirectoryCatalog::default();
    merge::apply_scan_result(&mut catalog, &scan_directory(req, |_| {}));
    let mut hidden = std::mem::take(&mut catalog.entries);
    hidden.get_mut(from).unwrap().set_added_unix_secs(123);
    fs::rename(before, root.join(to)).unwrap();
    fs::remove_dir(root.join("Extras")).unwrap();
    fs::write(root.join("Extras"), b"ordinary file").unwrap();
    let review = scan_with_hidden(
        request(&root, ScanSnapshot::new()),
        hidden_snapshot(&hidden),
        true,
        |_| {},
    );
    assert_eq!(review.renamed_from[to], from);
    assert!(review_still_valid(
        &review,
        &[from.to_owned()],
        &AtomicBool::new(false)
    ));
    let summary = merge::apply_reviewed_scan(&mut catalog, &review, &mut hidden, true);
    assert_eq!((summary.moved, summary.added), (1, 0));
    assert_eq!(catalog.entries[to].added_unix_secs(), 123);
    assert!(hidden.is_empty());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_hidden_rename_waits_for_a_verifiable_old_path_and_keeps_its_date() {
    use crate::Core::merge::{apply_reviewed_scan, apply_scan_result};
    let root = scratch_dir("hidden-old-path");
    let from = "Extras/Movie.mkv";
    let to = "Movie.mkv";
    let old = touch(&root, from, 27);
    let mut req = request(&root, ScanSnapshot::new());
    req.ignore_samples = false;
    let mut catalog = AxonDirectoryCatalog::default();
    apply_scan_result(&mut catalog, &scan_directory(req, |_| {}));
    let mut hidden = std::mem::take(&mut catalog.entries);
    let original = hidden.get_mut(from).unwrap();
    original.set_added_unix_secs(123);
    original.set_watched(true);
    fs::rename(&old, root.join(to)).unwrap();
    let scan = || {
        scan_with_hidden(
            request(&root, ScanSnapshot::new()),
            hidden_snapshot(&hidden),
            true,
            |_| {},
        )
    };

    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(root.join("missing"), &old).unwrap();
        let pending = scan();
        assert!(pending.resolved.is_empty() && pending.hidden_sources.is_empty());
        fs::remove_file(&old).unwrap();
    }

    fs::create_dir(&old).unwrap();
    let review = scan();
    let missing = [from.to_owned()];
    let cancel = AtomicBool::new(false);
    assert_eq!(review.renamed_from[to], from);
    assert!(review_still_valid(&review, &missing, &cancel));
    // A regular file appearing in place of that directory requires a new review.
    fs::remove_dir(&old).unwrap();
    touch(&root, from, 73);
    assert!(!review_still_valid(&review, &missing, &cancel));
    fs::remove_file(&old).unwrap();
    fs::create_dir(&old).unwrap();
    let ready = scan();
    assert!(review_still_valid(&ready, &missing, &cancel));
    let summary = apply_reviewed_scan(&mut catalog, &ready, &mut hidden, true);
    assert_eq!((summary.moved, summary.added, summary.pruned), (1, 0, 0));
    assert!(hidden.is_empty() && catalog.entries[to].is_watched());
    assert_eq!(catalog.entries[to].added_unix_secs(), 123);
    let again = scan_directory(request(&root, snapshot_of(&catalog)), |_| {});
    assert!(!apply_scan_result(&mut catalog, &again).changed());
    assert_eq!(catalog.entries[to].added_unix_secs(), 123);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_hidden_extra_needs_a_unique_reviewed_rename_to_recover_its_added_date() {
    use crate::Core::merge::{apply_reviewed_scan, apply_scan_result};
    let root = scratch_dir("hidden-rename");
    let from = "Movie-sample.mkv";
    let to = "Movie.mkv";
    let other = "Other-sample.mkv";
    let before = touch(&root, from, 20);
    let separate = touch(&root, other, 41);
    let mut req = request(&root, ScanSnapshot::new());
    req.ignore_samples = false;
    let mut catalog = AxonDirectoryCatalog::default();
    apply_scan_result(&mut catalog, &scan_directory(req, |_| {}));
    let mut hidden = std::mem::take(&mut catalog.entries);
    hidden.get_mut(from).unwrap().set_added_unix_secs(42);
    let after = root.join(to);
    fs::remove_file(separate).unwrap();
    fs::rename(&before, &after).unwrap();
    let scan = |hidden: &BTreeMap<String, AxonCatalogRecord>, verified| {
        scan_with_hidden(
            request(&root, ScanSnapshot::new()),
            hidden_snapshot(hidden),
            verified,
            |_| {},
        )
    };
    assert!(scan(&hidden, false).resolved.is_empty());
    let mut ambiguous = hidden.clone();
    ambiguous.insert(other.into(), hidden[from].clone());
    assert!(scan(&ambiguous, true).hidden_sources.is_empty());
    fs::hard_link(&after, &before).unwrap();
    let copy = scan(&hidden, true);
    assert!(copy.hidden_sources.is_empty());
    assert_ne!(copy.resolved[0].1.added_unix_secs(), 42);
    fs::remove_file(&before).unwrap();
    let mut review = scan(&hidden, true);
    assert_eq!(review.hidden_sources, BTreeSet::from([from.to_owned()]));
    assert_eq!(review.renamed_from[to], from);
    assert_eq!(review.resolved[0].1.added_unix_secs(), 42);
    let missing = [from.to_owned()];
    let cancel = AtomicBool::new(false);
    let alias = root.join("alias.txt");
    fs::hard_link(&after, &alias).unwrap();
    assert!(!review_still_valid(&review, &missing, &cancel));
    fs::remove_file(alias).unwrap();
    assert!(review_still_valid(&review, &missing, &cancel));
    assert!(!apply_reviewed_scan(&mut catalog, &review, &mut hidden, false).changed());
    review.walk_incomplete = true;
    assert!(!apply_reviewed_scan(&mut catalog, &review, &mut hidden, true).changed());
    review.walk_incomplete = false;
    review.cancelled = true;
    assert!(!apply_reviewed_scan(&mut catalog, &review, &mut hidden, true).changed());
    review.cancelled = false;
    assert!(catalog.entries.is_empty() && hidden.len() == 2);
    hidden.get_mut(from).unwrap().set_watched(true);
    let summary = apply_reviewed_scan(&mut catalog, &review, &mut hidden, true);
    assert_eq!((summary.moved, summary.added, summary.pruned), (1, 0, 0));
    assert!(catalog.entries[to].is_watched());
    assert_eq!(catalog.entries[to].added_unix_secs(), 42);
    assert!(hidden.len() == 1 && hidden.contains_key(other));
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_folder_move_with_identical_fingerprints_preserves_each_movies_edits() {
    let dir = scratch_dir("equal-fingerprints");
    let first = touch(&dir, "Before/Alpha.2001.mkv", 50);
    let second = touch(&dir, "Before/Beta.2002.mkv", 50);
    let modified = fs::metadata(&first).unwrap().modified().unwrap();
    fs::OpenOptions::new()
        .write(true)
        .open(&second)
        .unwrap()
        .set_modified(modified)
        .unwrap();
    assert_eq!(
        compute_fingerprint(&first).unwrap().content_stamp(),
        compute_fingerprint(&second).unwrap().content_stamp()
    );
    let mut catalog = AxonDirectoryCatalog::default();
    let initial = scan_directory(request(&dir, snapshot_of(&catalog)), |_| {});
    merge::apply_scan_result(&mut catalog, &initial);
    let alpha = catalog.entries.get_mut("Before/Alpha.2001.mkv").unwrap();
    alpha.set_manual_match(true);
    alpha.set_shelf_genre("Western".into());
    alpha.set_added_unix_secs(42);

    fs::rename(dir.join("Before"), dir.join("After")).unwrap();
    let scan = scan_directory(request(&dir, snapshot_of(&catalog)), |_| {});
    catalog
        .entries
        .get_mut("Before/Beta.2002.mkv")
        .unwrap()
        .set_watched(true);
    let summary = merge::apply_scan_result(&mut catalog, &scan);
    assert_eq!((summary.moved, summary.added, summary.pruned), (2, 0, 0));
    let alpha = &catalog.entries["After/Alpha.2001.mkv"];
    assert!(alpha.is_manual_match() && !alpha.is_watched());
    assert_eq!(alpha.shelf_genre(), "Western");
    assert_eq!(alpha.added_unix_secs(), 42);
    let beta = &catalog.entries["After/Beta.2002.mkv"];
    assert!(!beta.is_manual_match() && beta.is_watched());
    assert!(beta.shelf_genre().is_empty());
    let again = scan_directory(request(&dir, snapshot_of(&catalog)), |_| {});
    assert!(!merge::apply_scan_result(&mut catalog, &again).changed());
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn moving_a_show_with_identical_files_keeps_season_edits_separate() {
    let dir = scratch_dir("moved-seasons");
    let one = "Season 01/01 - Pilot.mkv";
    let two = "Season 02/01 - Pilot.mkv";
    let first = touch(&dir, &format!("Before/Show/{one}"), 50);
    let second = touch(&dir, &format!("Before/Show/{two}"), 50);
    let modified = fs::metadata(&first).unwrap().modified().unwrap();
    fs::OpenOptions::new()
        .write(true)
        .open(&second)
        .unwrap()
        .set_modified(modified)
        .unwrap();
    let mut catalog = AxonDirectoryCatalog::default();
    let initial = scan_directory(request(&dir, snapshot_of(&catalog)), |_| {});
    merge::apply_scan_result(&mut catalog, &initial);
    catalog
        .entries
        .get_mut(&format!("Before/Show/{one}"))
        .unwrap()
        .set_manual_match(true);
    catalog
        .entries
        .get_mut(&format!("Before/Show/{two}"))
        .unwrap()
        .set_watched(true);
    fs::rename(dir.join("Before"), dir.join("After")).unwrap();
    let scan = scan_directory(request(&dir, snapshot_of(&catalog)), |_| {});
    let summary = merge::apply_scan_result(&mut catalog, &scan);
    assert_eq!((summary.moved, summary.added, summary.pruned), (2, 0, 0));
    let a = &catalog.entries[&format!("After/Show/{one}")];
    let b = &catalog.entries[&format!("After/Show/{two}")];
    assert!(a.is_manual_match() && !a.is_watched());
    assert!(!b.is_manual_match() && b.is_watched());
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_verified_episode_move_between_drives_keeps_a_recent_miss() {
    let root = scratch_dir("episode-move-volume");
    let from = "Bay/Bay.S02E01.mkv";
    let to = "Bay/Season 2/Bay.S02E01.mkv";
    let old = touch(&root, from, 65);
    let mut library = AxonDirectoryCatalog::default();
    let first = scan_directory(request(&root, ScanSnapshot::new()), |_| {});
    merge::apply_scan_result(&mut library, &first);
    let row = library.entries.get_mut(from).unwrap();
    let fp = *row.fingerprint();
    let [drive, index] = fp.object.unwrap();
    row.set_fingerprint(fp.with_object(Some([drive ^ 1, index ^ 1])));
    let AxonCatalogRecord::TvSeriesEpisode {
        last_lookup_unix_secs,
        ..
    } = row
    else {
        panic!("Expected an episode");
    };
    let last = first.started_unix_secs - 60;
    *last_lookup_unix_secs = last;
    fs::create_dir_all(root.join("Bay/Season 2")).unwrap();
    fs::rename(old, root.join(to)).unwrap();
    let scan = scan_directory(request(&root, snapshot_of(&library)), |_| {});
    let summary = merge::apply_scan_result(&mut library, &scan);
    assert_eq!(summary.relocated[from].key, to);
    assert_eq!(*library.entries[to].fingerprint(), fp);
    assert_eq!(library.entries[to].last_lookup_unix_secs(), last);
    let (base, seen) = test_server::serve(vec![]);
    let again = scan_with(
        request(&root, snapshot_of(&library)),
        local_omdb(&base),
        |_| {},
    );
    assert!(seen.lock().unwrap().is_empty());
    assert!(!merge::apply_scan_result(&mut library, &again).changed());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn moving_an_unmatched_movie_honours_the_lookup_schedule_and_live_choices() {
    let dir = scratch_dir("moved-film-retry");
    let from = "Birthday.2008.mkv";
    let to = "Movies/Birthday.2008.mkv";
    let original = touch(&dir, from, 63);
    let mut initial = AxonDirectoryCatalog::default();
    let first = scan_directory(request(&dir, snapshot_of(&initial)), |_| {});
    merge::apply_scan_result(&mut initial, &first);
    let now = first.started_unix_secs;
    fs::create_dir_all(dir.join("Movies")).unwrap();
    fs::rename(original, dir.join(to)).unwrap();
    for (last, key_added, expected) in [
        (0, 0, true),
        (now - 60, 0, false),
        (now - UNMATCHED_RETRY_SECS, 0, true),
        (now - 60, now - 1, true),
    ] {
        let mut catalog = initial.clone();
        let old = catalog.entries.get_mut(from).unwrap();
        let AxonCatalogRecord::Movie {
            last_lookup_unix_secs,
            ..
        } = old
        else {
            panic!("Expected a movie");
        };
        *last_lookup_unix_secs = last;
        old.set_added_unix_secs(101);
        let (base, seen) = test_server::serve(vec![(
            "GET",
            "t=Birthday",
            200,
            r#"{"Title":"Birthday","Year":"2008","imdbID":"tt1234567","Type":"movie","Runtime":"90 min","Response":"True"}"#.into(),
        )]);
        let mut req = request(&dir, snapshot_of(&catalog));
        req.omdb_key_added_unix_secs = key_added;
        let scan = scan_with(req, local_omdb(&base), |_| {});
        assert_eq!(seen.lock().unwrap().len(), usize::from(expected));
        assert_eq!(scan.fetched_count, usize::from(expected));
        assert!(review_still_valid(&scan, &[], &AtomicBool::new(false)));
        let live = catalog.entries.get_mut(from).unwrap();
        live.set_watched(true);
        live.set_shelf_genre("Mystery".into());
        let summary = merge::apply_scan_result(&mut catalog, &scan);
        assert_eq!((summary.moved, summary.added, summary.pruned), (1, 0, 0));
        assert_eq!(summary.relocated[from].key, to);
        assert_eq!(catalog.entries.len(), 1);
        let current = &catalog.entries[to];
        assert!(current.is_watched());
        assert_eq!(current.shelf_genre(), "Mystery");
        assert_eq!(current.added_unix_secs(), 101);
        assert_eq!(current.has_match(), expected);
        assert_eq!(
            current.last_lookup_unix_secs(),
            if expected { now } else { last }
        );
        if expected {
            assert_eq!(current.title_imdb_id(), "tt1234567");
        }
    }
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn moving_an_unmatched_episode_between_layouts_honours_the_lookup_schedule() {
    let dir = scratch_dir("episode-layout-retry");
    let flat = "Sweetpea/Sweetpea.S01E01.mkv";
    let nested = "Sweetpea/Season 01/Sweetpea.S01E01.mkv";
    touch(&dir, flat, 63);
    fs::create_dir_all(dir.join("Sweetpea/Season 01")).unwrap();
    let mut catalog = AxonDirectoryCatalog::default();
    let first = scan_directory(request(&dir, snapshot_of(&catalog)), |_| {});
    merge::apply_scan_result(&mut catalog, &first);
    let row = catalog.entries.get_mut(flat).unwrap();
    row.set_watched(true);
    row.set_shelf_genre("Mystery".into());
    row.set_added_unix_secs(123);
    let AxonCatalogRecord::TvSeriesEpisode {
        last_lookup_unix_secs,
        ..
    } = row
    else {
        panic!("Expected an episode");
    };
    *last_lookup_unix_secs = first.started_unix_secs - 60;

    let (base, seen) = test_server::serve(vec![
        ("GET", "t=Sweetpea", 401, r#"{"Response":"False","Error":"Invalid API key!"}"#.into()),
        ("GET", "t=Sweetpea", 200, r#"{"Title":"Sweetpea","Year":"2024","Type":"series","totalSeasons":"1","imdbID":"tt1000001","Response":"True"}"#.into()),
        ("GET", "Season=1&Episode=1", 200, r#"{"Type":"episode","Title":"First Light","Season":"1","Episode":"1","seriesID":"tt1000001","imdbID":"tt1000111","imdbRating":"7.9","Response":"True"}"#.into()),
    ]);
    // A recent miss stays cached. Adding a key triggers a lookup on
    // the reverse move, and a failed request leaves it due next time.
    for (from, to, new_key, calls) in [
        (flat, nested, false, 0),
        (nested, flat, true, 1),
        (flat, nested, true, 3),
    ] {
        fs::rename(dir.join(from), dir.join(to)).unwrap();
        let mut req = request(&dir, snapshot_of(&catalog));
        if new_key {
            req.omdb_key_added_unix_secs = req.now - 1;
        }
        let scan = scan_with(req, local_omdb(&base), |_| {});
        assert_eq!(seen.lock().unwrap().len(), calls);
        assert_eq!(scan.pending_lookups, usize::from(calls == 1));
        let summary = merge::apply_scan_result(&mut catalog, &scan);
        assert_eq!(summary.relocated[from].key, to);
        assert_eq!(catalog.entries.len(), 1);
        let saved = &catalog.entries[to];
        assert!(saved.is_watched());
        assert_eq!(saved.shelf_genre(), "Mystery");
        assert_eq!(saved.added_unix_secs(), 123);
        assert_eq!(saved.has_match(), calls == 3);
    }
    assert_eq!(catalog.entries[nested].title_imdb_id(), "tt1000111");
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn changed_season_folders_retry_automatic_matches_but_keep_manual_ones() {
    let dir = scratch_dir("corrected-season");
    let mut catalog = AxonDirectoryCatalog::default();
    for number in 1..=2 {
        let name = format!("Sweetpea/Season 01/0{number} - Pilot.mkv");
        let path = touch(&dir, &name, number as usize * 50);
        let mut record = sweetpea_episode(&path, number, "", 1234);
        record.set_manual_match(number == 2);
        catalog.entries.insert(name, record);
    }
    fs::rename(
        dir.join("Sweetpea/Season 01"),
        dir.join("Sweetpea/Season 02"),
    )
    .unwrap();
    let scan = scan_directory(request(&dir, snapshot_of(&catalog)), |_| {});
    assert_eq!(scan.renamed_from.len(), 1);
    assert_eq!(scan.resolved[0].1.episode_numbers(), Some((Some(2), 1)));
    let summary = merge::apply_scan_result(&mut catalog, &scan);
    assert_eq!(summary.moved, 2);
    // With no keys available the old metadata stays until the next online lookup.
    let auto = &catalog.entries["Sweetpea/Season 02/01 - Pilot.mkv"];
    assert!(auto.has_match() && auto.is_watched());
    assert_eq!(auto.last_lookup_unix_secs(), 0);
    let manual = &catalog.entries["Sweetpea/Season 02/02 - Pilot.mkv"];
    assert!(manual.is_manual_match());
    assert_eq!(manual.last_lookup_unix_secs(), 1234);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn review_distinguishes_a_replaced_directory_from_an_unreadable_parent() {
    let dir = scratch_dir("replaced-parent");
    let key = "Season/01.mkv";
    touch(&dir, key, 50);
    let mut catalog = AxonDirectoryCatalog::default();
    let initial = scan_directory(request(&dir, snapshot_of(&catalog)), |_| {});
    merge::apply_scan_result(&mut catalog, &initial);
    fs::rename(dir.join("Season"), dir.join("Renamed")).unwrap();
    let replacement = touch(&dir, "Season", 20);
    let scan = scan_directory(request(&dir, snapshot_of(&catalog)), |_| {});
    let missing = [key.to_string()];
    assert!(review_still_valid(&scan, &missing, &AtomicBool::new(false)));
    fs::remove_file(replacement).unwrap();
    touch(&dir, key, 100);
    assert!(!review_still_valid(
        &scan,
        &missing,
        &AtomicBool::new(false)
    ));
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn duplicate_fingerprints_with_partial_or_ambiguous_names_stay_unpaired() {
    let fp = FileFingerprint {
        size_bytes: 50,
        modified_unix_secs: 42,
        ..Default::default()
    };
    let old = ["Old/A.mkv".to_owned(), "Old/B.mkv".to_owned()];
    let missing = HashMap::from([(fp, old.iter().collect::<Vec<_>>())]);
    for names in [
        vec!["New/A.mkv"],
        vec!["New/A.mkv", "New/C.mkv"],
        vec!["First/A.mkv", "Second/A.mkv"],
        vec!["First/A.mkv", "Second/B.mkv"],
        vec!["New/A.mkv", "New/B.mkv", "New/C.mkv"],
    ] {
        let new: Vec<_> = names.iter().map(|key| key.to_string()).collect();
        let destinations = HashMap::from([(fp, new.iter().collect())]);
        assert!(pair_moves(&missing, destinations).is_empty(), "{names:?}");
    }
}

#[test]
fn correcting_both_show_folder_and_filename_keeps_the_local_shelf() {
    let dir = scratch_dir("show-and-file");
    let old = "North Vale/North.Vale.S01E01.mkv";
    let new = "North Valley/North.Valley.S01E01.mkv";
    touch(&dir, old, 50);
    let mut catalog = AxonDirectoryCatalog::default();
    let initial = scan_directory(request(&dir, snapshot_of(&catalog)), |_| {});
    merge::apply_scan_result(&mut catalog, &initial);
    fs::create_dir(dir.join("North Valley")).unwrap();
    fs::rename(dir.join(old), dir.join(new)).unwrap();
    let scan = scan_directory(request(&dir, snapshot_of(&catalog)), |_| {});
    catalog
        .entries
        .get_mut(old)
        .unwrap()
        .set_shelf_genre("Mystery".into());
    let summary = merge::apply_scan_result(&mut catalog, &scan);
    assert_eq!((summary.moved, summary.pruned), (1, 0));
    let moved = &catalog.entries[new];
    assert!(
        matches!(moved, AxonCatalogRecord::TvSeriesEpisode { show_name, .. }
        if show_name == "North Valley")
    );
    assert_eq!(moved.shelf_genre(), "Mystery");
    let again = scan_directory(request(&dir, snapshot_of(&catalog)), |_| {});
    assert!(!merge::apply_scan_result(&mut catalog, &again).changed());
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn renaming_a_local_show_folder_refreshes_its_title_and_retains_its_shelf() {
    let dir = scratch_dir("show-folder");
    let old = "North Vale (2019)/S02E01.mkv";
    let new = "North Valley (2019)/S02E01.mkv";
    touch(&dir, old, 50);
    let mut catalog = AxonDirectoryCatalog::default();
    let initial = scan_directory(request(&dir, snapshot_of(&catalog)), |_| {});
    merge::apply_scan_result(&mut catalog, &initial);
    let original = catalog.entries.get_mut(old).unwrap();
    original.set_added_unix_secs(42);
    original.set_shelf_genre("Mystery".into());

    fs::rename(
        dir.join("North Vale (2019)"),
        dir.join("North Valley (2019)"),
    )
    .unwrap();
    let scan = scan_directory(request(&dir, snapshot_of(&catalog)), |_| {});
    catalog.entries.get_mut(old).unwrap().set_watched(true);
    let summary = merge::apply_scan_result(&mut catalog, &scan);
    assert_eq!(
        (summary.moved, summary.pruned, catalog.entries.len()),
        (1, 0, 1)
    );
    let moved = &catalog.entries[new];
    assert!(
        matches!(moved, AxonCatalogRecord::TvSeriesEpisode { show_name, .. }
        if show_name == "North Valley")
    );
    assert_eq!(moved.shelf_genre(), "Mystery");
    assert_eq!(moved.added_unix_secs(), 42);
    assert!(moved.is_watched());
    let again = scan_directory(request(&dir, snapshot_of(&catalog)), |_| {});
    assert!(!merge::apply_scan_result(&mut catalog, &again).changed());
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_video_is_dated_when_a_scan_adds_it_and_keeps_its_date() {
    let dir = scratch_dir("added");
    touch(&dir, "New.Film.2020.mkv", 10);
    let known = touch(&dir, "Known.Film.2019.mkv", 20);
    let renamed = touch(&dir, "Renamed.Film.2018.mkv", 30);
    let entry = |path: &Path, name: &str, added: u64| SnapshotEntry {
        fingerprint: compute_fingerprint(path).unwrap(),
        file_path: path.display().to_string(),
        raw_filename: name.into(),
        has_match: false,
        manual: false,
        last_lookup_unix_secs: 5,
        omdb_pending: false,
        is_episode: false,
        episode_to_rate: None,
        absolute_page: None,
        native_episode: None,
        misread: false,
        added_unix_secs: added,
    };
    let mut snapshot = ScanSnapshot::new();
    snapshot.insert(
        "Known.Film.2019.mkv".into(),
        entry(&known, "Known.Film.2019.mkv", 1_700_000_000),
    );
    snapshot.insert(
        "Old.Film.2018.mkv".into(),
        entry(&renamed, "Old.Film.2018.mkv", 1_600_000_000),
    );

    // New: the scan's date. Known: its own. Renamed: the date of the file it was.
    let result = scan_directory(request(&dir, snapshot), |_| {});
    let added: BTreeMap<&str, u64> = result
        .resolved
        .iter()
        .map(|(key, record)| (key.as_str(), record.added_unix_secs()))
        .collect();
    assert_eq!(
        added,
        BTreeMap::from([
            ("Known.Film.2019.mkv", 1_700_000_000),
            ("New.Film.2020.mkv", 1_800_000_000),
            ("Renamed.Film.2018.mkv", 1_600_000_000),
        ])
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_movie_renamed_to_number_it_in_its_series_keeps_its_record() {
    let dir = scratch_dir("numbered");
    let numbered = touch(&dir, "StarWars.4.mkv", 70);
    let unnumbered = touch(&dir, "The.Empire.Strikes.Back.1980.mkv", 80);
    let unmatched = touch(&dir, "Home.Video.2.mkv", 90);
    let episode = touch(&dir, "Show.3.mkv", 100);
    let mut snapshot = ScanSnapshot::new();
    let entry = |path: &Path, name: &str, has_match: bool, is_episode: bool| SnapshotEntry {
        fingerprint: compute_fingerprint(path).unwrap(),
        file_path: format!("/x/{name}"),
        raw_filename: name.into(),
        has_match,
        manual: false,
        last_lookup_unix_secs: 5,
        omdb_pending: false,
        is_episode,
        episode_to_rate: None,
        absolute_page: None,
        native_episode: None,
        misread: false,
        added_unix_secs: 0,
    };
    // Numbered, and the number taken off again: the same movies, moved.
    let old = "Star.Wars.1977.1080p.BluRay.mkv";
    snapshot.insert(old.into(), entry(&numbered, old, true, false));
    snapshot.insert(
        "StarWars.5.mkv".into(),
        entry(&unnumbered, "StarWars.5.mkv", true, false),
    );
    // A file nothing identified, and an episode, renamed so are looked up again.
    snapshot.insert(
        "Home.Video.mkv".into(),
        entry(&unmatched, "Home.Video.mkv", false, false),
    );
    snapshot.insert(
        "Show.S01E03.mkv".into(),
        entry(&episode, "Show.S01E03.mkv", true, true),
    );

    let result = scan_directory(request(&dir, snapshot), |_| {});
    let mut moved: Vec<(&str, &str, &str)> = result
        .moved
        .iter()
        .map(|m| (m.from.as_str(), m.to.as_str(), m.raw_filename.as_str()))
        .collect();
    moved.sort();
    assert_eq!(
        moved,
        [
            (old, "StarWars.4.mkv", "StarWars.4.mkv"),
            (
                "StarWars.5.mkv",
                "The.Empire.Strikes.Back.1980.mkv",
                "The.Empire.Strikes.Back.1980.mkv"
            ),
        ]
    );
    let mut looked_up: Vec<&str> = result.resolved.iter().map(|(k, _)| k.as_str()).collect();
    looked_up.sort();
    assert_eq!(looked_up, ["Home.Video.2.mkv", "Show.3.mkv"]);
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn an_episode_correction_is_not_a_numbered_movie_rename() {
    let dir = scratch_dir("film-to-episode");
    for name in ["Feature.mkv", "Sequel.4.mkv", "Pinned.mkv"] {
        touch(&dir, name, 34);
    }
    let mut catalog = AxonDirectoryCatalog::default();
    let initial = scan_directory(request(&dir, ScanSnapshot::new()), |_| {});
    merge::apply_scan_result(&mut catalog, &initial);
    let changes = [
        ("Feature.mkv", "Meadow Episode 3.mkv"),
        ("Sequel.4.mkv", "Meadow.S02E04.mkv"),
        ("Pinned.mkv", "Meadow Episode 5.mkv"),
    ];
    for (old, new) in changes {
        let row = catalog.entries.get_mut(old).unwrap();
        row.set_watched(true);
        row.set_manual_match(old == "Pinned.mkv");
        let AxonCatalogRecord::Movie {
            tmdb_id,
            last_lookup_unix_secs,
            ..
        } = row
        else {
            panic!("expected an initial movie");
        };
        *tmdb_id = "51".into();
        *last_lookup_unix_secs = 123;
        fs::rename(dir.join(old), dir.join(new)).unwrap();
    }
    let scan = scan_directory(request(&dir, snapshot_of(&catalog)), |_| {});
    assert_eq!(scan.renamed_from.len(), 2);
    assert!(
        scan.resolved
            .iter()
            .all(|(_, row)| row.episode_numbers().is_some())
    );
    assert_eq!(merge::apply_scan_result(&mut catalog, &scan).moved, 3);
    for (old, new) in changes {
        let row = &catalog.entries[new];
        assert!(row.is_watched());
        // Keyless scans keep the old match while scheduling an online
        // check of the new name, except for a user's explicit choice.
        assert_eq!(
            row.last_lookup_unix_secs(),
            if old == "Pinned.mkv" { 123 } else { 0 }
        );
    }
    fs::remove_dir_all(dir).unwrap();
}

#[cfg(unix)]
#[test]
fn a_pipe_in_a_catalogued_path_cannot_block_an_independent_move() {
    use std::os::unix::ffi::OsStrExt;
    let dir = scratch_dir("pipe-during-review");
    touch(&dir, "Before.mkv", 51);
    touch(&dir, "Season/One.mkv", 30);
    touch(&dir, "Offline.mkv", 25);
    let mut catalog = AxonDirectoryCatalog::default();
    let initial = scan_directory(request(&dir, ScanSnapshot::new()), |_| {});
    merge::apply_scan_result(&mut catalog, &initial);
    for row in catalog.entries.values_mut() {
        row.set_watched(true);
    }
    for key in ["Season", "Offline.mkv"] {
        let path = dir.join(key);
        fs::rename(&path, dir.join(format!(".old-{key}"))).unwrap();
        let name = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
        // SAFETY: name is a live, NUL-terminated path in the test directory.
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
    }
    fs::rename(dir.join("Before.mkv"), dir.join("After.mkv")).unwrap();
    let scan = scan_directory(request(&dir, snapshot_of(&catalog)), |_| {});
    let missing: Vec<_> = catalog
        .entries
        .keys()
        .filter(|key| scan.can_remove(key))
        .cloned()
        .collect();
    assert_eq!(missing, ["Before.mkv"]);
    assert!(review_still_valid(&scan, &missing, &AtomicBool::new(false)));
    let summary = merge::apply_scan_result(&mut catalog, &scan);
    assert_eq!((summary.moved, summary.pruned), (1, 0));
    assert_eq!(catalog.entries.len(), 3);
    assert!(catalog.entries.values().all(|row| row.is_watched()));
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn unmatched_files_wait_for_the_retry_window() {
    let dir = scratch_dir("retry");
    let path = touch(&dir, "Home.Video.mkv", 8);
    let fp = compute_fingerprint(&path).unwrap();
    let mut snapshot = ScanSnapshot::new();
    snapshot.insert(
        "Home.Video.mkv".into(),
        SnapshotEntry {
            fingerprint: fp,
            file_path: path.display().to_string(),
            raw_filename: "Home.Video.mkv".into(),
            has_match: false,
            manual: false,
            last_lookup_unix_secs: 1_800_000_000 - 60,
            omdb_pending: false,
            is_episode: false,
            episode_to_rate: None,
            absolute_page: None,
            native_episode: None,
            misread: false,
            added_unix_secs: 0,
        },
    );
    let mut req = request(&dir, snapshot);
    req.api_key = "test-key".into();
    // Recently looked up and unchanged: no request is made (and none could succeed here).
    let result = scan_directory(req, |_| {});
    assert_eq!(result.cached_count, 1);
    assert_eq!(result.fetched_count, 0);
    assert_eq!(result.pending_lookups, 0);
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn missing_library_folder_is_reported_and_nothing_is_scanned() {
    let dir = scratch_dir("gone");
    fs::remove_dir_all(&dir).unwrap();
    let mut snapshot = ScanSnapshot::new();
    snapshot.insert(
        "Kept.mkv".into(),
        SnapshotEntry {
            fingerprint: FileFingerprint::default(),
            file_path: "/x/Kept.mkv".into(),
            raw_filename: "Kept.mkv".into(),
            has_match: true,
            manual: false,
            last_lookup_unix_secs: 0,
            omdb_pending: false,
            is_episode: false,
            episode_to_rate: None,
            absolute_page: None,
            native_episode: None,
            misread: false,
            added_unix_secs: 0,
        },
    );
    let mut events = 0;
    let result = scan_directory(request(&dir, snapshot), |_| events += 1);
    assert!(result.folder_missing && result.walk_incomplete);
    assert!(result.seen_keys.is_empty() && result.resolved.is_empty());
    assert_eq!(events, 0);
}

#[test]
fn cancelled_scan_reports_incomplete_walk() {
    let dir = scratch_dir("cancel");
    touch(&dir, "A.mkv", 1);
    let req = request(&dir, ScanSnapshot::new());
    req.cancel.store(true, Ordering::Relaxed);
    let result = scan_directory(req, |_| {});
    assert!(result.cancelled && result.walk_incomplete);
    assert!(result.resolved.is_empty());
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn protected_prefixes_match_whole_path_segments() {
    let mut result = ScanResult::default();
    result.unreadable_dirs.push("TV/Show".into());
    assert!(result.is_protected("TV/Show"));
    assert!(result.is_protected("TV/Show/Season 01/x.mkv"));
    assert!(!result.is_protected("TV/Show 2/x.mkv"));
    assert!(!result.is_protected("Movies/x.mkv"));
}

#[test]
fn newly_unreadable_paths_protect_existing_rows_without_changing_the_report() {
    let mut result = ScanResult::default();
    let path = "TV/Été/Season 2/Episode.mkv";
    for i in 0..4097 {
        result.unreadable_dirs.push(format!("TV/Été {i}"));
    }
    assert!(result.can_remove(path));
    assert!(!result.can_remove("TV/Été 4096/Season 1/X.mkv"));
    assert!(result.can_remove("TV/Été 4097/Season 1/X.mkv"));
    for _ in 0..2 {
        result.unreadable_dirs.push("TV/Été".into());
        assert!(!result.can_remove(path));
    }
    assert_eq!(result.unreadable_dirs.len(), 4099);
    assert_eq!(&result.unreadable_dirs[4097..], ["TV/Été", "TV/Été"]);
    assert_eq!(result.is_protected("tv/été/Season 1"), cfg!(windows));
    assert!(result.can_remove("TV/Été Encore.mkv"));
    result.unreadable_dirs.push(String::new());
    assert!(!result.can_remove("Other/File.mkv"));
    assert!(result.is_protected(""));
}

#[test]
fn folders_fstab_mounts_a_drive_at_without_one_mounted_are_found() {
    let fstab = "\
# /etc/fstab: static file system information.
UUID=1111 /                ext4    errors=remount-ro  0 1
UUID=2222 none             swap    sw                 0 0
UUID=3333 /mnt/media       ntfs-3g defaults,nofail    0 0
UUID=4444 /mnt/My\\040Films ext4   defaults,nofail    0 2
    UUID=5555 /srv/backup  ext4    noauto             0 2
nas:/video /mnt/nas        nfs     defaults           0 0
";
    let mounts = "\
/dev/sda1 / ext4 rw,relatime 0 0
proc /proc proc rw,nosuid 0 0
/dev/sdb1 /mnt/My\\040Films ext4 rw,relatime 0 0
nas:/video /mnt/nas nfs4 rw 0 0
";
    // The folders the mounts do not have, as found on disk.
    let found = not_mounted(fstab, mounts, |point| Some(point.to_path_buf()));
    assert_eq!(
        found,
        vec![PathBuf::from("/mnt/media"), PathBuf::from("/srv/backup")]
    );
    // One with a drive mounted after all, or not there, is passed over.
    let found = not_mounted(fstab, mounts, |point| {
        (point == Path::new("/srv/backup")).then(|| point.to_path_buf())
    });
    assert_eq!(found, vec![PathBuf::from("/srv/backup")]);
    // One reached through a link is looked for where the link leads.
    let found = not_mounted(
        "UUID=6666 /films ext4 defaults 0 0",
        "/dev/sdc1 /data/films ext4 rw 0 0",
        |_| Some(PathBuf::from("/data/films")),
    );
    assert!(found.is_empty());
    assert_eq!(
        unescape_octal("/mnt/My\\040Films\\134x\\9\\0"),
        "/mnt/My Films\\x\\9\\0"
    );
}

#[test]
fn a_library_whose_drive_is_not_mounted_is_told_and_one_inside_it_kept() {
    let dir = scratch_dir("unmounted");
    touch(&dir, "Films/Up.2009.mkv", 10);
    touch(&dir, "Extra/Heat.1995.mkv", 10);
    let canonical = fs::canonicalize(&dir).unwrap();
    // The library's folder, or a folder it lies in, without its drive.
    assert!(awaits_drive(&dir, std::slice::from_ref(&canonical)));
    assert!(awaits_drive(
        &dir.join("Films"),
        std::slice::from_ref(&canonical)
    ));
    assert!(!awaits_drive(&dir, &[canonical.join("Extra")]));
    assert!(!awaits_drive(&dir, &[]));
    // A folder in it without its drive: the videos catalogued there are kept.
    let inside = unmounted_inside(&dir, &[canonical.join("Extra"), canonical.clone()]);
    assert_eq!(inside, vec![dir.join("Extra")]);
    let req = request(&dir, ScanSnapshot::new());
    let mut result = ScanResult::default();
    let files = walk_library(&req, &inside, 1, &mut result, &mut |_| {});
    let keys: Vec<&str> = files.iter().map(|file| file.key.as_str()).collect();
    assert_eq!(keys, vec!["Films/Up.2009.mkv"]);
    assert_eq!(&*result.unreadable_dirs, ["Extra"]);
    assert!(result.is_protected("Extra/Heat.1995.mkv") && !result.walk_incomplete);
    fs::remove_dir_all(&dir).ok();
}

#[cfg(unix)]
#[test]
fn a_link_appearing_at_a_missing_shared_extension_invalidates_review() {
    let dir = scratch_dir("returned-link");
    let root = dir.join("Library");
    fs::create_dir(&root).unwrap();
    let other = touch(&dir, "Notes.txt", 20);
    let missing = vec!["Movie.ts".to_owned()];
    let cancel = AtomicBool::new(false);
    let result = scan_directory(request(&root, ScanSnapshot::new()), |_| {});
    assert!(review_still_valid(&result, &missing, &cancel));
    std::os::unix::fs::symlink(other, root.join("Movie.ts")).unwrap();
    assert!(!review_still_valid(&result, &missing, &cancel));
    fs::remove_dir_all(dir).unwrap();
}

#[cfg(unix)]
#[test]
fn a_file_replaced_by_an_external_link_during_scan_is_not_added() {
    let dir = scratch_dir("file-to-link");
    let root = dir.join("Library");
    let path = touch(&root, "Movie.mkv", 10);
    let outside = dir.join("Moved.mkv");
    let scan = scan_directory(request(&root, ScanSnapshot::new()), |event| {
        if event.total > 0 && event.filename == "Movie.mkv" {
            fs::rename(&path, &outside).unwrap();
            std::os::unix::fs::symlink(&outside, &path).unwrap();
        }
    });
    assert!(scan.walk_incomplete && scan.resolved.is_empty());
    fs::remove_dir_all(dir).unwrap();
}

#[cfg(unix)]
#[test]
fn retargeting_a_link_with_the_same_fingerprint_invalidates_scan_and_review() {
    use std::os::unix::fs::symlink;
    let root = scratch_dir("changed-link");
    let first = touch(&root, ".store/First.mkv", 10);
    let second = touch(&root, ".store/Second.mkv", 10);
    let modified = fs::metadata(&first).unwrap().modified().unwrap();
    fs::File::open(&second)
        .unwrap()
        .set_modified(modified)
        .unwrap();
    assert_eq!(
        compute_fingerprint(&first).unwrap().content_stamp(),
        compute_fingerprint(&second).unwrap().content_stamp()
    );

    let link = root.join("Alias.mkv");
    symlink(&first, &link).unwrap();
    let cancel = AtomicBool::new(false);
    let original = scan_directory(request(&root, ScanSnapshot::new()), |_| {});
    assert!(review_still_valid(&original, &[], &cancel));
    let mut catalog = AxonDirectoryCatalog::default();
    merge::apply_scan_result(&mut catalog, &original);
    catalog
        .entries
        .get_mut("Alias.mkv")
        .unwrap()
        .set_watched(true);
    for snapshot in [ScanSnapshot::new(), snapshot_of(&catalog)] {
        let scan = scan_directory(request(&root, snapshot), |event| {
            if event.total > 0 && event.filename == "Alias.mkv" {
                fs::remove_file(&link).unwrap();
                symlink(&second, &link).unwrap();
            }
        });
        assert!(scan.walk_incomplete && scan.resolved.is_empty());
        assert!(!review_still_valid(&original, &[], &cancel));
        merge::apply_scan_result(&mut catalog, &scan);
        assert!(catalog.entries["Alias.mkv"].is_watched());
        fs::remove_file(&link).unwrap();
        symlink(&first, &link).unwrap();
    }
    fs::remove_dir_all(root).unwrap();
}

#[cfg(unix)]
#[test]
fn linked_videos_must_stay_playable_inside_the_library() {
    use std::os::unix::fs::symlink;
    let dir = scratch_dir("linked-boundary");
    let root = dir.join("Library");
    let movie = touch(&root, "Real.mkv", 30);
    let notes = touch(&root, "Notes.txt", 30);
    let other = touch(&dir, "Other.mkv", 30);
    let link = root.join("Linked.mkv");
    symlink(&movie, &link).unwrap();
    let initial = scan_directory(request(&root, ScanSnapshot::new()), |_| {});
    let mut catalog = AxonDirectoryCatalog::default();
    merge::apply_scan_result(&mut catalog, &initial);
    catalog
        .entries
        .get_mut("Linked.mkv")
        .unwrap()
        .set_watched(true);
    let cancel = AtomicBool::new(false);
    for target in [other, notes] {
        fs::remove_file(&link).unwrap();
        symlink(target, &link).unwrap();
        assert!(!review_still_valid(&initial, &[], &cancel));
        assert_eq!(survey_library(&root, true, &cancel, |_| {}).video_files, 1);
        let scan = scan_directory(request(&root, snapshot_of(&catalog)), |_| {});
        assert!(!scan.seen_keys.contains("Linked.mkv"));
        assert!(scan.is_protected("Linked.mkv"));
        merge::apply_scan_result(&mut catalog, &scan);
        assert!(catalog.entries["Linked.mkv"].is_watched());
    }
    fs::remove_dir_all(dir).unwrap();
}

#[cfg(unix)]
#[test]
fn symlinked_files_are_followed() {
    let dir = scratch_dir("symlink");
    let target = touch(&dir, "store/Real.Movie.2005.mkv", 9);
    std::os::unix::fs::symlink(&target, dir.join("Linked.Movie.2005.mkv")).unwrap();
    let result = scan_directory(request(&dir, ScanSnapshot::new()), |_| {});
    assert!(result.seen_keys.contains("Linked.Movie.2005.mkv"));
    assert!(result.seen_keys.contains("store/Real.Movie.2005.mkv"));
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn exact_rescan_observations_do_not_allocate_a_second_fingerprint_index() {
    let mut changes = HashMap::new();
    let original = FileFingerprint {
        size_bytes: 60,
        modified_unix_secs: 71,
        modified_subsec_nanos: 10,
        object: Some([12, 34]),
    };
    let keys: Vec<_> = (0..WALK_PROGRESS_EVERY * 4)
        .map(|i| format!("Season 1/{i}.mkv"))
        .collect();
    for key in &keys {
        note_survivor(&mut changes, key, original, Some(original));
    }
    assert_eq!(changes.capacity(), 0);

    let edited = FileFingerprint {
        modified_subsec_nanos: 11,
        ..original
    };
    let replaced = original.with_object(Some([12, 35]));
    note_survivor(&mut changes, &keys[0], original, None);
    note_survivor(&mut changes, &keys[1], original, Some(edited));
    note_survivor(&mut changes, &keys[2], original, Some(replaced));
    assert_eq!(changes.len(), 3);
    assert_eq!(changes[keys[0].as_str()], None);
    assert_eq!(changes[keys[1].as_str()], Some(edited));
    assert_eq!(changes[keys[2].as_str()], Some(replaced));
    note_survivor(&mut changes, &keys[0], original, Some(original));
    assert!(!changes.contains_key(keys[0].as_str()));
    assert_eq!(changes.len(), 2);
}

#[test]
fn preview_pairs_names_with_reads_across_skips_and_the_last_short_batch() {
    let dir = scratch_dir("survey-probe-slots");
    // More than one walk batch, including shared extensions with no
    // video header. A shifted result would alter the byte total.
    for n in 1..=88 {
        touch(&dir, &format!("Harbour/Season 1/Harbour.S01E{n:02}.mkv"), n);
        touch(&dir, &format!("Clip-{n}-trailer.mkv"), 500);
        touch(&dir, &format!("Document-{n}.ts"), 40);
    }
    let survey = survey_library(&dir, true, &AtomicBool::new(false), |_| {});
    assert_eq!(
        survey,
        LibrarySurvey {
            video_files: 88,
            folders: 1,
            total_bytes: (1u128..=88).sum(),
            episodes: 88,
            shows: 1,
            extras_skipped: 88,
            ..LibrarySurvey::default()
        }
    );
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_survey_counts_what_a_scan_would_catalogue() {
    let dir = scratch_dir("survey");
    touch(&dir, "The.Matrix.1999.mkv", 10);
    touch(&dir, "Arrival (2016)/Arrival.2016.mp4", 20);
    touch(&dir, "Chernobyl/Season 01/Chernobyl.S01E01.mkv", 30);
    touch(&dir, "Chernobyl/Season 01/Chernobyl.S01E02.mkv", 40);
    touch(&dir, "Breaking Bad/Breaking.Bad.S05E14.mkv", 50);
    // Passed over as a scan passes them over: an extra, a hidden folder, the trash, and a
    // file that is not a video.
    touch(&dir, "Arrival (2016)/Arrival.2016-trailer.mp4", 5);
    touch(&dir, ".hidden/Hidden.Movie.2002.mkv", 5);
    touch(&dir, "$RECYCLE.BIN/Deleted.Movie.2003.mkv", 5);
    touch(&dir, "Chernobyl/notes.txt", 5);

    let cancel = AtomicBool::new(false);
    let survey = survey_library(&dir, true, &cancel, |_| {});
    assert_eq!(
        survey,
        LibrarySurvey {
            video_files: 5,
            // The library's own folder, Arrival (2016), Chernobyl/Season 01, Breaking Bad.
            folders: 4,
            total_bytes: 150,
            episodes: 3,
            shows: 2,
            extras_skipped: 1,
            ..LibrarySurvey::default()
        }
    );
    // As many files as the scan of the same folder catalogues.
    let scanned = scan_directory(request(&dir, ScanSnapshot::new()), |_| {});
    assert_eq!(scanned.seen_keys.len(), survey.video_files);

    // With extras kept, the trailer counts too.
    let kept = survey_library(&dir, false, &cancel, |_| {});
    assert_eq!((kept.video_files, kept.extras_skipped), (6, 0));
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn one_rescan_reunites_shared_seasons_and_leaves_a_remake_separate() {
    use crate::Core::shelf::{self, Scope};
    for move_second in [false, true] {
        let root = scratch_dir("shared-dated-series");
        let first = "Meadow (2019)/S01E01.mkv";
        let second = "Meadow (2019)/Meadow.S02E01.mkv";
        let remake = "Meadow (2024)/Meadow.2024.S01E01.mkv";
        let third = "Meadow (2019)/Meadow.3x01.mkv";
        for (i, key) in [first, second, remake].into_iter().enumerate() {
            touch(&root, key, 64 + i);
        }
        let survey = survey_library(&root, true, &AtomicBool::new(false), |_| {});
        assert_eq!((survey.episodes, survey.shows), (3, 2));
        let scan = |c: &mut AxonDirectoryCatalog| {
            let result = scan_directory(request(&root, snapshot_of(c)), |_| {});
            assert_eq!(result.fetched_count, 0);
            merge::apply_scan_result(c, &result)
        };
        let mut catalog = AxonDirectoryCatalog {
            library_root: root.to_string_lossy().into_owned(),
            ..Default::default()
        };
        let shows = |c: &AxonDirectoryCatalog| shelf::totals::compute_library_stats(c).series_count;
        scan(&mut catalog);
        assert_eq!(shows(&catalog), 2);
        catalog.entries.get_mut(first).unwrap().set_watched(true);
        // Simulate a saved result from a scan that missed the year in the folder.
        let saved = catalog.entries.get_mut(second).unwrap();
        saved.set_shelf_genre("Drama".into());
        saved.set_added_unix_secs(123);
        let AxonCatalogRecord::TvSeriesEpisode { year_display, .. } = saved else {
            panic!("Expected an episode")
        };
        *year_display = "Unknown".into();
        catalog.reindex_series();
        // Reopening the catalogue can already group the episodes for
        // display. Only the rescan should restore the missing year.
        assert_eq!(shows(&catalog), 2);
        assert_eq!(catalog.entries[second].start_year_num(), 0);
        let displayed = |key: &str| catalog.series_links.key(&catalog.entries[key]).unwrap();
        assert_eq!(displayed(first), displayed(second));
        assert_ne!(displayed(first), displayed(remake));
        assert_ne!(
            catalog.entries[first].series_group_key(),
            catalog.entries[second].series_group_key()
        );
        let destination = if move_second {
            let target = "Meadow (2019)/Season 02/Meadow.S02E01.mkv";
            fs::create_dir_all(root.join("Meadow (2019)/Season 02")).unwrap();
            fs::rename(root.join(second), root.join(target)).unwrap();
            target
        } else {
            second
        };
        let summary = scan(&mut catalog);
        if move_second {
            assert_eq!(summary.relocated[second].key, destination);
        }
        assert_eq!(shows(&catalog), 2);
        assert_eq!(catalog.entries[remake].start_year_num(), 2024);
        let saved = &catalog.entries[destination];
        assert_eq!(saved.start_year_num(), 2019);
        assert_eq!(saved.added_unix_secs(), 123);
        assert_eq!(saved.shelf_genre(), "Drama");
        assert!(!saved.is_watched() && catalog.entries[first].is_watched());
        let group = catalog.series_links.key(&catalog.entries[first]).unwrap();
        let next = |c: &AxonDirectoryCatalog| {
            shelf::landing::series_action_target(c, &group, &Scope::ContinueWatching, "")
                .unwrap()
                .unwrap()
                .to_string()
        };
        assert_eq!(shelf::partly_watched_count(&catalog), 1);
        assert_eq!(next(&catalog), destination);
        assert!(!scan(&mut catalog).changed());
        catalog
            .entries
            .get_mut(destination)
            .unwrap()
            .set_watched(true);
        assert_eq!(shelf::partly_watched_count(&catalog), 0);
        touch(&root, third, 75);
        scan(&mut catalog);
        assert_eq!(shows(&catalog), 2);
        assert_eq!(next(&catalog), third);
        assert!(!scan(&mut catalog).changed());
        fs::remove_dir_all(root).unwrap();
    }
}

#[test]
fn continue_watching_reveals_the_scanned_file_with_or_without_season_folders() {
    use crate::Core::shelf::{self, Scope};
    // The same three episode names in separate test libraries. The
    // folder on disk can stay the same when the season changes.
    for (case, folders) in [
        ("shared", ["Harbour", "Harbour", "Harbour"]),
        (
            "separate",
            [
                "Harbour/Season 01",
                "Harbour/Season 02",
                "Harbour/Season 03",
            ],
        ),
        ("mixed", ["Harbour", "Harbour/Season 02", "Harbour"]),
        ("root", ["", "", ""]),
    ] {
        let root = scratch_dir(case);
        let id = media_identity::root_id(&root).unwrap();
        let mut keys = Vec::new();
        for (index, folder) in folders.iter().enumerate() {
            let filename = format!("Harbour.S{:02}E01.mkv", index + 1);
            let key = if folder.is_empty() {
                filename
            } else {
                format!("{folder}/{filename}")
            };
            touch(&root, &key, 64 + index);
            keys.push(key);
        }
        let mut library = AxonDirectoryCatalog::default();
        let scan = scan_directory(request(&root, snapshot_of(&library)), |_| {});
        merge::apply_scan_result(&mut library, &scan);
        assert_eq!(library.entries.len(), 3, "{case}");
        let group = library
            .series_links
            .key(&library.entries[&keys[0]])
            .unwrap();
        assert_eq!(shelf::series_episodes(&library, &group).len(), 3, "{case}");
        library.entries.get_mut(&keys[0]).unwrap().set_watched(true);
        for index in 1..=2 {
            let scope = Scope::ContinueWatching;
            let selected = shelf::landing::series_action_target(&library, &group, &scope, "")
                .unwrap()
                .unwrap();
            assert_eq!(selected, keys[index], "{case}");
            let (tab, row) = shelf::landing::series_landing(&library, &group, &scope, "");
            assert_eq!(tab, format!("Season {}", index + 1), "{case}");
            assert_eq!(row.as_deref(), Some(selected));
            let parent = crate::Core::playback::video_parent(&library, &root, selected).unwrap();
            let actual = media_identity::reveal_directory(&root, &parent, &id).unwrap();
            assert_eq!(
                actual,
                root.join(folders[index]).canonicalize().unwrap(),
                "{case}"
            );
            assert!(
                actual
                    .join(Path::new(selected).file_name().unwrap())
                    .is_file()
            );
            library
                .entries
                .get_mut(&keys[index])
                .unwrap()
                .set_watched(true);
        }
        assert_eq!(shelf::partly_watched_count(&library), 0);
        fs::remove_dir_all(root).unwrap();
    }
}

#[test]
fn mixed_filename_years_keep_the_same_show_across_seasons() {
    use crate::Core::models::SortMode;
    use crate::Core::shelf::totals::compute_library_stats;
    use crate::Core::shelf::{self, Scope};
    for (first, second, third) in [
        (
            "Meadow/Meadow.2019.S01E01.mkv",
            "Meadow/Meadow.S02E01.mkv",
            "Meadow/Meadow.3x01.Return.mkv",
        ),
        (
            "Meadow/Season 1/Meadow.2019.S01E01.mkv",
            "Meadow/Season 02/Meadow.S02E01.mkv",
            "Meadow/Season 3/Meadow.3x01.Return.mkv",
        ),
        (
            "Meadow/Meadow.S01E01.mkv",
            "Meadow/Season 2/Meadow.S02E01.mkv",
            "Meadow/Meadow.2019.3x01.Return.mkv",
        ),
    ] {
        let root = scratch_dir("mixed-year");
        let mut catalog = AxonDirectoryCatalog {
            library_root: root.to_string_lossy().into_owned(),
            ..Default::default()
        };
        for (i, key) in [first, second, third].into_iter().enumerate() {
            touch(&root, key, 70 + i);
        }
        let survey = survey_library(&root, true, &AtomicBool::new(false), |_| {});
        assert_eq!((survey.episodes, survey.shows), (3, 1), "{first}, {third}");
        let scan = scan_directory(request(&root, snapshot_of(&catalog)), |_| {});
        merge::apply_scan_result(&mut catalog, &scan);
        let stats = compute_library_stats(&catalog);
        assert_eq!(
            (
                stats.series_count,
                stats.episode_count,
                stats.unmatched_count
            ),
            (1, 3, 3)
        );
        let original = catalog.entries[second].clone();
        assert_eq!(original.start_year_num(), 0);
        assert_eq!(
            catalog.series_links.identity_key(&original),
            original.series_group_key()
        );
        let group = catalog.series_links.key(&original).unwrap();
        assert_eq!(
            shelf::series_title(&catalog, &group).as_deref(),
            Some("Meadow (2019)")
        );
        catalog.entries.get_mut(first).unwrap().set_watched(true);
        assert_eq!(
            shelf::landing::series_action_target(&catalog, &group, &Scope::ContinueWatching, ""),
            Ok(Some(second))
        );
        assert_eq!(
            shelf::episode_search_target(&catalog, &group, "Meadow.S02E01.mkv"),
            Some(second)
        );
        assert_eq!(
            shelf::episode_search_target(&catalog, &group, "Return"),
            Some(third)
        );
        let search = |q: &str| {
            shelf::build_shelf_view(&catalog, q, &Scope::Everything, SortMode::TitleAsc).shown
        };
        assert_eq!(search("Meadow (2019)"), 3);
        assert_eq!(search("S02E01"), 0);
        let again = scan_directory(request(&root, snapshot_of(&catalog)), |_| {});
        assert!(!merge::apply_scan_result(&mut catalog, &again).changed());
        assert_eq!(catalog.entries[second], original);
        assert!(catalog.entries[first].is_watched());
        fs::remove_dir_all(root).unwrap();
    }
}

#[test]
fn a_missing_local_genre_is_repaired_once_without_rewriting_other_choices() {
    let root = scratch_dir("partial-genre");
    let first = "Meadow/Meadow.S01E01.mkv";
    let next = "Meadow/Meadow.2019.S02E01.mkv";
    let other = "Other/Meadow/Meadow.S03E01.mkv";
    for (n, key) in [first, next, other].into_iter().enumerate() {
        touch(&root, key, 80 + n);
    }
    let mut catalog = AxonDirectoryCatalog::default();
    let scan = |catalog: &mut AxonDirectoryCatalog| {
        let result = scan_directory(request(&root, snapshot_of(catalog)), |_| {});
        merge::apply_scan_result(catalog, &result)
    };
    scan(&mut catalog);
    catalog
        .entries
        .get_mut(first)
        .unwrap()
        .set_shelf_genre("Drama".into());
    let mut expected = catalog.entries[next].clone();
    expected.set_shelf_genre("Drama".into());
    let summary = scan(&mut catalog);
    assert_eq!((summary.updated, summary.added), (1, 0));
    assert_eq!(summary.edits.keys.into_iter().collect::<Vec<_>>(), [next]);
    assert_eq!(catalog.entries[next], expected);
    assert!(catalog.entries[other].shelf_genre().is_empty());
    assert!(!scan(&mut catalog).changed());
    catalog
        .entries
        .get_mut(next)
        .unwrap()
        .set_shelf_genre("Mystery".into());
    assert!(!scan(&mut catalog).changed());
    assert_eq!(catalog.entries[first].shelf_genre(), "Drama");
    assert_eq!(catalog.entries[next].shelf_genre(), "Mystery");
    catalog
        .entries
        .get_mut(first)
        .unwrap()
        .set_shelf_genre(String::new());
    touch(&root, "Meadow/Meadow.2024.S01E02.mkv", 90);
    scan(&mut catalog);
    assert!(catalog.entries[first].shelf_genre().is_empty());
    assert_eq!(catalog.entries[next].shelf_genre(), "Mystery");
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn an_extra_production_year_withdraws_a_local_display_link() {
    let root = scratch_dir("local-ambiguity");
    let mut catalog = AxonDirectoryCatalog {
        library_root: root.to_string_lossy().into_owned(),
        ..Default::default()
    };
    let first = "Harbour/Harbour.2019.S1E1.mkv";
    let second = "Harbour/Harbour.S2E5.mkv";
    let other = "Harbour/Harbour.2024.S01E02.mkv";
    touch(&root, first, 60);
    touch(&root, second, 62);
    let check = |catalog: &mut AxonDirectoryCatalog, total| {
        let survey = survey_library(&root, true, &AtomicBool::new(false), |_| {});
        let scan = scan_directory(request(&root, snapshot_of(catalog)), |_| {});
        merge::apply_scan_result(catalog, &scan);
        assert_eq!(survey.shows, total);
        assert_eq!(
            shelf::totals::compute_library_stats(catalog).series_count,
            total
        );
    };
    check(&mut catalog, 1);
    catalog.entries.get_mut(first).unwrap().set_watched(true);
    let saved = catalog.entries[second].clone();
    assert_eq!(shelf::partly_watched_count(&catalog), 1);
    touch(&root, other, 64);
    check(&mut catalog, 3);
    assert_eq!(catalog.series_links.key(&saved), saved.series_group_key());
    assert_eq!(shelf::partly_watched_count(&catalog), 0);
    fs::remove_file(root.join(other)).unwrap();
    check(&mut catalog, 1);
    assert_eq!(catalog.entries[second], saved);
    assert_eq!(shelf::partly_watched_count(&catalog), 1);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_year_belongs_to_one_named_show_folder_only() {
    let root = scratch_dir("separate-local-years");
    for (n, file) in [
        "Television/Meadow.2019.S1E1.mkv",
        "Television/Meadow.S2E1.mkv",
        "Other/Meadow/Meadow.S3E1.mkv",
        "Meadow/Meadow.2021.S1E2.mkv",
        "Meadow/MEADOW.S2E3.mkv",
        "Meadow/Lake.S1E1.mkv",
        "Meadow/Meadow.2023.mkv",
    ]
    .into_iter()
    .enumerate()
    {
        touch(&root, file, 80 + n);
    }
    let survey = survey_library(&root, true, &AtomicBool::new(false), |_| {});
    assert_eq!(
        (survey.shows, survey.episodes, survey.video_files),
        (5, 6, 7)
    );
    let mut catalog = AxonDirectoryCatalog::default();
    let scan = scan_directory(request(&root, snapshot_of(&catalog)), |_| {});
    merge::apply_scan_result(&mut catalog, &scan);
    let stats = shelf::totals::compute_library_stats(&catalog);
    assert_eq!(
        (stats.series_count, stats.episode_count, stats.movie_count),
        (5, 6, 1)
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_survey_counts_distinct_local_shows_and_groups_their_seasons() {
    let dir = scratch_dir("survey-groups");
    touch(&dir, "First/Harbour/Season 01/Harbour.S01E01.mkv", 30);
    touch(&dir, "First/Harbour/Season 02/Harbour.S02E01.mkv", 31);
    touch(&dir, "Second/Harbour/Season 01/Harbour.S01E01.mkv", 32);
    let survey = survey_library(&dir, true, &AtomicBool::new(false), |_| {});
    let scanned = scan_directory(request(&dir, ScanSnapshot::new()), |_| {});
    let groups: HashSet<_> = scanned
        .resolved
        .iter()
        .filter_map(|(_, record)| record.series_group_key())
        .collect();
    assert_eq!((survey.episodes, survey.shows), (3, 2));
    assert_eq!(survey.shows, groups.len());
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_survey_reports_its_progress_a_missing_folder_and_a_cancel() {
    let dir = scratch_dir("survey-progress");
    for n in 0..(WALK_PROGRESS_EVERY * 2 + 3) {
        touch(&dir, &format!("Movie.{n}.2001.mkv"), 1);
    }
    let cancel = AtomicBool::new(false);
    let mut told = Vec::new();
    let survey = survey_library(&dir, true, &cancel, |found| told.push(found));
    assert_eq!(told, vec![WALK_PROGRESS_EVERY, WALK_PROGRESS_EVERY * 2]);
    assert_eq!(survey.video_files, WALK_PROGRESS_EVERY * 2 + 3);

    cancel.store(true, Ordering::Relaxed);
    let cancelled = survey_library(&dir, true, &cancel, |_| {});
    assert!(cancelled.cancelled && cancelled.video_files == 0);

    let missing = survey_library(&dir.join("gone"), true, &AtomicBool::new(false), |_| {});
    assert_eq!(
        missing,
        LibrarySurvey {
            folder_missing: true,
            ..LibrarySurvey::default()
        }
    );
    fs::remove_dir_all(&dir).ok();
}

/// A `.ts` or `.dat` is a video only when its first bytes say so; the look before a folder
/// is added and the scan agree, and historical entries with missing fingerprints are checked.
#[test]
fn a_shared_extension_is_a_video_only_when_its_first_bytes_say_so() {
    let dir = scratch_dir("shared");
    // A recording, and TypeScript beside it: both `.ts`.
    let mut packets = Vec::new();
    for _ in 0..40 {
        let mut packet = vec![0xFF; 188];
        packet[0] = 0x47;
        packets.extend_from_slice(&packet);
    }
    fs::write(dir.join("Recording.2001.ts"), &packets).unwrap();
    fs::create_dir_all(dir.join("web")).unwrap();
    fs::write(dir.join("web/movie.ts"), "export const movie = 1;\n").unwrap();
    // A Video CD track, and a program's settings: both `.dat`.
    fs::create_dir_all(dir.join("VCD/MPEGAV")).unwrap();
    fs::write(
        dir.join("VCD/MPEGAV/AVSEQ01.DAT"),
        b"RIFF\x10\0\0\0CDXAfmt ",
    )
    .unwrap();
    fs::write(dir.join("settings.dat"), b"[settings]\nvolume=7\n").unwrap();
    // Tracker music, and videos known by their extensions alone, whatever is in them: one a
    // release that lost its own, its name ending in its encoder's.
    let mut module = b"space debris".to_vec();
    module.resize(1084, 0);
    fs::write(dir.join("Space.Debris.mod"), &module).unwrap();
    touch(&dir, "The.Matrix.1999.mkv", 10);
    touch(&dir, "Lost.Extension.2019.1080p.BluRay.x264", 10);

    let cancel = AtomicBool::new(false);
    let survey = survey_library(&dir, true, &cancel, |_| {});
    assert_eq!(survey.video_files, 4);
    let scanned = scan_directory(request(&dir, ScanSnapshot::new()), |_| {});
    assert_eq!(
        scanned
            .seen_keys
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        vec![
            "Lost.Extension.2019.1080p.BluRay.x264",
            "Recording.2001.ts",
            "The.Matrix.1999.mkv",
            "VCD/MPEGAV/AVSEQ01.DAT"
        ]
    );

    // A historical entry with an unknown fingerprint must be classified again.
    let mut snapshot = ScanSnapshot::new();
    snapshot.insert(
        "web/movie.ts".into(),
        SnapshotEntry {
            fingerprint: FileFingerprint::default(),
            file_path: dir.join("web/movie.ts").display().to_string(),
            raw_filename: "movie.ts".into(),
            has_match: false,
            manual: false,
            last_lookup_unix_secs: 0,
            omdb_pending: false,
            is_episode: false,
            episode_to_rate: None,
            absolute_page: None,
            native_episode: None,
            misread: false,
            added_unix_secs: 0,
        },
    );
    let rescanned = scan_directory(request(&dir, snapshot), |_| {});
    assert!(!rescanned.seen_keys.contains("web/movie.ts"));
    assert_eq!(rescanned.seen_keys.len(), 4);
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn downloads_cannot_be_recycled_with_a_completed_movie() {
    use crate::Core::deletion::{self, FolderDecision};
    let root = scratch_dir("download-delete");
    let folder = root.join("Downloads");
    let movie = touch(&root, "Downloads/Meadow (2016).mkv", 400);
    for suffix in [
        "!qB",
        "PART",
        "crdownload",
        "partial",
        "download",
        "!ut",
        "bc!",
        "!BT",
        "part-Frag1",
        "part-frag287",
        "part.001",
        "part.264",
        "crdownload.02",
        "tmp",
        "TEMP",
        "aria2",
        "filepart",
    ] {
        let other = touch(
            &root,
            &format!("Downloads/More/Another (2017).ts.{suffix}"),
            128,
        );
        for ignore in [false, true] {
            let targets = deletion::bin_targets(
                &root,
                std::slice::from_ref(&folder),
                std::slice::from_ref(&movie),
                ignore,
                std::slice::from_ref(&root),
            );
            assert!(
                matches!(
                    targets.folders.as_slice(),
                    [FolderDecision::Kept(
                        deletion::KeptBecause::UnfinishedDownload
                    )]
                ),
                "{suffix}"
            );
            assert_eq!(targets.loose.as_slice(), std::slice::from_ref(&movie));
        }
        fs::remove_file(other).unwrap();
    }
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_torrent_piece_file_keeps_the_folder_even_without_a_video_header() {
    use crate::Core::deletion::{self, FolderDecision, KeptBecause};
    let root = scratch_dir("torrent-pieces");
    let folder = root.join("Films");
    let movie = touch(&root, "Films/Selected (2016).mkv", 400);
    touch(
        &root,
        "Films/.0123456789abcdef0123456789abcdef01234567.parts",
        128,
    );
    let decision = deletion::bin_targets(
        &root,
        std::slice::from_ref(&folder),
        std::slice::from_ref(&movie),
        true,
        std::slice::from_ref(&root),
    );
    assert_eq!(
        decision.folders,
        [FolderDecision::Kept(KeptBecause::UnfinishedDownload)]
    );
    assert_eq!(decision.loose, [movie]);
    for sidecar in ["Poster.tmp", "Cover.temp", "Movie.srt", "Movie.part1.jpg"] {
        assert!(!unfinished_download(Path::new(sidecar)), "{sidecar}");
    }
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn uncatalogued_recordings_and_proxies_always_keep_the_folder() {
    use crate::Core::deletion::{self, FolderDecision, KeptBecause};
    let root = scratch_dir("other-recordings");
    let folder = root.join("Films");
    let movie = touch(&root, "Films/Selected (2016).mkv", 400);
    for name in [
        "Show S01E03.TS.001",
        "Show S01E03.ts.002",
        "Video.m2ts.0001",
        "GL010434.LRV",
        "DJI0001.lrf",
        "Footage.bak",
    ] {
        let other = touch(&root, &format!("Films/{name}"), 128);
        if name.ends_with(".bak") {
            let mut packets = vec![0xff; 188 * 8];
            for packet in packets.as_chunks_mut::<188>().0 {
                packet[..4].copy_from_slice(&[0x47, 0, 0x42, 0x10]);
            }
            fs::write(&other, packets).unwrap();
        }
        for ignore in [false, true] {
            let targets = deletion::bin_targets(
                &root,
                std::slice::from_ref(&folder),
                std::slice::from_ref(&movie),
                ignore,
                std::slice::from_ref(&root),
            );
            assert_eq!(
                targets.folders,
                [FolderDecision::Kept(KeptBecause::AnotherVideo)],
                "{name}"
            );
            assert_eq!(targets.loose.as_slice(), std::slice::from_ref(&movie));
        }
        fs::remove_file(other).unwrap();
    }
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn companion_clips_must_not_conflict_with_provider_ids() {
    use crate::Core::deletion::{self, FolderDecision, KeptBecause};
    let root = scratch_dir("provider-clips");
    let folder = root.join("Films");
    for provider in ["imdb-tt", "tmdb-", "tvdb-"] {
        let movie = touch(
            &root,
            &format!("Films/Meadow (2016) {{{provider}1000001}}.mkv"),
            400,
        );
        for (tag, same) in [
            (format!("{{{provider}1000001}}"), true),
            (format!("{{{provider}1000002}}"), false),
            (format!("[{provider}1000002]"), false),
            (
                format!("{{{provider}1000001}} {{{provider}1000002}}"),
                false,
            ),
        ] {
            let trailer = touch(
                &root,
                &format!("Films/Meadow (2016) {tag}-trailer.mkv"),
                300,
            );
            for ignore in [true, false] {
                let targets = deletion::bin_targets(
                    &root,
                    std::slice::from_ref(&folder),
                    std::slice::from_ref(&movie),
                    ignore,
                    std::slice::from_ref(&root),
                );
                if same && ignore {
                    assert_eq!(targets.folders, [FolderDecision::Whole], "{tag}");
                } else {
                    assert_eq!(
                        targets.folders,
                        [FolderDecision::Kept(KeptBecause::AnotherVideo)],
                        "{tag}"
                    );
                    assert_eq!(targets.loose.as_slice(), std::slice::from_ref(&movie));
                }
            }
            fs::remove_file(trailer).unwrap();
        }
        fs::remove_file(movie).unwrap();
    }
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn repeated_id3_tags_cannot_turn_a_recording_into_a_missing_file() {
    let root = scratch_dir("repeated-id3");
    let key = "Recording.ts";
    let file = root.join(key);
    let mut packets = vec![0xff; 188 * 40];
    for packet in packets.as_chunks_mut::<188>().0 {
        packet[..4].copy_from_slice(&[0x47, 0, 0x42, 0x10]);
    }
    let mut tag = b"ID3\x04\0\0\0\0\0\x76".to_vec();
    tag.resize(128, 0);
    let mut catalog = AxonDirectoryCatalog::default();
    for count in [1, 4, 5, 6, 129, 8193] {
        let mut bytes = tag.repeat(count);
        bytes.extend_from_slice(&packets);
        fs::write(&file, bytes).unwrap();
        let scan = scan_directory(request(&root, snapshot_of(&catalog)), |_| {});
        if count == 8193 {
            // A probe beyond the work limit cannot authorise removal.
            assert!(scan.is_protected(key));
        } else {
            assert!(scan.seen_keys.contains(key), "{count}");
        }
        assert!(!scan.can_remove(key), "{count}");
        assert!(!review_still_valid(
            &scan,
            &[key.to_owned()],
            &AtomicBool::new(false)
        ));
        merge::apply_scan_result(&mut catalog, &scan);
        assert!(catalog.entries.contains_key(key), "{count}");
    }
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn id3_recordings_survive_delete_even_with_an_old_single_file_catalogue() {
    use crate::Core::deletion::{self, FolderDecision, KeptBecause};
    let root = scratch_dir("tagged-recording");
    let selected = "Films/Selected (2023).mkv";
    let other = "Films/Recording.ts";
    let movie = touch(&root, selected, 4000);
    let scan = || scan_directory(request(&root, ScanSnapshot::new()), |_| {});
    let mut catalog = AxonDirectoryCatalog::default();
    catalog.entries.extend(scan().resolved);
    let stale = deletion::plan(&catalog, selected).unwrap();
    assert_eq!(stale.folders.len(), 1);
    let folder = root.join(&stale.folders[0]);
    let check_folder = |reason| {
        for ignore_samples in [false, true] {
            let targets = deletion::bin_targets(
                &root,
                std::slice::from_ref(&folder),
                std::slice::from_ref(&movie),
                ignore_samples,
                std::slice::from_ref(&root),
            );
            assert_eq!(targets.folders, [FolderDecision::Kept(reason)]);
            assert_eq!(targets.loose.as_slice(), std::slice::from_ref(&movie));
        }
    };
    let mut packets = vec![0xff; 188 * 40];
    for packet in packets.as_chunks_mut::<188>().0 {
        packet[..4].copy_from_slice(&[0x47, 0, 0x42, 0x10]);
    }
    for start in [128usize, 8192, 8193, 16384, 65536] {
        let mut data = b"ID3\x04\0\0".to_vec();
        for shift in [21, 14, 7, 0] {
            data.push((((start - 10) >> shift) & 0x7f) as u8);
        }
        data.extend_from_slice(b"TIT2\0\0\0\x06\0\0\x03Title");
        data.resize(start, 0);
        data.extend_from_slice(&packets);
        fs::write(root.join(other), data).unwrap();
        let mut current = AxonDirectoryCatalog::default();
        current.entries.extend(scan().resolved);
        assert!(current.entries.contains_key(other), "tag size {start}");
        let plan = deletion::plan(&current, selected).unwrap();
        assert_eq!(plan.keys, [selected]);
        assert!(plan.folders.is_empty());
        check_folder(KeptBecause::AnotherVideo);
    }
    // Unidentified and truncated shared-extension files cannot authorise
    // moving the folder, even if their names suggest a related clip.
    fs::remove_file(root.join(other)).unwrap();
    let clip = root.join("Films/Selected (2023)-trailer.ts");
    for header in [b"ID3\x04\0\0\x7f\x7f\x7f\x7f", b"ID3\x04\0\0\x80\0\0\0"] {
        fs::write(&clip, header).unwrap();
        assert!(
            read_video_signature(&clip)
                .is_err_and(|err| err.kind() == std::io::ErrorKind::InvalidData)
        );
        check_folder(KeptBecause::Unreadable);
    }
    let mut opaque = vec![0; 32768];
    opaque.extend_from_slice(&packets);
    fs::write(&clip, opaque).unwrap();
    check_folder(KeptBecause::Unreadable);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_cached_shared_extension_still_needs_a_video_header() {
    let dir = scratch_dir("shared-replaced");
    let path = dir.join("Recording.ts");
    let mut data = vec![0xff; 188 * 40];
    for packet in data.chunks_mut(188) {
        packet[0] = 0x47;
    }
    fs::write(&path, &data).unwrap();
    let original = fs::metadata(&path).unwrap().modified().unwrap();
    let mut catalog = AxonDirectoryCatalog::default();
    let first = scan_directory(request(&dir, ScanSnapshot::new()), |_| {});
    merge::apply_scan_result(&mut catalog, &first);
    let snapshot = snapshot_of(&catalog);
    fs::write(&path, vec![b' '; data.len()]).unwrap();
    fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(original)
        .unwrap();
    assert_eq!(
        compute_fingerprint(&path),
        Some(snapshot["Recording.ts"].fingerprint)
    );
    let second = scan_directory(request(&dir, snapshot), |_| {});
    assert!(!second.seen_keys.contains("Recording.ts"));
    assert!(second.can_remove("Recording.ts"));
    assert!(review_still_valid(
        &second,
        &["Recording.ts".into()],
        &AtomicBool::new(false)
    ));
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_folder_that_could_not_be_read_is_named_inside_the_library() {
    let root = Path::new("library");
    assert_eq!(
        shown_folder(root, Some(&root.join("TV").join("Old Shows"))),
        format!("TV{}Old Shows", std::path::MAIN_SEPARATOR)
    );
    assert_eq!(shown_folder(root, Some(&root.join("Private"))), "Private");
    // The library's own folder, and a folder not known, by the library's path.
    assert_eq!(shown_folder(root, Some(root)), "library");
    assert_eq!(shown_folder(root, None), "library");
    assert_eq!(
        shown_key("TV/Old Shows"),
        format!("TV{}Old Shows", std::path::MAIN_SEPARATOR)
    );
    assert_eq!(shown_key("Private"), "Private");
}

/// A listing that fails partway gives walkdir's error no path, only the depth of the
/// entries it was listing: the trail names the folder from that depth. Every entry comes
/// from listing its parent, so the trail must give each entry's parent for its depth.
#[test]
fn the_walk_trail_knows_which_folder_is_being_listed() {
    let dir = scratch_dir("trail");
    touch(&dir, "A.2001.mkv", 1);
    touch(&dir, "Movies/B.2002.mkv", 1);
    touch(&dir, "Movies/Old/C.2003.mkv", 1);
    touch(&dir, "Movies/Old/Older/D.2004.mkv", 1);
    touch(&dir, "Movies/E.2005.mkv", 1);
    touch(&dir, "TV/Show/Season 01/Show.S01E01.mkv", 1);
    touch(&dir, "TV/F.2006.mkv", 1);
    fs::create_dir_all(dir.join("Empty")).unwrap();

    let mut trail = WalkTrail::default();
    assert_eq!(trail.listing(0), None);
    let mut checked = 0;
    for entry in WalkDir::new(&dir) {
        let entry = entry.unwrap();
        if entry.depth() > 0 {
            assert_eq!(
                trail.listing(entry.depth()),
                entry.path().parent(),
                "{}",
                entry.path().display()
            );
            checked += 1;
        }
        trail.note(&entry);
    }
    // Every file and folder under the library's own: 7 of each.
    assert_eq!(checked, 14);
    fs::remove_dir_all(&dir).ok();
}

/// A folder this user is not allowed to read is named by the look before a folder is added
/// and by the scan alike, and the scan keeps what is catalogued in it. (Not testable as
/// root, who reads every folder.)
#[cfg(unix)]
#[test]
fn folders_that_could_not_be_read_are_named() {
    use std::os::unix::fs::PermissionsExt;
    let dir = scratch_dir("unreadable");
    touch(&dir, "The.Matrix.1999.mkv", 10);
    touch(&dir, "Private/Hidden.Away.2001.mkv", 10);
    touch(&dir, "TV/Old Shows/Old.Show.S01E01.mkv", 10);
    touch(&dir, "TV/Chernobyl.S01E01.mkv", 10);
    let locked = [dir.join("Private"), dir.join("TV/Old Shows")];
    let set_mode = |path: &Path, mode: u32| {
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    };
    for folder in &locked {
        set_mode(folder, 0o000);
    }
    if fs::read_dir(&locked[0]).is_ok() {
        eprintln!("skipped: this user reads every folder");
        for folder in &locked {
            set_mode(folder, 0o755);
        }
        fs::remove_dir_all(&dir).ok();
        return;
    }

    let cancel = AtomicBool::new(false);
    let survey = survey_library(&dir, true, &cancel, |_| {});
    let mut named = survey.unreadable_folders.clone();
    named.sort();
    assert_eq!(
        named,
        vec!["Private".to_string(), "TV/Old Shows".to_string()]
    );
    assert_eq!(survey.video_files, 2);

    let scanned = scan_directory(request(&dir, ScanSnapshot::new()), |_| {});
    let mut keys = scanned.unreadable_dirs.to_vec();
    keys.sort();
    assert_eq!(
        keys,
        vec!["Private".to_string(), "TV/Old Shows".to_string()]
    );
    let mut shown: Vec<String> = keys.iter().map(|key| shown_key(key)).collect();
    shown.sort();
    assert_eq!(shown, named);
    assert!(scanned.is_protected("Private/Hidden.Away.2001.mkv"));
    assert!(!scanned.walk_incomplete);

    // The library's own folder, unreadable: there is nothing to look through.
    set_mode(&dir, 0o000);
    let survey = survey_library(&dir, true, &cancel, |_| {});
    set_mode(&dir, 0o755);
    assert_eq!(
        survey,
        LibrarySurvey {
            folder_missing: true,
            ..LibrarySurvey::default()
        }
    );

    for folder in &locked {
        set_mode(folder, 0o755);
    }
    fs::remove_dir_all(&dir).ok();
}

#[cfg(unix)]
#[test]
fn an_unavailable_video_does_not_hide_a_distinct_same_volume_addition() {
    let root = scratch_dir("unavailable-addition");
    let old = touch(&root, "Offline.mkv", 61);
    let stamp = fs::metadata(&old).unwrap().modified().unwrap();
    let mut library = AxonDirectoryCatalog::default();
    let first = scan_directory(request(&root, ScanSnapshot::new()), |_| {});
    merge::apply_scan_result(&mut library, &first);
    library
        .entries
        .get_mut("Offline.mkv")
        .unwrap()
        .set_watched(true);
    fs::rename(&old, root.join("offline.tmp")).unwrap();
    std::os::unix::fs::symlink(root.join("missing"), old).unwrap();
    let new = touch(&root, "Other.mkv", 61);
    fs::File::options()
        .write(true)
        .open(new)
        .unwrap()
        .set_modified(stamp)
        .unwrap();

    // A drive change or missing file number still leaves an ambiguity.
    let [drive, number] = library.entries["Offline.mkv"].fingerprint().object.unwrap();
    for object in [None, Some([drive ^ 1, number])] {
        let mut snapshot = snapshot_of(&library);
        snapshot.get_mut("Offline.mkv").unwrap().fingerprint.object = object;
        let pending = scan_directory(request(&root, snapshot), |_| {});
        assert!(pending.resolved.is_empty() && pending.is_protected("Offline.mkv"));
    }

    let scan = scan_directory(request(&root, snapshot_of(&library)), |_| {});
    assert!(scan.is_protected("Offline.mkv") && !scan.walk_incomplete);
    let summary = merge::apply_scan_result(&mut library, &scan);
    assert_eq!((summary.added, summary.pruned, summary.moved), (1, 0, 0));
    assert!(library.entries["Offline.mkv"].is_watched());
    assert!(!library.entries["Other.mkv"].is_watched());
    fs::remove_dir_all(root).unwrap();
}

#[cfg(unix)]
#[test]
fn a_playable_link_over_a_former_directory_cannot_stall_a_separate_rename() {
    let root = scratch_dir("linked-former-folder");
    let prior = "Season.mkv/Pilot.mkv";
    touch(&root, prior, 17);
    touch(&root, "Before.mkv", 21);
    let mut library = AxonDirectoryCatalog::default();
    let first = scan_directory(request(&root, ScanSnapshot::new()), |_| {});
    merge::apply_scan_result(&mut library, &first);
    library.entries.get_mut(prior).unwrap().set_watched(true);
    let folder = root.join("Season.mkv");
    fs::rename(&folder, root.join(".away")).unwrap();
    let video = touch(&root, ".store/Actual.mkv", 31);
    std::os::unix::fs::symlink(video, &folder).unwrap();
    fs::rename(root.join("Before.mkv"), root.join("After.mkv")).unwrap();
    let scan = scan_directory(request(&root, snapshot_of(&library)), |_| {});
    let missing: Vec<_> = library
        .entries
        .keys()
        .filter(|k| scan.can_remove(k))
        .cloned()
        .collect();
    assert_eq!(missing, ["Before.mkv"]);
    assert!(review_still_valid(&scan, &missing, &AtomicBool::new(false)));
    let summary = merge::apply_scan_result(&mut library, &scan);
    assert_eq!((summary.moved, summary.pruned), (1, 0));
    assert!(library.entries[prior].is_watched());
    fs::remove_file(folder).unwrap();
    fs::rename(root.join(".away"), root.join("Season.mkv")).unwrap();
    let restored = scan_directory(request(&root, snapshot_of(&library)), |_| {});
    assert!(!restored.is_protected(prior) && restored.seen_keys.contains(prior));
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn corrected_clock_does_not_spend_a_lookup_on_every_scan() {
    let now = UNMATCHED_RETRY_SECS * 2;
    let mut row = SnapshotEntry {
        fingerprint: FileFingerprint::default(),
        file_path: String::new(),
        raw_filename: String::new(),
        has_match: false,
        manual: false,
        last_lookup_unix_secs: now - 1,
        omdb_pending: false,
        is_episode: true,
        episode_to_rate: None,
        absolute_page: None,
        native_episode: None,
        misread: false,
        added_unix_secs: 0,
    };
    for provider in 0..3 {
        let since = Some(now + UNMATCHED_RETRY_SECS * 3);
        let asking = Asking {
            now,
            any_key: true,
            omdb_key: provider == 0,
            omdb_since: if provider == 0 { since } else { None },
            tvdb_since: if provider == 1 { since } else { None },
            tmdb_since: if provider == 2 { since } else { None },
        };
        row.last_lookup_unix_secs = now - 1;
        assert!(!looked_up_again(&row, true, asking));
        assert!(looked_up_again(&row, false, asking));
        row.last_lookup_unix_secs = now - UNMATCHED_RETRY_SECS;
        assert!(looked_up_again(&row, true, asking));
        row.last_lookup_unix_secs = now + 1;
        assert!(looked_up_again(&row, true, asking));
        row.last_lookup_unix_secs = 0;
        assert!(looked_up_again(&row, true, asking));
    }
}

fn tmdb_alone(base: &str) -> Lookup {
    use crate::Core::{omdb::OmdbClient, tmdb::TmdbClient, tvdb::TvdbClient};
    Lookup::with_clients(
        OmdbClient::with_endpoint(String::new(), None, format!("{base}/"), true),
        TvdbClient::with_endpoint(TvdbCredentials::default(), None, format!("{base}/v4"), true),
        TmdbClient::with_endpoint(TmdbToken::new("token"), None, format!("{base}/3"), true),
    )
}

/// TMDB's answers about the two films called The Thing. A search with a year finds that year's.
fn the_things() -> Vec<(&'static str, &'static str, u16, String)> {
    let hit = |id: u32, date: &str| {
        format!(r#"{{"id":{id},"title":"The Thing","release_date":"{date}"}}"#)
    };
    let (old, new) = (hit(1091, "1982-06-25"), hit(60935, "2011-10-12"));
    let film = |id: u32, date: &str, imdb: &str| {
        format!(
            r#"{{"id":{id},"title":"The Thing","release_date":"{date}","imdb_id":"{imdb}","runtime":100,"genres":[{{"name":"Horror"}}]}}"#
        )
    };
    let found = |hits: &str| format!(r#"{{"results":[{hits}]}}"#);
    vec![
        (
            "GET",
            "/3/movie/1091/credits",
            200,
            r#"{"id":1091,"crew":[]}"#.into(),
        ),
        (
            "GET",
            "/3/movie/60935/credits",
            200,
            r#"{"id":60935,"crew":[]}"#.into(),
        ),
        (
            "GET",
            "/3/movie/1091",
            200,
            film(1091, "1982-06-25", "tt0084787"),
        ),
        (
            "GET",
            "/3/movie/60935",
            200,
            film(60935, "2011-10-12", "tt0905372"),
        ),
        ("GET", "year=2011", 200, found(&new)),
        ("GET", "year=2001", 200, found("")),
        (
            "GET",
            "/3/search/movie",
            200,
            found(&format!("{old},{new}")),
        ),
    ]
}

fn the_first_thing(path: &Path, looked_up: u64) -> AxonCatalogRecord {
    let mut row = crate::Core::fixtures::movie("The Thing", "1982", "8.2", true);
    let AxonCatalogRecord::Movie {
        imdb_id,
        imdb_url,
        tmdb_id,
        last_lookup_unix_secs,
        ..
    } = &mut row
    else {
        unreachable!()
    };
    *imdb_id = "tt0084787".into();
    *imdb_url = "https://www.imdb.com/title/tt0084787/".into();
    *tmdb_id = "1091".into();
    *last_lookup_unix_secs = looked_up;
    row.set_raw_filename(file_name_of(path));
    row.set_file_path(path.display().to_string());
    row.set_fingerprint(compute_fingerprint(path).unwrap());
    row
}

fn tmdb_scan(
    dir: &Path,
    catalog: &AxonDirectoryCatalog,
    now: u64,
    routes: Vec<(&'static str, &'static str, u16, String)>,
) -> (ScanResult, Vec<String>) {
    let (base, seen) = test_server::serve(routes);
    let mut req = request(dir, snapshot_of(catalog));
    req.tmdb = TmdbToken::new("token");
    req.now = now;
    let result = scan_with(req, tmdb_alone(&base), |_| {});
    let asked = seen
        .lock()
        .unwrap()
        .iter()
        .map(|r| r.target.clone())
        .collect();
    (result, asked)
}

#[test]
fn a_remake_is_found_by_the_year_of_its_folder() {
    for (film, episode, id, year) in [
        ("The Thing (2011)/The Thing.mkv", None, 60935, 2011),
        ("The Thing/The.Thing.1080p.mkv", None, 1091, 1982),
        // The show began in 2011. That says nothing about the film beside its episodes.
        (
            "The Thing (2011)/The Thing.mkv",
            Some("The Thing (2011)/Season 1/The Thing S01E01.mkv"),
            1091,
            1982,
        ),
        // An extra is no episode of a show called The Thing.
        (
            "The Thing (2011)/The Thing.mkv",
            Some("The Thing (2011)/Making Of/Episode 1.mkv"),
            60935,
            2011,
        ),
    ] {
        let dir = scratch_dir("folder-year");
        touch(&dir, film, 51);
        if let Some(episode) = episode {
            touch(&dir, episode, 52);
        }
        let mut routes = the_things();
        routes.push(("GET", "/3/search/tv", 200, r#"{"results":[]}"#.into()));
        let (scan, asked) = tmdb_scan(&dir, &Default::default(), 1_800_000_000, routes);
        let (_, row) = scan.resolved.iter().find(|(key, _)| key == film).unwrap();
        assert_eq!(
            row.movie_tmdb_id(),
            Some(id),
            "{film} {episode:?} {asked:?}"
        );
        assert_eq!(row.start_year_num(), year);
        fs::remove_dir_all(dir).unwrap();
    }
}

#[test]
fn a_film_matched_without_its_folders_year_is_checked_again_and_keeps_its_history() {
    const NOW: u64 = 1_800_000_000;
    let dir = scratch_dir("folder-year-again");
    let key = "The Thing (2011)/The Thing.mkv";
    let path = touch(&dir, key, 51);
    let catalog = |row| AxonDirectoryCatalog {
        library_root: dir.to_string_lossy().into_owned(),
        entries: BTreeMap::from([(key.to_owned(), row)]),
        ..Default::default()
    };
    for looked_up in [0, NAMES_SINCE - 1, NOW - UNMATCHED_RETRY_SECS] {
        let mut library = catalog(the_first_thing(&path, looked_up));
        let (scan, asked) = tmdb_scan(&dir, &library, NOW, the_things());
        assert!(asked[0].contains("year=2011"), "{asked:?}");
        merge::apply_scan_result(&mut library, &scan);
        let row = &library.entries[key];
        assert_eq!(row.movie_tmdb_id(), Some(60935));
        assert_eq!(row.start_year_num(), 2011);
        assert!(row.is_watched());
        // Now the match agrees with the folder and is left alone.
        let (scan, asked) = tmdb_scan(&dir, &library, NOW + 1, the_things());
        assert!(asked.is_empty() && scan.cached_count == 1, "{asked:?}");
    }
    // A match chosen by hand, and one that was checked a moment ago, stay without a request.
    let mut chosen = the_first_thing(&path, 0);
    chosen.set_manual_match(true);
    for row in [chosen, the_first_thing(&path, NOW - 1)] {
        let (_, asked) = tmdb_scan(&dir, &catalog(row), NOW, the_things());
        assert!(asked.is_empty(), "{asked:?}");
    }
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_match_stays_when_no_film_of_the_folders_year_is_known() {
    const NOW: u64 = 1_800_000_000;
    let dir = scratch_dir("folder-year-unknown");
    let key = "The Thing (2001)/The Thing.mkv";
    let path = touch(&dir, key, 52);
    let mut library = AxonDirectoryCatalog {
        library_root: dir.to_string_lossy().into_owned(),
        entries: BTreeMap::from([(key.to_owned(), the_first_thing(&path, 7))]),
        ..Default::default()
    };
    let (scan, asked) = tmdb_scan(&dir, &library, NOW, the_things());
    assert!(!asked.is_empty());
    let changed = merge::apply_scan_result(&mut library, &scan);
    let row = &library.entries[key];
    assert_eq!(row.movie_tmdb_id(), Some(1091));
    assert_eq!(row.last_lookup_unix_secs(), NOW);
    assert!(changed.edits.keys.contains(key), "the date has to be saved");
    let (_, asked) = tmdb_scan(&dir, &library, NOW + 3600, the_things());
    assert!(asked.is_empty(), "{asked:?}");
    let (_, asked) = tmdb_scan(&dir, &library, NOW + UNMATCHED_RETRY_SECS, the_things());
    assert!(!asked.is_empty());
    fs::remove_dir_all(dir).unwrap();
}

/// TMDB's answers about the show called Meadow, whose second season has five episodes.
fn the_meadow() -> Vec<(&'static str, &'static str, u16, String)> {
    let row = |n: u32| {
        format!(
            r#"{{"id":{},"episode_number":{n},"name":"Part {n}","air_date":"2024-03-{:02}"}}"#,
            200 + n,
            10 + n
        )
    };
    let rows: Vec<String> = (1..=5).map(row).collect();
    let mut routes = vec![
        (
            "GET",
            "/3/search/tv",
            200,
            r#"{"results":[{"id":77,"name":"Meadow","first_air_date":"2023-01-01"}]}"#.to_string(),
        ),
        (
            "GET",
            "/3/tv/77?append_to_response=external_ids",
            200,
            r#"{"id":77,"name":"Meadow","first_air_date":"2023-01-01","seasons":[
                {"season_number":1,"episode_count":0,"air_date":"2023-01-01"},
                {"season_number":2,"episode_count":5,"air_date":"2024-03-11"}]}"#
                .to_string(),
        ),
        (
            "GET",
            "/3/tv/77/season/2",
            200,
            format!(r#"{{"episodes":[{}]}}"#, rows.join(",")),
        ),
    ];
    // The search for a film finds nothing, however often it is asked.
    for _ in 0..4 {
        routes.push((
            "GET",
            "/3/search/movie",
            200,
            r#"{"results":[]}"#.to_string(),
        ));
    }
    routes
}

#[test]
fn a_number_that_holds_its_season_is_read_with_the_files_beside_it() {
    let dir = scratch_dir("split-numbers");
    touch(&dir, "Old/Season 2/201 - One.mkv", 1);
    touch(&dir, "Old/Season 2/205 - Five.mkv", 2);
    touch(&dir, "Old/Season 2/Extras/01 - Bonus.mkv", 3);
    touch(&dir, "Long/Season 2/205.mkv", 4);
    for number in [1, 99, 100, 204, 206] {
        touch(&dir, &format!("Long/Season 2/{number:03}.mkv"), 5);
    }
    let result = scan_directory(request(&dir, ScanSnapshot::new()), |_| {});
    let numbers: Vec<_> = result
        .resolved
        .iter()
        .map(|(key, row)| (key.as_str(), row.episode_numbers().unwrap().1))
        .collect();
    assert_eq!(
        numbers,
        [
            ("Long/Season 2/001.mkv", 1),
            ("Long/Season 2/099.mkv", 99),
            ("Long/Season 2/100.mkv", 100),
            ("Long/Season 2/204.mkv", 204),
            ("Long/Season 2/205.mkv", 205),
            ("Long/Season 2/206.mkv", 206),
            ("Old/Season 2/201 - One.mkv", 1),
            ("Old/Season 2/205 - Five.mkv", 5),
        ]
    );
    // Fix Match goes by what the scan read.
    let mut library = AxonDirectoryCatalog::default();
    merge::apply_scan_result(&mut library, &result);
    for (key, number) in [
        ("Long/Season 2/205.mkv", 205),
        ("Old/Season 2/205 - Five.mkv", 5),
    ] {
        let (_, files) = crate::Core::rematch::Selection::capture(&library, key).into_work();
        let read = files[key].lookup_input(&models::library_path(&dir, key), &dir);
        assert_eq!(
            (read.season, read.episode),
            (Some(2), Some(number)),
            "{key}"
        );
    }
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn matches_from_before_a_name_was_read_in_full_are_looked_up_again() {
    const NOW: u64 = 1_800_000_000;
    let film = |path: &Path, last| {
        let mut row = the_first_thing(path, last);
        row.set_fingerprint(compute_fingerprint(path).unwrap());
        row
    };
    for (key, position) in [
        ("Meadow/Meadow - 02 - Title.mkv", (None, 2)),
        ("Meadow/Season 2 (1080p)/02 - Title.mkv", (Some(2), 2)),
        ("Meadow/Meadow.2024.03.12.Title.mkv", (Some(2), 2)),
    ] {
        let dir = scratch_dir("read-anew");
        let path = touch(&dir, key, 51);
        let library = |row| AxonDirectoryCatalog {
            library_root: dir.to_string_lossy().into_owned(),
            entries: BTreeMap::from([(key.to_owned(), row)]),
            ..Default::default()
        };
        let mut saved = library(film(&path, 7));
        let (scan, asked) = tmdb_scan(&dir, &saved, NOW, the_meadow());
        merge::apply_scan_result(&mut saved, &scan);
        let row = &saved.entries[key];
        assert_eq!(row.episode_numbers(), Some(position), "{key} {asked:?}");
        assert!(row.has_match() && row.is_watched(), "{key}");
        // It agrees with its name now.
        let (scan, asked) = tmdb_scan(&dir, &saved, NOW + 1, the_meadow());
        assert!(
            asked.is_empty() && scan.cached_count == 1,
            "{key} {asked:?}"
        );
        // A match chosen by hand stays, and so does one that no service can replace.
        let mut chosen = film(&path, 7);
        chosen.set_manual_match(true);
        let (_, asked) = tmdb_scan(&dir, &library(chosen), NOW, the_meadow());
        assert!(asked.is_empty(), "{key} {asked:?}");
        let mut saved = library(film(&path, 7));
        let nothing = || vec![("GET", "/3/search/tv", 200, r#"{"results":[]}"#.to_string())];
        let (scan, asked) = tmdb_scan(&dir, &saved, NOW, nothing());
        assert!(!asked.is_empty());
        merge::apply_scan_result(&mut saved, &scan);
        assert_eq!(saved.entries[key].movie_tmdb_id(), Some(1091), "{key}");
        let (_, asked) = tmdb_scan(&dir, &saved, NOW + 3600, nothing());
        assert!(asked.is_empty(), "{key} {asked:?}");
        fs::remove_dir_all(dir).unwrap();
    }
}

#[test]
fn an_episode_matched_under_a_number_with_its_season_in_it_is_looked_up_once() {
    const NOW: u64 = 1_800_000_000;
    let dir = scratch_dir("split-again");
    let key = "Meadow/Season 2/202 - Title.mkv";
    let path = touch(&dir, key, 51);
    let mut row = crate::Core::fixtures::episode("", "2023", 2, 202);
    if let AxonCatalogRecord::TvSeriesEpisode {
        show_name,
        series_tmdb_id,
        last_lookup_unix_secs,
        ..
    } = &mut row
    {
        *show_name = "Meadow".into();
        *series_tmdb_id = "77".into();
        *last_lookup_unix_secs = 7;
    }
    row.set_raw_filename(file_name_of(&path));
    row.set_file_path(path.display().to_string());
    row.set_fingerprint(compute_fingerprint(&path).unwrap());
    row.set_watched(true);
    let mut library = AxonDirectoryCatalog {
        library_root: dir.to_string_lossy().into_owned(),
        entries: BTreeMap::from([(key.to_owned(), row.clone())]),
        ..Default::default()
    };
    let (scan, _) = tmdb_scan(&dir, &library, NOW, the_meadow());
    merge::apply_scan_result(&mut library, &scan);
    let found = &library.entries[key];
    assert_eq!(found.episode_numbers(), Some((Some(2), 2)));
    assert!(
        matches!(found, AxonCatalogRecord::TvSeriesEpisode { episode_tmdb_id, .. }
        if episode_tmdb_id == "202")
    );
    assert!(found.is_watched());

    // Beside episode 1 it is number 202, and one look is enough.
    touch(&dir, "Meadow/Season 2/001.mkv", 52);
    library.entries.insert(key.to_owned(), row);
    for (now, asks) in [(NOW, true), (NOW + 2 * UNMATCHED_RETRY_SECS, false)] {
        let mut req = request(&dir, snapshot_of(&library));
        req.now = now;
        let due = req.snapshot[key].misread;
        assert_eq!(due, asks);
        let (scan, _) = tmdb_scan(&dir, &library, now, the_meadow());
        merge::apply_scan_result(&mut library, &scan);
        assert_eq!(library.entries[key].episode_numbers(), Some((Some(2), 202)));
    }
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_daily_show_waits_as_a_show_until_its_day_is_known() {
    const NOW: u64 = 1_800_000_000;
    let dir = scratch_dir("daily");
    let keys = [
        "Meadow/Meadow.2024.03.12.Title.mkv",
        "Meadow/Meadow.2024.03.20.Later.mkv",
    ];
    for (size, key) in (51..).zip(keys) {
        touch(&dir, key, size);
    }
    let mut library = AxonDirectoryCatalog {
        library_root: dir.to_string_lossy().into_owned(),
        ..Default::default()
    };
    // Without a key the two are one show, in the order of their days.
    let result = scan_directory(request(&dir, ScanSnapshot::new()), |_| {});
    merge::apply_scan_result(&mut library, &result);
    library.reindex_series();
    let days: Vec<_> = keys
        .iter()
        .map(|key| library.entries[*key].episode_numbers().unwrap())
        .collect();
    assert_eq!(days, [(None, 20240312), (None, 20240320)]);
    let groups: BTreeSet<_> = library
        .entries
        .values()
        .map(|row| library.series_links.key(row))
        .collect();
    assert_eq!(groups.len(), 1);
    let row = library.entries.get_mut(keys[0]).unwrap();
    row.set_watched(true);
    row.set_shelf_genre("Comedy".into());

    let (scan, _) = tmdb_scan(&dir, &library, NOW, the_meadow());
    merge::apply_scan_result(&mut library, &scan);
    let known = &library.entries[keys[0]];
    assert_eq!(known.episode_numbers(), Some((Some(2), 2)));
    assert!(known.is_watched() && known.shelf_genre() == "Comedy");
    let unknown = &library.entries[keys[1]];
    assert!(!unknown.has_match());
    assert_eq!(unknown.episode_numbers(), Some((None, 20240320)));
    // The unknown day is asked about again after a week, as any title is.
    let (_, asked) = tmdb_scan(&dir, &library, NOW + 60, the_meadow());
    assert!(asked.is_empty(), "{asked:?}");
    let (_, asked) = tmdb_scan(&dir, &library, NOW + UNMATCHED_RETRY_SECS, the_meadow());
    assert!(!asked.is_empty());
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn the_show_called_extras_is_scanned_and_extras_are_not() {
    let dir = scratch_dir("extras-show");
    let show = [
        "Extras/Extras - S01E01 - Ben Stiller.mkv",
        "Extras/Season 2/04 - Title.mkv",
        "Extras/Season 2/Extras.S02E05.mkv",
    ];
    for file in show {
        touch(&dir, file, 1);
    }
    for file in [
        "Arrival (2016)/Extras/Making of.mkv",
        "Extras/Making of.mkv",
        "Extras/Season 2/Bloopers.mkv",
    ] {
        touch(&dir, file, 2);
    }
    let result = scan_directory(request(&dir, ScanSnapshot::new()), |_| {});
    let found: Vec<_> = result
        .resolved
        .iter()
        .map(|(key, _)| key.as_str())
        .collect();
    assert_eq!(found, show);
    for (_, row) in &result.resolved {
        assert!(
            matches!(row, AxonCatalogRecord::TvSeriesEpisode { show_name, .. }
            if show_name == "Extras")
        );
    }
    fs::remove_dir_all(dir).unwrap();
}
