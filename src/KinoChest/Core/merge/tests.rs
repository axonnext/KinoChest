fn provider_order() -> AxonDirectoryCatalog {
    let mut catalog = catalog_with(vec![]);
    let keys = ["a", "b", "c"];
    for (i, key) in keys.iter().enumerate() {
        let mut e = episode("tt1234567", "1994");
        if let AxonCatalogRecord::TvSeriesEpisode {
            episode_number,
            raw_filename,
            episode_name,
            episode_tvdb_id,
            series_tvdb_id,
            watched,
            ..
        } = &mut e
        {
            *episode_number = i as u32 + 4;
            *raw_filename = format!(
                "Show.S01E0{}.{}.1080p.mkv",
                i + 4,
                ["First Light", "Second Wind", "Third Time"][i]
            );
            *episode_name = ["Second Wind (1)", "Third Time (2)", "First Light"][i].into();
            *episode_tvdb_id = (i + 10).to_string();
            *series_tvdb_id = "777".into();
            *watched = i == 0;
        }
        e.set_file_path(format!("/lib/{}", e.raw_filename()));
        e.set_fingerprint(FileFingerprint {
            size_bytes: 100 + i as u64,
            modified_unix_secs: 17,
            object: Some([9, i as u64 + 1]),
            ..FileFingerprint::default()
        });
        catalog.entries.insert(key.to_string(), e);
    }
    catalog
}

#[test]
fn a_closed_title_rotation_restores_the_right_episode_per_file() {
    let mut catalog = provider_order();
    let keys = ["a", "b", "c"];
    apply_scan_result(&mut catalog, &result_seeing(&keys));
    for (i, key) in keys.iter().enumerate() {
        let e = &catalog.entries[*key];
        assert_eq!(e.is_watched(), i == 0);
        assert_eq!(e.episode_numbers(), Some((Some(1), i as u32 + 4)));
        assert!(
            matches!(e,AxonCatalogRecord::TvSeriesEpisode{episode_tvdb_id,..} if episode_tvdb_id==["12","10","11"][i])
        );
    }
}

fn rated_file_order() -> AxonDirectoryCatalog {
    let mut catalog = provider_order();
    let keys = ["a", "b", "c"];
    apply_scan_result(&mut catalog, &result_seeing(&keys));
    for (i, key) in keys.iter().enumerate() {
        let row = catalog.entries.get_mut(*key).unwrap();
        assert!(row.set_episode_imdb_id(&format!("tt123450{}", i + 4)));
        row.set_title_imdb_rating(["7.1", "7.2", "7.3"][i]);
        row.set_imdb_listed_unix_secs(50);
        row.set_imdb_rated_unix_secs(60);
        row.set_watched(i == 1);
        row.set_added_unix_secs(70 + i as u64);
        row.set_shelf_genre("Animation".into());
    }
    catalog
}

#[test]
fn partial_and_complete_provider_refreshes_preserve_corrected_ids_and_ratings() {
    let provider = provider_order();
    let keys = ["a", "b", "c"];
    for mask in 1..=7 {
        let mut catalog = rated_file_order();
        let before = catalog.entries.clone();
        let mut scan = result_seeing(&keys);
        for (i, key) in keys.iter().enumerate() {
            if mask & (1 << i) != 0 {
                scan.resolved
                    .push((key.to_string(), provider.entries[*key].clone()));
            }
        }
        apply_scan_result(&mut catalog, &scan);
        assert_eq!(catalog.entries, before, "refreshed subset {mask}");
        assert!(!apply_scan_result(&mut catalog, &scan).changed());
    }
}

fn lost_parent_fixture() -> AxonDirectoryCatalog {
    let mut catalog = provider_order();
    for row in catalog.entries.values_mut() {
        if let AxonCatalogRecord::TvSeriesEpisode {
            series_imdb_id,
            series_imdb_url,
            ..
        } = row
        {
            series_imdb_id.clear();
            series_imdb_url.clear();
        }
    }
    for (key, n) in [("p", 1), ("q", 2)] {
        let mut anchor = episode("tt1234567", "1994");
        if let AxonCatalogRecord::TvSeriesEpisode {
            series_tvdb_id,
            episode_tvdb_id,
            episode_number,
            episode_name,
            raw_filename,
            ..
        } = &mut anchor
        {
            *series_tvdb_id = "777".into();
            *episode_tvdb_id = format!("{n}");
            *episode_number = n;
            *episode_name = format!("Earlier {n}");
            *raw_filename = format!("Show.S01E0{n}.Earlier {n}.mkv");
        }
        assert!(anchor.set_episode_imdb_id(&format!("tt123450{n}")));
        catalog.entries.insert(key.into(), anchor);
    }
    catalog
}

fn incomplete_return(mask: u32) -> AxonDirectoryCatalog {
    let mut catalog = lost_parent_fixture();
    for (i, key) in ["a", "b", "c"].iter().enumerate() {
        if mask & (1 << i) == 0 {
            catalog.entries.insert(
                (*key).into(),
                rated_file_order().entries.remove(*key).unwrap(),
            );
        }
    }
    for key in ["p", "q"] {
        catalog
            .entries
            .get_mut(key)
            .unwrap()
            .set_title_imdb_rating("6.4");
    }
    apply_scan_result(&mut catalog, &result_seeing(&["a", "b", "c", "p", "q"]));
    catalog
}

fn recovery_lookup(catalog: &AxonDirectoryCatalog, ambiguous: bool) -> imdb_data::MissingRatings {
    let rows = [
        (4, 5, "Second Wind"),
        (5, 6, "Third Time"),
        (6, 4, "First Light"),
        (7, 7, "First Light"),
    ];
    recovery_rows(catalog, &rows[..if ambiguous { 4 } else { 3 }])
}

fn recovery_rows(
    catalog: &AxonDirectoryCatalog,
    rows: &[(u32, u32, &str)],
) -> imdb_data::MissingRatings {
    use std::io::Write;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "kinochest-recovery-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir(&dir).unwrap();
    let mut listing = "tconst\tparentTconst\tseasonNumber\tepisodeNumber\n".to_owned();
    let mut names =
        "tconst\ttitleType\tprimaryTitle\toriginalTitle\tisAdult\tstartYear\tendYear\truntimeMinutes\tgenres\n"
            .to_owned();
    let mut ratings = "tconst\taverageRating\tnumVotes\n".to_owned();
    for &(pos, n, title) in rows {
        let id = format!("tt123450{n}");
        listing.push_str(&format!("{id}\ttt1234567\t1\t{pos}\n"));
        names.push_str(&format!(
            "{id}\ttvEpisode\t{title}\t{title}\t0\t1994\t\\N\t24\tDrama\n"
        ));
        ratings.push_str(&format!("{id}\t7.{}\t50\n", n - 3));
    }
    for (name, rows) in [
        ("episode", listing),
        ("basics", names),
        ("ratings", ratings),
    ] {
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        gz.write_all(rows.as_bytes()).unwrap();
        std::fs::write(
            dir.join(format!("title.{name}.tsv.gz")),
            gz.finish().unwrap(),
        )
        .unwrap();
    }
    let found = imdb_data::find_missing_in(catalog, 500, &AtomicBool::new(false), &dir);
    std::fs::remove_dir_all(dir).unwrap();
    found.unwrap()
}

fn without_links(row: &mut AxonCatalogRecord, name: &str) {
    if let AxonCatalogRecord::TvSeriesEpisode {
        series_imdb_id,
        series_imdb_url,
        episode_imdb_id,
        episode_imdb_url,
        episode_name,
        details,
        ..
    } = row
    {
        series_imdb_id.clear();
        series_imdb_url.clear();
        episode_imdb_id.clear();
        episode_imdb_url.clear();
        details.imdb_rating.clear();
        *episode_name = name.to_owned();
    }
}

const STORED: &str = "One Bright Night in Town";
const LABEL: &str = "One Quiet Night in Town";
const NEIGHBOURS: [(u32, u32, &str); 3] =
    [(4, 4, "First Light"), (5, 5, STORED), (6, 6, "Third Time")];
fn word_variant() -> AxonDirectoryCatalog {
    let mut catalog = rated_file_order();
    let row = catalog.entries.get_mut("b").unwrap();
    without_links(row, STORED);
    row.set_raw_filename(format!("Show.S01E05.{LABEL}.mkv"));
    row.set_file_path(format!("/lib/{}", row.raw_filename()));
    catalog
}

#[test]
fn recovery_neighbours_and_hidden_vetoes_span_catalogue_windows() {
    resources::worker_limit();
    let fixture = word_variant();
    let mut catalog = catalog_with(vec![]);
    // Put each gap and its earlier witness before a window boundary.
    // The later witness, then the hidden vetoes, arrive afterwards.
    let filler = movie("Away", "", false);
    for i in 0..parallel::ROW_BATCH {
        catalog
            .entries
            .insert(format!("between-{i}"), filler.clone());
    }
    let mut scan = ScanResult::default();
    for show in 1..=87u64 {
        for (suffix, template) in &fixture.entries {
            let mut row = template.clone();
            if let AxonCatalogRecord::TvSeriesEpisode {
                episode_number,
                series_tvdb_id,
                episode_tvdb_id,
                episode_imdb_id,
                episode_imdb_url,
                ..
            } = &mut row
            {
                let number = show * 10 + u64::from(*episode_number);
                *series_tvdb_id = show.to_string();
                *episode_tvdb_id = number.to_string();
                if suffix != "b" {
                    *episode_imdb_id = imdb_data::title_id(2_000_000 + number);
                    *episode_imdb_url = omdb::imdb_title_url(episode_imdb_id);
                    restore_parent(&mut row, 1_000_000 + show);
                }
            }
            let key = format!("{suffix}{show:02}");
            scan.seen_keys.insert(key.clone());
            catalog.entries.insert(key, row);
        }
    }
    let mut hidden = BTreeMap::new();
    // A broken parent or a duplicated native episode in an otherwise
    // unrequested season can each rule out an earlier proposal.
    for (key, broken) in [("b01", true), ("b02", false)] {
        let mut row = catalog.entries[key].clone();
        if let AxonCatalogRecord::TvSeriesEpisode {
            series_imdb_id,
            episode_tvdb_id,
            season_number,
            ..
        } = &mut row
        {
            *season_number = Some(2);
            if broken {
                *series_imdb_id = "invalid".into();
                episode_tvdb_id.clear();
            }
        }
        hidden.insert(format!("hidden-{key}"), row);
    }
    // An IMDb-only claimant in a different slot disputes the witness,
    // even though it supplies no TVDb ID for grouping.
    let mut rival = catalog.entries["a03"].clone();
    if let AxonCatalogRecord::TvSeriesEpisode {
        series_tvdb_id,
        episode_tvdb_id,
        episode_number,
        ..
    } = &mut rival
    {
        series_tvdb_id.clear();
        episode_tvdb_id.clear();
        *episode_number = 99;
    }
    hidden.insert("rival".to_owned(), rival);
    let proposals = rating_recoveries(&catalog, &hidden);
    let parents = lost_cycle_parents(&catalog, &hidden, &scan, &HashSet::new());
    let expected: Vec<_> = (4..=87).map(|n| format!("b{n:02}")).collect();
    assert!(proposals.keys().eq(expected.iter()));
    assert!(parents.keys().eq(expected.iter()));
    for (show, key) in (4..=87u64).zip(expected) {
        let result = &proposals[&key];
        assert_eq!(parents[&key], 1_000_000 + show);
        assert_eq!(series_identity(&result.row), Some(Some(parents[&key])));
        let check = result.check.as_ref().unwrap();
        assert_eq!(check.neighbours[0].key, format!("a{show:02}"));
        assert_eq!(check.neighbours[1].key, format!("c{show:02}"));
        assert_eq!(series_identity(&catalog.entries[&key]), Some(None));
    }
}

#[test]
fn a_long_season_keeps_manual_slot_conflicts_and_rejects_overflow() {
    resources::worker_limit();
    let mut catalog = word_variant();
    let mut other = episode("tt1234567", "1994");
    other.set_manual_match(true);
    if let AxonCatalogRecord::TvSeriesEpisode {
        series_tvdb_id,
        episode_number,
        ..
    } = &mut other
    {
        *series_tvdb_id = "777".into();
        *episode_number = 50;
    }
    for i in 0..996 {
        catalog.entries.insert(format!("spare-{i}"), other.clone());
    }
    let clean = rating_recoveries(&catalog, &BTreeMap::new());
    assert!(clean["b"].check.is_some());
    let mut hidden = BTreeMap::from([("clip".into(), other.clone())]);
    assert!(rating_recoveries(&catalog, &hidden).contains_key("b"));
    if let Some(AxonCatalogRecord::TvSeriesEpisode { episode_number, .. }) = hidden.get_mut("clip")
    {
        *episode_number = 4;
    }
    assert!(rating_recoveries(&catalog, &hidden).is_empty());
    hidden.insert("clip".into(), other.clone());
    hidden.insert("excess".into(), other);
    assert!(rating_recoveries(&catalog, &hidden).is_empty());
}

#[test]
fn a_single_word_difference_needs_both_neighbours_and_the_exact_stored_title() {
    let mut original = word_variant();
    let answer = recovery_rows(&original, &NEIGHBOURS);
    assert_eq!(imdb_data::apply_missing(&mut original, &answer), ["b"]);
    let saved = &original.entries["b"];
    assert_eq!(saved.title_imdb_id(), "tt1234505");
    assert_eq!(saved.details().imdb_rating, "7.2");
    assert!(
        matches!(saved,AxonCatalogRecord::TvSeriesEpisode {episode_name,..} if episode_name==STORED)
    );
    let mut fresh = saved.clone();
    if let AxonCatalogRecord::TvSeriesEpisode {
        episode_name,
        episode_tvdb_id,
        episode_imdb_id,
        episode_imdb_url,
        details,
        ..
    } = &mut fresh
    {
        *episode_name = LABEL.into();
        episode_tvdb_id.clear();
        episode_imdb_id.clear();
        episode_imdb_url.clear();
        details.imdb_rating.clear();
    }
    keep_episode_on_series_reply(&mut fresh, saved);
    assert_eq!(fresh.title_imdb_id(), "tt1234505");
    assert_eq!(fresh.details().imdb_rating, "7.2");
    assert!(
        matches!(fresh,AxonCatalogRecord::TvSeriesEpisode {episode_name,..} if episode_name==STORED)
    );
}

#[test]
fn unsafe_or_ambiguous_word_variants_leave_the_original_file_alone() {
    for issue in [
        "other title",
        "other id",
        "moved",
        "duplicate",
        "variant",
        "inexact",
        "other neighbour",
        "same slot",
    ] {
        let mut rows = NEIGHBOURS.to_vec();
        match issue {
            "other title" => rows[0].2 = "Other Title",
            "other id" => rows[2].1 = 8,
            "moved" => rows[1].0 = 9,
            "duplicate" => rows.push((7, 7, STORED)),
            "variant" => rows.push((7, 7, LABEL)),
            "inexact" => rows[1].2 = "One Bright Night in Town!",
            "other neighbour" => rows.push((7, 7, "First Light")),
            "same slot" => rows.push((5, 7, "Unrelated")),
            _ => unreachable!(),
        }
        let mut catalog = word_variant();
        let before = catalog.entries.clone();
        let found = recovery_rows(&catalog, &rows);
        assert!(
            imdb_data::apply_missing(&mut catalog, &found).is_empty(),
            "{issue}"
        );
        assert_eq!(catalog.entries, before);
    }
    for name in [
        "A Bright Night in Town",
        "One Quiet Day in Town",
        "One Bright Night in Space",
        "One Two Night in Town",
        "One 2 Night in Town",
    ] {
        assert!(!interior_word_variant(STORED, name));
    }
    assert!(!interior_word_variant(
        "The Show Part Two Today",
        "The Show Part Three Today"
    ));
    // Letter case changes no word: the label differs in its one word in every case, and a
    // label differing only in case differs in none.
    for variant in shelf::case_variants(LABEL) {
        assert!(interior_word_variant(STORED, &variant), "{variant}");
    }
    for variant in shelf::case_variants(STORED) {
        assert!(!interior_word_variant(STORED, &variant), "{variant}");
    }
}

#[test]
fn changing_a_witness_while_the_lookup_runs_blocks_the_repair() {
    let initial = word_variant();
    let answer = recovery_rows(&initial, &NEIGHBOURS);
    for issue in [
        "missing",
        "manual",
        "replaced",
        "duplicate label",
        "year",
        "show",
        "number",
        "remake",
        "unrelated",
    ] {
        let mut catalog = initial.clone();
        let mut hidden = BTreeMap::new();
        match issue {
            "missing" => {
                catalog.entries.remove("a");
            }
            "manual" => catalog.entries.get_mut("c").unwrap().set_manual_match(true),
            "replaced" => catalog
                .entries
                .get_mut("a")
                .unwrap()
                .set_fingerprint(*initial.entries["b"].fingerprint()),
            "duplicate label" => {
                let mut other = initial.entries["a"].clone();
                if let AxonCatalogRecord::TvSeriesEpisode {
                    episode_name,
                    episode_number,
                    episode_tvdb_id,
                    episode_imdb_id,
                    episode_imdb_url,
                    ..
                } = &mut other
                {
                    *episode_number = 7;
                    *episode_name = "Another".into();
                    *episode_tvdb_id = "14".into();
                    *episode_imdb_id = "tt1234507".into();
                    episode_imdb_url.clear();
                }
                other.set_raw_filename(format!("Show.S01E07.{LABEL}.mkv"));
                other.set_manual_match(true);
                hidden.insert("extra".into(), other);
            }
            "remake" | "unrelated" => {
                if let AxonCatalogRecord::TvSeriesEpisode {
                    show_name,
                    raw_filename,
                    year_display,
                    ..
                } = catalog.entries.get_mut("a").unwrap()
                {
                    if issue == "remake" {
                        *year_display = "2000".to_string();
                    } else {
                        *show_name = "Other".to_string();
                        *raw_filename = "Other.S01E04.First Light.mkv".into();
                    }
                }
                assert!(!rating_recoveries(&catalog, &hidden).contains_key("b"));
            }
            "year" | "show" | "number" => {
                let label = match issue {
                    "year" => "Show.1996.S01E05",
                    "show" => "Other.S01E05",
                    _ => "Show.S01E08",
                };
                catalog
                    .entries
                    .get_mut("b")
                    .unwrap()
                    .set_raw_filename(format!("{label}.{LABEL}.mkv"));
                assert!(!rating_recoveries(&catalog, &hidden).contains_key("b"));
            }
            _ => unreachable!(),
        }
        let before = catalog.entries.clone();
        assert!(
            imdb_data::apply_missing_with_hidden(&mut catalog, &hidden, &answer).is_empty(),
            "{issue}"
        );
        assert_eq!(catalog.entries, before);
    }
}

#[test]
fn a_late_hidden_tmdb_copy_can_dispute_a_tvdb_repair_or_either_neighbour() {
    for key in ["a", "b", "c"] {
        let mut catalog = word_variant();
        let row = catalog.entries.get_mut(key).unwrap();
        if let AxonCatalogRecord::TvSeriesEpisode { series_tmdb_id, .. } = row {
            *series_tmdb_id = "88".into();
        }
        let mut other = row.clone();
        without_links(&mut other, "Other");
        if let AxonCatalogRecord::TvSeriesEpisode {
            series_tvdb_id,
            episode_tvdb_id,
            episode_tmdb_id,
            ..
        } = &mut other
        {
            series_tvdb_id.clear();
            episode_tvdb_id.clear();
            *episode_tmdb_id = "200".into();
        }
        assert!(other.set_episode_imdb_id("tt1234509"));
        let hidden = BTreeMap::from([("hidden".into(), other)]);
        let answer = recovery_rows(&catalog, &NEIGHBOURS);
        assert_eq!(
            imdb_data::apply_missing(&mut catalog.clone(), &answer),
            ["b"]
        );
        let before = catalog.entries.clone();
        assert!(
            imdb_data::apply_missing_with_hidden(&mut catalog, &hidden, &answer).is_empty(),
            "{key}"
        );
        assert_eq!(before, catalog.entries);
    }
}

#[test]
fn native_episode_with_a_placeholder_can_recover_a_unique_filename_title() {
    let mut catalog = incomplete_return(0);
    without_links(catalog.entries.get_mut("a").unwrap(), "Episode");
    let mut wrong = catalog.clone();
    wrong
        .entries
        .get_mut("a")
        .unwrap()
        .set_raw_filename("Other.S01E04.First Light.mkv".into());
    assert!(!rating_recoveries(&wrong, &BTreeMap::new()).contains_key("a"));
    let answer = recovery_lookup(&catalog, false);
    assert_eq!(imdb_data::apply_missing(&mut catalog, &answer), ["a"]);
    assert_eq!(catalog.entries["a"].title_imdb_id(), "tt1234504");
    assert_eq!(catalog.entries["a"].details().imdb_rating, "7.1");
    assert!(
        matches!(&catalog.entries["a"],AxonCatalogRecord::TvSeriesEpisode {episode_name,episode_tvdb_id,..} if episode_name=="First Light" && episode_tvdb_id=="12")
    );
}

#[test]
fn complete_series_but_absent_episode_preserves_the_file_and_checks() {
    for tvdb in [true, false] {
        for omit_parent in [true, false] {
            let mut old = native_episode_row("tt1000001", "456", tvdb);
            let mut fresh =
                native_episode_row(if omit_parent { "" } else { "tt1000001" }, "", tvdb);
            assert!(old.set_episode_imdb_id("tt1000002"));
            old.set_watched(true);
            old.set_shelf_genre("Adventure".into());
            old.set_title_imdb_rating("8.1");
            old.set_imdb_listed_unix_secs(47);
            old.set_imdb_rated_unix_secs(51);
            let stamp = FileFingerprint {
                size_bytes: 77,
                modified_unix_secs: 61,
                ..Default::default()
            };
            old.set_fingerprint(stamp);
            fresh.set_fingerprint(stamp);
            if let AxonCatalogRecord::TvSeriesEpisode {
                omdb_pending,
                last_lookup_unix_secs,
                details,
                ..
            } = &mut old
            {
                *omdb_pending = true;
                *last_lookup_unix_secs = 0;
                details.plot = "The episode".into();
            }
            if let AxonCatalogRecord::TvSeriesEpisode {
                episode_name,
                last_lookup_unix_secs,
                series_plot,
                details,
                ..
            } = &mut fresh
            {
                *episode_name = "Episode".into();
                *last_lookup_unix_secs = 75;
                *series_plot = "Updated series".into();
                details.plot = series_plot.clone();
            }
            let mut catalog = catalog_with(vec![("ep", old)]);
            let mut scan = result_seeing(&["ep"]);
            scan.resolved.push(("ep".into(), fresh));
            apply_scan_result(&mut catalog, &scan);
            let saved = &catalog.entries["ep"];
            assert!(saved.is_watched() && !saved.is_omdb_pending());
            assert_eq!(saved.last_lookup_unix_secs(), 75);
            assert_eq!(saved.series_imdb_id(), "tt1000001");
            assert_eq!(saved.title_imdb_id(), "tt1000002");
            assert_eq!(saved.details().imdb_rating, "8.1");
            assert_eq!(saved.details().plot, "The episode");
            assert_eq!(saved.series_plot(), "Updated series");
            assert_eq!(saved.shelf_genre(), "Adventure");
            assert_eq!(saved.imdb_listed_unix_secs(), 47);
            assert_eq!(saved.imdb_rated_unix_secs(), 51);
            assert!(!apply_scan_result(&mut catalog, &scan).changed());
        }
    }
}

#[test]
fn a_series_reply_cannot_reuse_an_episode_on_conflicting_evidence() {
    let mut saved = rated_file_order().entries.remove("b").unwrap();
    for problem in [
        "file", "unknown", "path", "season", "number", "show", "series", "page", "episode",
        "manual", "label", "native", "score",
    ] {
        let mut fresh = native_episode_row("tt1234567", "", true);
        fresh.set_raw_filename(saved.raw_filename().into());
        fresh.set_file_path(saved.file_path().into());
        fresh.set_fingerprint(*saved.fingerprint());
        if let AxonCatalogRecord::TvSeriesEpisode {
            series_tvdb_id,
            episode_tvdb_id,
            episode_number,
            episode_name,
            season_number,
            fingerprint,
            raw_filename,
            series_imdb_url,
            episode_imdb_url,
            series_imdb_id,
            manual_match,
            details,
            ..
        } = &mut fresh
        {
            *series_tvdb_id = "777".into();
            *episode_number = 5;
            *episode_name = "Episode".into();
            match problem {
                "file" => fingerprint.size_bytes += 1,
                "unknown" => *fingerprint = FileFingerprint::default(),
                "path" => *raw_filename = "Different.mkv".into(),
                "season" => *season_number = Some(2),
                "number" => *episode_number = 6,
                "show" => *series_tvdb_id = "778".into(),
                "series" => {
                    *series_imdb_id = "tt1234568".into();
                    series_imdb_url.clear();
                }
                "page" => *series_imdb_url = omdb::imdb_title_url("tt1234568"),
                "episode" => *episode_imdb_url = omdb::imdb_title_url("tt1234999"),
                "manual" => *manual_match = true,
                "label" => *episode_name = "Another episode".into(),
                "native" => *episode_tvdb_id = "825".into(),
                "score" => details.imdb_rating = "8.4".into(),
                _ => unreachable!(),
            }
        }
        let before = fresh.clone();
        keep_episode_on_series_reply(&mut fresh, &saved);
        assert_eq!(fresh, before, "{problem}");
    }
    saved.set_fingerprint(FileFingerprint::default());
    let mut fresh = saved.clone();
    if let AxonCatalogRecord::TvSeriesEpisode {
        episode_imdb_id,
        episode_imdb_url,
        episode_tvdb_id,
        details,
        ..
    } = &mut fresh
    {
        episode_imdb_id.clear();
        episode_imdb_url.clear();
        episode_tvdb_id.clear();
        details.imdb_rating.clear();
    }
    let before = fresh.clone();
    keep_episode_on_series_reply(&mut fresh, &saved);
    assert_eq!(fresh, before);
}

#[test]
fn a_series_only_gap_requires_file_title_and_two_independent_episodes() {
    let mut catalog = incomplete_return(1);
    let row = catalog.entries.get_mut("a").unwrap();
    if let AxonCatalogRecord::TvSeriesEpisode {
        episode_tvdb_id,
        episode_name,
        ..
    } = row
    {
        episode_tvdb_id.clear();
        *episode_name = "Episode".into();
    }
    let old = catalog.clone();
    let reply = recovery_lookup(&catalog, false);
    assert_eq!(imdb_data::apply_missing(&mut catalog, &reply), ["a"]);
    assert_eq!(catalog.entries["a"].title_imdb_id(), "tt1234504");
    assert_eq!(catalog.entries["a"].details().imdb_rating, "7.1");
    for issue in ["anchors", "file", "title", "manual", "hidden"] {
        let mut current = old.clone();
        let mut hidden = BTreeMap::new();
        let row = current.entries.get_mut("a").unwrap();
        match issue {
            "file" => row.set_raw_filename("Show.S01E04.mkv".into()),
            "title" => {
                if let AxonCatalogRecord::TvSeriesEpisode { episode_name, .. } = row {
                    *episode_name = "Second Wind".into();
                }
            }
            "manual" => row.set_manual_match(true),
            "anchors" => current.entries.retain(|k, _| k == "a" || k == "p"),
            "hidden" => {
                hidden.insert("other".to_string(), row.clone());
            }
            _ => unreachable!(),
        }
        assert!(
            !rating_recoveries(&current, &hidden).contains_key("a"),
            "{issue}"
        );
        let before = current.entries.clone();
        assert!(imdb_data::apply_missing_with_hidden(&mut current, &hidden, &reply).is_empty());
        assert_eq!(current.entries, before);
    }
}

#[test]
fn each_subset_of_a_bad_refresh_recovers_only_the_missing_titles() {
    use crate::Core::imdb_data::apply_missing;
    for mask in 1..8u32 {
        let mut catalog = incomplete_return(mask);
        let before = catalog.entries.clone();
        let found = recovery_lookup(&catalog, false);
        assert_eq!(
            apply_missing(&mut catalog, &found).len(),
            mask.count_ones() as usize,
            "mask {mask}"
        );
        for (key, correct) in rated_file_order().entries {
            let row = &catalog.entries[&key];
            let saved = &before[&key];
            assert_eq!(row.title_imdb_id(), correct.title_imdb_id());
            assert_eq!(row.details().imdb_rating, correct.details().imdb_rating);
            assert_eq!(row.series_imdb_id(), "tt1234567");
            assert_eq!(row.is_watched(), saved.is_watched());
            assert_eq!(row.fingerprint(), saved.fingerprint());
            assert_eq!(row.raw_filename(), saved.raw_filename());
            if !saved.missing_episode_rating() {
                assert_eq!(row, saved);
            }
        }
        assert!(apply_missing(&mut catalog, &found).is_empty());
    }
}

#[test]
fn a_partial_refresh_can_retain_some_or_all_of_the_series_links() {
    for mask in 1..7u32 {
        for kept in 1..8u32 {
            if kept & mask != kept {
                continue;
            }
            let mut catalog = incomplete_return(mask);
            for (i, key) in ["a", "b", "c"].iter().enumerate() {
                if kept & (1 << i) != 0 {
                    restore_parent(catalog.entries.get_mut(*key).unwrap(), 1234567);
                }
            }
            let answer = recovery_lookup(&catalog, false);
            assert_eq!(
                imdb_data::apply_missing(&mut catalog, &answer).len(),
                mask.count_ones() as usize,
                "mask {mask} kept {kept}"
            );
            for (key, row) in rated_file_order().entries {
                assert_eq!(catalog.entries[&key].title_imdb_id(), row.title_imdb_id());
                assert_eq!(
                    catalog.entries[&key].details().imdb_rating,
                    row.details().imdb_rating
                );
            }
        }
    }
}

#[test]
fn repeated_provider_lookup_cannot_undo_a_verified_partial_repair() {
    for mask in 1..8u32 {
        let mut fixed = incomplete_return(mask);
        let reply = recovery_lookup(&fixed, false);
        assert_eq!(
            imdb_data::apply_missing(&mut fixed, &reply).len(),
            mask.count_ones() as usize
        );
        for provider in [provider_order(), lost_parent_fixture()] {
            let mut again = result_seeing(&["a", "b", "c", "p", "q"]);
            again.resolved = provider
                .entries
                .into_iter()
                .filter(|(key, _)| matches!(key.as_str(), "a" | "b" | "c"))
                .collect();
            let mut catalog = fixed.clone();
            apply_scan_result(&mut catalog, &again);
            assert_eq!(
                catalog.entries, fixed.entries,
                "repeat after recovering {mask}"
            );
        }
    }
}

#[test]
fn partial_recovery_rechecks_competing_ids_titles_and_late_edits() {
    use crate::Core::imdb_data::{apply_missing, apply_missing_with_hidden};
    let original = incomplete_return(1);
    let result = recovery_lookup(&original, false);
    let mut blocked = original.clone();
    assert!(apply_missing(&mut blocked, &recovery_lookup(&original, true)).is_empty());
    assert_eq!(blocked.entries, original.entries);
    let hidden = BTreeMap::from([("extra".to_string(), original.entries["b"].clone())]);
    assert!(apply_missing_with_hidden(&mut blocked, &hidden, &result).is_empty());
    for mode in ["file", "manual", "sibling", "anchor", "helper"] {
        let mut current = original.clone();
        match mode {
            "file" => current
                .entries
                .get_mut("a")
                .unwrap()
                .set_fingerprint(FileFingerprint::default()),
            "manual" => current.entries.get_mut("a").unwrap().set_manual_match(true),
            "sibling" => {
                current.entries.remove("b");
            }
            "anchor" => {
                current.entries.remove("p");
                current.entries.remove("q");
            }
            "helper" => current.entries.get_mut("b").unwrap().set_manual_match(true),
            _ => unreachable!(),
        }
        let old = current.entries.clone();
        assert!(apply_missing(&mut current, &result).is_empty(), "{mode}");
        assert_eq!(current.entries, old);
    }
    let edited = blocked.entries.get_mut("a").unwrap();
    edited.set_watched(false);
    edited.set_shelf_genre("Mystery".into());
    assert_eq!(apply_missing(&mut blocked, &result), ["a"]);
    assert!(!blocked.entries["a"].is_watched());
    assert_eq!(blocked.entries["a"].shelf_genre(), "Mystery");
}

#[test]
fn a_matching_named_file_can_regain_a_single_lost_parent_and_episode_page() {
    let mut catalog = incomplete_return(0);
    let row = catalog.entries.get_mut("a").unwrap();
    if let AxonCatalogRecord::TvSeriesEpisode {
        series_imdb_id,
        series_imdb_url,
        episode_imdb_id,
        episode_imdb_url,
        details,
        ..
    } = row
    {
        series_imdb_id.clear();
        series_imdb_url.clear();
        episode_imdb_id.clear();
        episode_imdb_url.clear();
        details.imdb_rating.clear();
    }
    let before = catalog.entries.clone();
    let answer = recovery_lookup(&catalog, false);
    assert_eq!(before, catalog.entries);
    assert_eq!(imdb_data::apply_missing(&mut catalog, &answer), ["a"]);
    let repaired = &catalog.entries["a"];
    assert_eq!(repaired.title_imdb_id(), "tt1234504");
    assert_eq!(repaired.series_imdb_id(), "tt1234567");
}

#[test]
fn mixed_links_require_a_complete_unrated_cycle_before_reordering() {
    for mask in 1..7 {
        let mut catalog = lost_parent_fixture();
        for (i, key) in ["a", "b", "c"].iter().enumerate() {
            if mask & (1 << i) != 0 {
                restore_parent(catalog.entries.get_mut(*key).unwrap(), 1234567);
            }
        }
        let scan = result_seeing(&["a", "b", "c", "p", "q"]);
        let mut pinned = catalog.clone();
        let key = if mask & 1 != 0 {
            "a"
        } else if mask & 2 != 0 {
            "b"
        } else {
            "c"
        };
        pinned
            .entries
            .get_mut(key)
            .unwrap()
            .set_title_imdb_rating("8.5");
        let before = pinned.entries.clone();
        apply_scan_result(&mut pinned, &scan);
        assert_eq!(before, pinned.entries);
        apply_scan_result(&mut catalog, &scan);
        for (key, title) in [
            ("a", "First Light"),
            ("b", "Second Wind (1)"),
            ("c", "Third Time (2)"),
        ] {
            assert_eq!(catalog.entries[key].series_imdb_id(), "tt1234567");
            assert!(
                matches!(&catalog.entries[key],AxonCatalogRecord::TvSeriesEpisode{episode_name,..} if episode_name==title)
            );
        }
    }
}

#[test]
fn imdb_only_rivals_cannot_authorise_a_repair_or_take_over_an_existing_slot() {
    use crate::Core::imdb_data::apply_missing_with_hidden;
    let original = incomplete_return(1);
    let answer = recovery_lookup(&original, false);
    for n in [1, 4, 5] {
        let mut rival = episode("tt1234567", "1994");
        if let AxonCatalogRecord::TvSeriesEpisode { episode_number, .. } = &mut rival {
            *episode_number = n;
        }
        assert!(rival.set_episode_imdb_id("tt9999888"));
        let hidden = BTreeMap::from([("rival".to_string(), rival)]);
        let mut catalog = original.clone();
        assert!(apply_missing_with_hidden(&mut catalog, &hidden, &answer).is_empty());
        assert_eq!(catalog.entries, original.entries);
    }
}

#[test]
fn a_corrected_episode_keeps_the_destinations_updated_show_info() {
    let mut catalog = incomplete_return(3);
    let answer = recovery_lookup(&catalog, false);
    let row = catalog.entries.get_mut("b").unwrap();
    row.set_series_plot("New series plot");
    row.set_series_imdb_rating("8.1");
    row.set_poster_url("https://example.org/current.jpg".to_owned());
    let updated = imdb_data::apply_missing(&mut catalog, &answer);
    assert_eq!(updated.len(), 2);
    let row = &catalog.entries["b"];
    assert_eq!(row.series_plot(), "New series plot");
    assert_eq!(row.series_imdb_rating(), "8.1");
    assert_eq!(row.poster_url(), "https://example.org/current.jpg");
}

#[test]
fn an_existing_unlinked_cycle_can_be_repaired_before_the_next_rating_search() {
    let mut catalog = lost_parent_fixture();
    let scan = result_seeing(&["a", "b", "c", "p", "q"]);
    let result = apply_scan_result(&mut catalog, &scan);
    assert_eq!(result.updated, 3);
    for (key, title) in [
        ("a", "First Light"),
        ("b", "Second Wind (1)"),
        ("c", "Third Time (2)"),
    ] {
        let row = &catalog.entries[key];
        assert_eq!(row.series_imdb_id(), "tt1234567");
        assert!(
            matches!(row,AxonCatalogRecord::TvSeriesEpisode{episode_name,..} if episode_name==title)
        );
        assert!(row.missing_episode_rating());
        assert!(row.title_imdb_id().is_empty());
        assert!(imdb_data::can_check_missing(row));
    }
    assert!(!apply_scan_result(&mut catalog, &scan).changed());
}

#[test]
fn a_folder_or_an_ambiguous_or_incomplete_season_cannot_supply_a_lost_link() {
    for condition in [
        "one",
        "duplicate",
        "hidden",
        "malformed",
        "protected",
        "title",
        "other_season",
        "manual",
        "deferred",
        "no_cycle",
    ] {
        let mut catalog = lost_parent_fixture();
        let mut scan = result_seeing(&["a", "b", "c", "p", "q"]);
        let mut hidden = BTreeMap::new();
        match condition {
            "one" => {
                catalog.entries.remove("q");
            }
            "duplicate" => {
                hidden.insert("extra".into(), catalog.entries["a"].clone());
            }
            "hidden" => {
                let mut conflict = episode("tt1234568", "1994");
                if let AxonCatalogRecord::TvSeriesEpisode { series_tvdb_id, .. } = &mut conflict {
                    *series_tvdb_id = "777".into();
                }
                hidden.insert("extra".into(), conflict);
            }
            "malformed" => {
                if let AxonCatalogRecord::TvSeriesEpisode {
                    series_imdb_url, ..
                } = catalog.entries.get_mut("q").unwrap()
                {
                    *series_imdb_url = "https://www.imdb.com/title/tt1234568/".into();
                }
            }
            "protected" => {
                scan.seen_keys.remove("c");
                scan.deferred_renames.insert("c".into());
            }
            "title" => {
                if let AxonCatalogRecord::TvSeriesEpisode { episode_name, .. } =
                    catalog.entries.get_mut("b").unwrap()
                {
                    *episode_name = "Second Wind (1)".into();
                }
            }
            "other_season" => {
                if let AxonCatalogRecord::TvSeriesEpisode { season_number, .. } =
                    catalog.entries.get_mut("q").unwrap()
                {
                    *season_number = Some(2);
                }
            }
            "manual" => {
                if let AxonCatalogRecord::TvSeriesEpisode { manual_match, .. } =
                    catalog.entries.get_mut("c").unwrap()
                {
                    *manual_match = true;
                }
            }
            "deferred" => {
                scan.deferred_replacements
                    .insert("c".into(), FileFingerprint::default());
            }
            "no_cycle" => catalog
                .entries
                .get_mut("a")
                .unwrap()
                .set_raw_filename("Show.S01E04.Unknown.mkv".into()),
            _ => unreachable!(),
        }
        let before = catalog.entries.clone();
        apply_scan_result_with_hidden(&mut catalog, &scan, &hidden);
        assert_eq!(catalog.entries, before, "{condition}");
    }
}

#[test]
fn a_repeat_tvdb_lookup_can_omit_the_imdb_parent_without_losing_corrected_scores() {
    let keys = ["a", "b", "c"];
    for mask in 1..=7 {
        let mut catalog = rated_file_order();
        let mut expected = catalog.entries.clone();
        let mut scan = result_seeing(&keys);
        for (i, (key, mut row)) in provider_order().entries.into_iter().enumerate() {
            if mask & (1 << i) == 0 {
                continue;
            }
            if let AxonCatalogRecord::TvSeriesEpisode {
                series_imdb_id,
                series_imdb_url,
                details,
                ..
            } = &mut row
            {
                *series_imdb_id = ["", " N/A ", " "][i].into();
                series_imdb_url.clear();
                details.plot = format!("Overview from {key}");
            }
            scan.resolved.push((key, row));
        }
        // Only a complete return of all three native IDs proves
        // where each newly supplied overview belongs.
        if mask == 7 {
            for (to, from) in [("a", "c"), ("b", "a"), ("c", "b")] {
                if let AxonCatalogRecord::TvSeriesEpisode { details, .. } =
                    expected.get_mut(to).unwrap()
                {
                    details.plot = format!("Overview from {from}");
                }
            }
        }
        apply_scan_result(&mut catalog, &scan);
        assert_eq!(catalog.entries, expected, "refreshed subset {mask}");
        assert!(!apply_scan_result(&mut catalog, &scan).changed());
    }
}

#[test]
fn a_saved_parent_cannot_override_uncertain_or_conflicting_series_evidence() {
    let mut saved = rated_file_order().entries.remove("a").unwrap();
    if let AxonCatalogRecord::TvSeriesEpisode { series_tmdb_id, .. } = &mut saved {
        *series_tmdb_id = "901".into();
    }
    for (tvdb, tmdb, field, page, accepted) in [
        ("00777", "0901", "", "", true),
        ("777", "", "", "tt1234567", true),
        ("", "901", "", "", false),
        ("778", "901", "", "", false),
        ("777", "902", "", "", false),
        ("777", "", "", "tt1234568", false),
        ("777", "", "tt1234567", "tt1234568", false),
        ("777", "", "invalid", "", false),
    ] {
        let mut reply = provider_order().entries.remove("a").unwrap();
        if let AxonCatalogRecord::TvSeriesEpisode {
            series_tvdb_id,
            series_tmdb_id,
            series_imdb_id,
            series_imdb_url,
            ..
        } = &mut reply
        {
            *series_tvdb_id = tvdb.into();
            *series_tmdb_id = tmdb.into();
            *series_imdb_id = field.into();
            *series_imdb_url = omdb::imdb_title_url(page);
        }
        assert_eq!(contradicts_saved_order(&saved, &reply), accepted);
    }
}

#[test]
fn parallel_provider_order_checks_keep_deferred_groups_out_of_transfers() {
    resources::worker_limit();
    let source = provider_order();
    let saved = rated_file_order();
    let mut catalog = catalog_with(vec![]);
    let mut scan = ScanResult::default();
    let filler = movie("Elsewhere", "", false);
    for suffix in ["a", "b", "c"] {
        if suffix == "c" {
            for i in 0..parallel::ROW_BATCH {
                scan.resolved.push((format!("movie-{i}"), filler.clone()));
            }
        }
        for n in 1..=91 {
            let key = format!("{suffix}{n:02}");
            let mut current = saved.entries[suffix].clone();
            let mut incoming = source.entries[suffix].clone();
            for file in [&mut current, &mut incoming] {
                if let AxonCatalogRecord::TvSeriesEpisode { series_tvdb_id, .. } = file {
                    *series_tvdb_id = n.to_string();
                }
            }
            if let AxonCatalogRecord::TvSeriesEpisode { details, .. } = &mut incoming {
                details.plot = key.clone();
            }
            scan.seen_keys.insert(key.clone());
            catalog.entries.insert(key.clone(), current);
            scan.resolved.push((key, incoming));
        }
    }
    scan.deferred_renames.insert("c47".into());
    let refreshed = ordered_refreshes(&catalog, &scan, &HashSet::new());
    assert_eq!(refreshed.len(), 3 * 91);
    for n in 1..=91 {
        for (to, from) in [("a", "c"), ("b", "a"), ("c", "b")] {
            let key = format!("{to}{n:02}");
            if n == 47 {
                assert_eq!(refreshed[&key], catalog.entries[&key]);
            } else {
                assert_eq!(refreshed[&key].details().plot, format!("{from}{n:02}"));
                assert_eq!(
                    refreshed[&key].fingerprint(),
                    catalog.entries[&key].fingerprint()
                );
            }
        }
    }
}

#[test]
fn fresh_provider_details_only_move_with_a_verified_complete_cycle() {
    for problem in ["incomplete", "manual", "deferred", "conflicting ID", "none"] {
        let mut catalog = rated_file_order();
        let mut scan = result_seeing(&["a", "b", "c"]);
        for (key, mut row) in provider_order().entries {
            if let AxonCatalogRecord::TvSeriesEpisode { details, .. } = &mut row {
                details.plot = format!("New plot from {key}");
            }
            scan.resolved.push((key, row));
        }
        match problem {
            "incomplete" => scan.walk_incomplete = true,
            "manual" => catalog.entries.get_mut("a").unwrap().set_manual_match(true),
            "deferred" => {
                scan.deferred_renames.insert("a".into());
            }
            "conflicting ID" => {
                scan.resolved[0].1.set_episode_imdb_id("tt1234599");
            }
            _ => (),
        }
        let mut expected = catalog.entries.clone();
        if problem == "none" {
            for (to, from) in [("a", "c"), ("b", "a"), ("c", "b")] {
                if let AxonCatalogRecord::TvSeriesEpisode { details, .. } =
                    expected.get_mut(to).unwrap()
                {
                    details.plot = format!("New plot from {from}");
                }
            }
        }
        apply_scan_result(&mut catalog, &scan);
        assert_eq!(catalog.entries, expected, "{problem}");
        assert!(!apply_scan_result(&mut catalog, &scan).changed());
    }
}

#[test]
fn a_replaced_file_does_not_inherit_the_corrected_episode_match() {
    let mut catalog = rated_file_order();
    let mut replacement = provider_order().entries.remove("a").unwrap();
    replacement.set_fingerprint(replacement.fingerprint().with_object(Some([9, 99])));
    let mut scan = result_seeing(&["a", "b", "c"]);
    scan.resolved.push(("a".into(), replacement.clone()));
    apply_scan_result(&mut catalog, &scan);
    let row = &catalog.entries["a"];
    assert_eq!(row.fingerprint(), replacement.fingerprint());
    assert!(row.title_imdb_id().is_empty());
    assert!(row.details().imdb_rating.is_empty());
    assert!(same_native_episode(row, &replacement));
}

#[test]
fn independent_episode_repairs_keep_each_pair_in_its_own_show() {
    resources::worker_limit();
    let mut catalog = catalog_with(vec![]);
    let mut scan = ScanResult::default();
    for show in 1..=151 {
        let pair = swapped_episodes("Show.S02E05.Second.Wind.720p.mkv");
        for (suffix, mut row) in pair.entries {
            let key = format!("{show:03}-{suffix}");
            if let AxonCatalogRecord::TvSeriesEpisode { series_tvdb_id, .. } = &mut row {
                *series_tvdb_id = show.to_string();
            }
            scan.seen_keys.insert(key.clone());
            catalog.entries.insert(key, row);
        }
    }
    scan.seen_keys.remove("020-b");
    let cycles = episode_cycles(
        &catalog,
        &BTreeMap::new(),
        &BTreeMap::new(),
        &scan,
        &HashSet::new(),
    );
    assert_eq!(cycles.len(), 150);
    for (pair, show) in cycles.iter().zip((1..=151).filter(|v| *v != 20)) {
        let (a, b) = (format!("{show:03}-a"), format!("{show:03}-b"));
        assert_eq!(*pair, vec![(&a, &b), (&b, &a)]);
    }
}

#[test]
fn oversized_seasons_cannot_restart_with_a_late_swapped_pair() {
    let mut catalog = swapped_episodes("Show.S02E05.Second.Wind.720p.mkv");
    let scan = result_seeing(&["a", "b"]);
    let mut filler = catalog.entries["a"].clone();
    filler.set_manual_match(true);
    filler.set_raw_filename("Show.S02E07.mkv".into());
    if let AxonCatalogRecord::TvSeriesEpisode { episode_name, .. } = &mut filler {
        *episode_name = "Unrelated title".into();
    }
    let count = |catalog: &AxonDirectoryCatalog| {
        episode_cycles(
            catalog,
            &BTreeMap::new(),
            &BTreeMap::new(),
            &scan,
            &HashSet::new(),
        )
        .len()
    };
    for i in 2..MAX_SEASON {
        catalog.entries.insert(format!("extra-{i}"), filler.clone());
    }
    assert_eq!(count(&catalog), 1);
    catalog
        .entries
        .insert("extra-overflow".into(), filler.clone());
    assert_eq!(count(&catalog), 0);

    // Move both eligible files after the overflow. Discarding the
    // season must not let this late pair appear to be a new group.
    for i in 0..MAX_SEASON + 1 {
        catalog.entries.insert(format!("00-{i}"), filler.clone());
    }
    catalog.entries.retain(|key, _| !key.starts_with("extra-"));
    assert_eq!(count(&catalog), 0);
}

#[test]
fn a_late_manual_duplicate_vetoes_only_its_own_season_across_label_windows() {
    let pair = swapped_episodes("Show.S02E05.Second.Wind.720p.mkv");
    let mut catalog = catalog_with(vec![]);
    let mut scan = ScanResult::default();
    let boundary = parallel::ROW_BATCH / 2;
    for show in 1..=boundary + 1 {
        for (suffix, row) in &pair.entries {
            let mut row = row.clone();
            if let AxonCatalogRecord::TvSeriesEpisode { series_tvdb_id, .. } = &mut row {
                *series_tvdb_id = show.to_string();
            }
            let key = format!("{show:04}-{suffix}");
            scan.seen_keys.insert(key.clone());
            catalog.entries.insert(key, row);
        }
    }
    // These rows would span the cut if the full batch were split at
    // exactly 4,096 files. The duplicate is also last in catalogue order.
    let mut duplicate = catalog.entries[&format!("{boundary:04}-b")].clone();
    duplicate.set_manual_match(true);
    catalog.entries.insert("last".into(), duplicate);
    let cycles = episode_cycles(
        &catalog,
        &BTreeMap::new(),
        &BTreeMap::new(),
        &scan,
        &HashSet::new(),
    );
    assert_eq!(cycles.len(), boundary);
    for (cycle, show) in cycles
        .iter()
        .zip((1..=boundary + 1).filter(|&i| i != boundary))
    {
        let a = format!("{show:04}-a");
        let b = format!("{show:04}-b");
        assert_eq!(*cycle, [(&a, &b), (&b, &a)]);
    }
}

#[test]
fn mixed_episode_codes_rotate_only_the_metadata_of_a_complete_cycle() {
    for code in ["S2E5", "02x05", "2x5", "S2 E5", "Season 2 Episode 5"] {
        let file = format!("Show_{code}_Second_Wind_[1080p].mkv");
        let mut catalog = swapped_episodes(&file);
        let scan = result_seeing(&["a", "b"]);
        let summary = apply_scan_result(&mut catalog, &scan);
        assert_eq!(summary.updated, 2, "{file}");
        let first = &catalog.entries["a"];
        assert_eq!(first.raw_filename(), file);
        assert_eq!(first.episode_numbers(), Some((Some(2), 5)));
        assert_eq!(first.title_imdb_id(), "tt1234506");
        assert_eq!(first.details().imdb_rating, "8.4");
        assert!(first.is_watched());
        assert_eq!(first.added_unix_secs(), 15);
        let second = &catalog.entries["b"];
        assert_eq!(second.title_imdb_id(), "tt1234505");
        assert_eq!(second.details().imdb_rating, "7.1");
        assert!(!second.is_watched());
        assert!(!apply_scan_result(&mut catalog, &scan).changed());
    }
}

#[test]
fn a_title_prefix_range_wrong_code_or_manual_choice_cannot_complete_a_swap() {
    for file in [
        "Show.S02E05.Second.Wind.Returns.1080p.mkv",
        "Show.S02E05E06.Second.Wind.mkv",
        "Show.S02E05.and.6.Second.Wind.mkv",
        "Show.02x07.Second.Wind.mkv",
        "Show.S3E5.Second.Wind.mkv",
        "Show.02x05.1080p.mkv",
    ] {
        let mut catalog = swapped_episodes(file);
        let before = catalog.entries.clone();
        apply_scan_result(&mut catalog, &result_seeing(&["a", "b"]));
        assert_eq!(catalog.entries, before, "{file}");
    }
    for manual in ["a", "b"] {
        let mut catalog = swapped_episodes("Show.2x5.Second.Wind.mkv");
        catalog
            .entries
            .get_mut(manual)
            .unwrap()
            .set_manual_match(true);
        let before = catalog.entries.clone();
        apply_scan_result(&mut catalog, &result_seeing(&["a", "b"]));
        assert_eq!(catalog.entries, before);
    }
}

#[test]
fn a_deferred_file_cannot_trade_its_episode_id_or_rating_until_verified() {
    for problem in ["unreadable", "rename", "replacement", "stale exchange"] {
        let mut catalog = swapped_episodes("Show.2x5.Second.Wind.mkv");
        let before = catalog.entries.clone();
        let mut scan = result_seeing(&["a", "b"]);
        match problem {
            "unreadable" => scan.unreadable_dirs.push("a".into()),
            "rename" => {
                scan.deferred_renames.insert("b".into());
            }
            "replacement" => {
                scan.deferred_replacements
                    .insert("a".into(), *movie("New", "", false).fingerprint());
            }
            _ => {
                scan.exchanged.insert("a".into(), "b".into());
                scan.exchanged.insert("b".into(), "a".into());
            }
        }
        assert!(
            !apply_scan_result(&mut catalog, &scan).changed(),
            "{problem}"
        );
        assert_eq!(catalog.entries, before);
        let verified = result_seeing(&["a", "b"]);
        assert_eq!(apply_scan_result(&mut catalog, &verified).updated, 2);
        assert_eq!(catalog.entries["a"].details().imdb_rating, "8.4");
    }
}

#[test]
fn duplicate_episode_titles_block_an_otherwise_complete_cycle() {
    let mut catalog = swapped_episodes("Show.02x05.Second.Wind.mkv");
    let mut duplicate = catalog.entries["b"].clone();
    if let AxonCatalogRecord::TvSeriesEpisode {
        episode_number,
        episode_tvdb_id,
        episode_name,
        ..
    } = &mut duplicate
    {
        *episode_number = 7;
        *episode_tvdb_id = "7".into();
        *episode_name = "Second Wind (2)".into();
    }
    duplicate.set_raw_filename("Show.2x7.mkv".into());
    catalog.entries.insert("c".into(), duplicate);
    let before = catalog.entries.clone();
    apply_scan_result(&mut catalog, &result_seeing(&["a", "b", "c"]));
    assert_eq!(catalog.entries, before);
}

fn swapped_episodes(first_file: &str) -> AxonDirectoryCatalog {
    let mut catalog = catalog_with(vec![]);
    for (key, file, n, title, rating) in [
        ("a", first_file, 5, "First Light", "7.1"),
        (
            "b",
            "Show.S02E06.First.Light.720p.mkv",
            6,
            "Second Wind",
            "8.4",
        ),
    ] {
        let mut row = episode("tt1234567", "1994");
        row.set_raw_filename(file.into());
        row.set_file_path(format!("/lib/{file}"));
        row.set_watched(n == 5);
        row.set_added_unix_secs(u64::from(n) + 10);
        assert!(row.set_episode_imdb_id(&format!("tt123450{n}")));
        row.set_imdb_rating(rating.into(), 1);
        if let AxonCatalogRecord::TvSeriesEpisode {
            season_number,
            episode_number,
            episode_name,
            series_tvdb_id,
            episode_tvdb_id,
            ..
        } = &mut row
        {
            *season_number = Some(2);
            *episode_number = n;
            *episode_name = title.into();
            *series_tvdb_id = "777".into();
            *episode_tvdb_id = n.to_string();
        }
        catalog.entries.insert(key.into(), row);
    }
    catalog
}

#[test]
fn negative_movie_refresh_keeps_the_same_files_match() {
    let mut saved = movie("Chosen", "tt0000009", false);
    if let AxonCatalogRecord::Movie { details, .. } = &mut saved {
        details.genre = "Adventure".into();
        details.poster_url = "https://example.org/art.jpg".into();
    }
    let mut catalog = catalog_with(vec![("Chosen.mkv", saved.clone())]);
    let mut result = result_seeing(&["Chosen.mkv"]);
    result
        .resolved
        .push(("Chosen.mkv".into(), movie("Chosen", "", false)));
    apply_scan_result(&mut catalog, &result);
    assert_eq!(catalog.entries["Chosen.mkv"], saved);
}

#[test]
fn a_negative_lookup_after_a_verified_movie_rename_preserves_the_match_and_artwork() {
    for online in [false, true] {
        let mut old = movie("Old", "tt1000001", true);
        old.set_added_unix_secs(88);
        old.set_poster_url("https://example.org/art.jpg".into());
        if let AxonCatalogRecord::Movie { details, .. } = &mut old {
            details.genre = "Adventure".into();
        }
        let mut catalog = catalog_with(vec![("Old.mkv", old)]);
        let mut result = result_seeing(&["New.mkv"]);
        let mut miss = movie("New", "", false);
        if let AxonCatalogRecord::Movie {
            last_lookup_unix_secs,
            ..
        } = &mut miss
        {
            *last_lookup_unix_secs = if online { 100 } else { 0 };
        }
        result.resolved.push(("New.mkv".into(), miss));
        result
            .renamed_from
            .insert("New.mkv".into(), "Old.mkv".into());
        let summary = apply_scan_result(&mut catalog, &result);
        assert_eq!((summary.moved, summary.added, summary.pruned), (1, 0, 0));
        assert!(summary.edits.old_posters.is_empty());
        if !online {
            assert_eq!(catalog.entries["New.mkv"].last_lookup_unix_secs(), 0);
            result.renamed_from.clear();
            if let AxonCatalogRecord::Movie {
                last_lookup_unix_secs,
                ..
            } = &mut result.resolved[0].1
            {
                *last_lookup_unix_secs = 100;
            }
            assert_eq!(apply_scan_result(&mut catalog, &result).updated, 1);
            assert!(!apply_scan_result(&mut catalog, &result).changed());
        }
        let kept = &catalog.entries["New.mkv"];
        assert_eq!(kept.last_lookup_unix_secs(), 100);
        assert_eq!(kept.raw_filename(), "New.mkv");
        assert_eq!(kept.file_path(), "/lib/New.mkv");
        assert!(kept.is_watched() && kept.has_match());
        assert_eq!(kept.added_unix_secs(), 88);
        assert_eq!(kept.title_imdb_id(), "tt1000001");
        assert_eq!(kept.poster_url(), "https://example.org/art.jpg");
        assert_eq!(shelf::shelf_of(kept), "Adventure");
    }
}

#[test]
fn an_episode_shaped_rename_only_reclassifies_a_movie_after_a_positive_lookup() {
    for found in [false, true] {
        let mut original = movie("Feature", "tt9000000020", true);
        original.set_added_unix_secs(88);
        original.set_poster_url("https://example.org/art.jpg".into());
        let mut reply = episode(if found { "tt9000000030" } else { "" }, "2019");
        reply.set_fingerprint(*original.fingerprint());
        if let AxonCatalogRecord::TvSeriesEpisode {
            series_imdb_url,
            last_lookup_unix_secs,
            ..
        } = &mut reply
        {
            if !found {
                series_imdb_url.clear();
            }
            *last_lookup_unix_secs = 123;
        }
        let destination = reply.raw_filename().to_owned();
        let mut library = catalog_with(vec![("Feature.mkv", original.clone())]);
        let mut scan = result_seeing(&[&destination]);
        scan.renamed_from
            .insert(destination.clone(), "Feature.mkv".into());
        scan.resolved.push((destination.clone(), reply.clone()));
        let changes = apply_scan_result(&mut library, &scan);
        assert_eq!((changes.moved, changes.pruned, changes.added), (1, 0, 0));
        let saved = &library.entries[&destination];
        assert_eq!(saved.raw_filename(), destination);
        assert_eq!(saved.file_path(), reply.file_path());
        assert!(saved.is_watched() && saved.has_match());
        assert_eq!(saved.added_unix_secs(), 88);
        assert_eq!(saved.last_lookup_unix_secs(), 123);
        assert_eq!(saved.episode_numbers().is_some(), found);
        if found {
            assert_eq!(saved.series_imdb_id(), reply.series_imdb_id());
        } else {
            assert_eq!(saved.title_imdb_id(), original.title_imdb_id());
            assert_eq!(saved.poster_url(), original.poster_url());
            assert!(changes.edits.old_posters.is_empty());
        }
    }
}

#[test]
fn a_newly_available_file_number_preserves_a_match_but_a_conflicting_one_does_not() {
    for (stored, same) in [(None, true), (Some([3, 2]), true), (Some([3, 1]), false)] {
        let mut old = movie("Film", "tt1000001", true);
        old.set_fingerprint(old.fingerprint().with_object(stored));
        let mut catalog = catalog_with(vec![("Film.mkv", old)]);
        let mut result = result_seeing(&["Film.mkv"]);
        let mut fresh = movie("Film", "", false);
        fresh.set_fingerprint(fresh.fingerprint().with_object(Some([3, 2])));
        result.resolved.push(("Film.mkv".into(), fresh));
        let summary = apply_scan_result(&mut catalog, &result);
        let row = &catalog.entries["Film.mkv"];
        assert_eq!(row.has_match(), same);
        assert_eq!(row.fingerprint().object, Some([3, 2]));
        assert_eq!(summary.needs_full_save(), stored != Some([3, 2]));
    }
}

#[test]
fn placeholder_genre_lists_cannot_move_a_known_movie_to_unsorted() {
    let mut old = movie("Film", "tt1000001", true);
    if let AxonCatalogRecord::Movie { details, .. } = &mut old {
        details.genre = "Adventure".into();
    }
    for (id, answer, shelf) in [
        ("tt1000001", "N/A, , n/a", "Adventure"),
        ("tt1000001", "N/A, Drama", "Drama"),
        ("tt1000002", "N/A, , n/a", "Unsorted"),
    ] {
        let mut fresh = movie("Film", id, false);
        if let AxonCatalogRecord::Movie { details, .. } = &mut fresh {
            details.genre = answer.into();
        }
        keep_live_choices(&mut fresh, &old);
        assert_eq!(shelf::shelf_of(&fresh), shelf);
    }
}

#[test]
fn provider_placeholders_cannot_erase_movie_details() {
    let mut old = movie("Film", "tt1000001", false);
    if let AxonCatalogRecord::Movie { details, .. } = &mut old {
        details.plot = "Saved".into();
        details.runtime = "110 min".into();
        details.director = "Director".into();
    }
    let mut new = old.clone();
    if let AxonCatalogRecord::Movie { details, .. } = &mut new {
        details.plot = "N/A".into();
        details.runtime = "   ".into();
        details.director = " n/a ".into();
    }
    keep_live_choices(&mut new, &old);
    assert_eq!(new.details().plot, "Saved");
    assert_eq!(new.details().runtime, "110 min");
    assert_eq!(new.details().director, "Director");
}

#[test]
fn zero_year_does_not_overwrite_a_known_release() {
    let mut year = "0000".to_string();
    keep_known_year(&mut year, "2018");
    assert_eq!(year, "2018");
}

use super::*;
use crate::Core::{
    models::{AxonCatalogRecord, ExtendedDetails, FileFingerprint},
    omdb::SeriesInfo,
    resources,
    scanner::MovedEntry,
};

fn movie(title: &str, imdb: &str, watched: bool) -> AxonCatalogRecord {
    AxonCatalogRecord::Movie {
        title: title.into(),
        year: "2001".into(),
        imdb_id: imdb.into(),
        imdb_url: if imdb.is_empty() {
            String::new()
        } else {
            format!("https://www.imdb.com/title/{imdb}/")
        },
        raw_filename: format!("{title}.mkv"),
        file_path: format!("/lib/{title}.mkv"),
        watched,
        fingerprint: FileFingerprint {
            size_bytes: 100,
            modified_unix_secs: 7,
            modified_subsec_nanos: 0,
            object: None,
        },
        details: ExtendedDetails::default(),
        manual_match: false,
        last_lookup_unix_secs: 1,
        shelf_genre: String::new(),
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

fn episode(series_id: &str, years: &str) -> AxonCatalogRecord {
    AxonCatalogRecord::TvSeriesEpisode {
        show_name: "Show".into(),
        year_display: years.into(),
        series_imdb_id: series_id.into(),
        series_imdb_url: format!("https://www.imdb.com/title/{series_id}/"),
        episode_name: "Ep".into(),
        season_number: Some(1),
        episode_number: 1,
        episode_imdb_id: String::new(),
        episode_imdb_url: String::new(),
        raw_filename: "Show.S01E01.mkv".into(),
        file_path: "/lib/Show.S01E01.mkv".into(),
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

fn catalog_with(entries: Vec<(&str, AxonCatalogRecord)>) -> AxonDirectoryCatalog {
    let mut catalog = AxonDirectoryCatalog::default();
    for (key, record) in entries {
        catalog.entries.insert(key.to_string(), record);
    }
    catalog
}

fn result_seeing(keys: &[&str]) -> ScanResult {
    ScanResult {
        seen_keys: keys.iter().map(|k| k.to_string()).collect(),
        ..ScanResult::default()
    }
}

fn unlinked_copy(n: u32) -> AxonCatalogRecord {
    let mut row = episode("tt1000001", "2021");
    if let AxonCatalogRecord::TvSeriesEpisode {
        episode_name,
        episode_number,
        ..
    } = &mut row
    {
        *episode_number = n;
        *episode_name = format!("Episode #1.{n}");
    }
    row.set_raw_filename(format!("Show.S01E{n:02}.mkv"));
    row.set_file_path(format!("/lib/{}", row.raw_filename()));
    row.set_manual_match(true);
    row.set_watched(true);
    row.set_imdb_rated_unix_secs(80);
    row.set_fingerprint(FileFingerprint {
        size_bytes: 192,
        modified_unix_secs: 1,
        ..Default::default()
    });
    row
}

fn copy_reply(
    key: &str,
    row: &AxonCatalogRecord,
    numbered: Option<&str>,
) -> scanner::OwnRatingFound {
    let asked = episode_to_rate(row).unwrap();
    assert!(asked.expected_title.is_none());
    assert_ne!(asked.expected_id.is_some(), numbered.is_some());
    scanner::OwnRatingFound {
        key: key.into(),
        fingerprint: *row.fingerprint(),
        queried_id: asked.expected_id.clone(),
        numbered_id: numbered.map(str::to_owned),
        asked,
        rating: if numbered.is_some() { "8.1" } else { "6.8" }.into(),
        looked_up_at: 120,
    }
}

#[test]
fn rescan_claims_release_only_confirmed_removals_before_scoring() {
    for (number, id) in [(1, "tt1000999"), (2, "tt1000111")] {
        let row = unlinked_copy(1);
        let mut old = unlinked_copy(number);
        assert!(old.set_episode_imdb_id(id));
        old.set_poster_url("old.jpg".into());
        let key = "old/copy.mkv";
        for reason in [
            "gone",
            "unreadable",
            "filtered",
            "deferred",
            "partial",
            "cancelled",
            "failed move",
        ] {
            let mut scan = result_seeing(&["kept"]);
            scan.ratings
                .push(copy_reply("kept", &row, Some("tt1000111")));
            match reason {
                "unreadable" => scan.unreadable_dirs.push("old".into()),
                "filtered" => {
                    scan.filtered_keys.insert(key.into());
                }
                "deferred" => {
                    scan.deferred_renames.insert(key.into());
                }
                "partial" => scan.walk_incomplete = true,
                "cancelled" => scan.cancelled = true,
                "failed move" => {
                    scan.seen_keys.insert("new/copy.mkv".into());
                    scan.moved.push(MovedEntry {
                        from: key.into(),
                        to: "new/copy.mkv".into(),
                        file_path: "/lib/new/copy.mkv".into(),
                        raw_filename: "copy.mkv".into(),
                        fingerprint: FileFingerprint {
                            size_bytes: 193,
                            ..*old.fingerprint()
                        },
                    });
                }
                _ => {}
            }
            let mut catalog = catalog_with(vec![("kept", row.clone()), (key, old.clone())]);
            let before = catalog.entries.clone();
            let summary = apply_scan_result(&mut catalog, &scan);
            if reason == "gone" {
                assert_eq!((summary.pruned, summary.updated), (1, 1));
                assert_eq!(
                    summary.pruned_posters,
                    [(PosterKind::Show, "old.jpg".into())]
                );
                assert!(!catalog.entries.contains_key(key));
                let mut expected = row.clone();
                expected.set_imdb_rating("8.1".into(), 120);
                assert_eq!(catalog.entries["kept"], expected);
            } else {
                assert!(!summary.changed(), "{reason}");
                assert_eq!(catalog.entries, before, "{reason}");
            }
            assert!(
                !apply_scan_result(&mut catalog, &scan).changed(),
                "{reason}"
            );
        }
    }
}

#[test]
fn rescan_series_only_reply_leaves_a_new_parent_due_for_its_first_rating() {
    for tvdb in [true, false] {
        let mut saved = native_episode_row("", "456", tvdb);
        assert!(saved.set_episode_imdb_id("tt1000002"));
        saved.set_title_imdb_rating("8.1");
        saved.set_imdb_listed_unix_secs(90);
        saved.set_imdb_rated_unix_secs(100);
        let mut reply = native_episode_row("tt1000001", "", tvdb);
        let fp = *unlinked_copy(1).fingerprint();
        saved.set_fingerprint(fp);
        reply.set_fingerprint(fp);
        let mut catalog = catalog_with(vec![("ep", saved)]);
        let mut scan = result_seeing(&["ep"]);
        scan.resolved.push(("ep".into(), reply));
        assert_eq!(apply_scan_result(&mut catalog, &scan).updated, 1);
        assert!(!apply_scan_result(&mut catalog, &scan).changed());
        let row = &catalog.entries["ep"];
        assert_eq!(row.series_imdb_id(), "tt1000001");
        assert_eq!(row.title_imdb_id(), "tt1000002");
        assert_eq!(row.details().imdb_rating, "8.1");
        assert_eq!(row.imdb_listed_unix_secs(), 90);
        let wanted = imdb_data::wanted(&catalog, 120);
        assert!(wanted.ratings && wanted.episodes.is_empty());
        assert_eq!(row.imdb_rated_unix_secs(), 0);
    }
}

#[test]
fn rescan_repeated_page_rejects_ratings_older_than_its_verified_link() {
    use crate::Core::imdb_data;
    use std::sync::{Arc, atomic::AtomicBool};
    let table = b"tconst\taverageRating\tnumVotes\ntt1000001\t6.1\t20\ntt1000002\t5.7\t20\n";
    let cached = Arc::new(imdb_data::Ratings::read(table.as_slice(), 100).unwrap());
    for mut row in [
        episode("tt1000001", "2021"),
        native_episode_row("", "456", true),
        native_episode_row("", "456", false),
    ] {
        row.set_fingerprint(*unlinked_copy(1).fingerprint());
        assert!(row.set_episode_imdb_id("tt1000002"));
        let mut catalog = catalog_with(vec![("ep", row.clone())]);
        let wanted = imdb_data::wanted(&catalog, 100);
        assert!(wanted.ratings && wanted.episodes.is_empty());
        let (older, problem) =
            imdb_data::ask(&wanted, Some(cached.clone()), 100, &AtomicBool::new(false)).unwrap();
        assert!(problem.is_none());
        let saved = catalog.entries.get_mut("ep").unwrap();
        saved.set_imdb_listed_unix_secs(120);
        saved.set_title_imdb_rating("8.1");
        let series = if saved.series_imdb_id().is_empty() {
            ""
        } else {
            "9.3"
        };
        saved.set_series_imdb_rating(series);
        for stamp in [0, 95, 130] {
            let mut live = catalog.clone();
            let mut scan = result_seeing(&["ep"]);
            let mut reply = row.clone();
            reply.set_imdb_listed_unix_secs(stamp);
            scan.resolved.push(("ep".into(), reply));
            apply_scan_result(&mut live, &scan);
            assert_eq!(imdb_data::apply(&mut live, &older), (false, vec![]));
            let kept = &live.entries["ep"];
            assert_eq!(kept.details().imdb_rating, "8.1");
            assert_eq!(kept.series_imdb_rating(), series);
            assert_eq!(kept.imdb_listed_unix_secs(), stamp.max(120));
            assert_eq!(kept.imdb_rated_unix_secs(), 0);
        }
    }
}

#[test]
fn rescan_listing_date_stays_with_its_page_and_respects_clock_corrections() {
    for (page, saved_stamp, expected) in [
        ("tt1000002", 120, 120),
        ("tt1000002", u64::MAX, 95),
        ("tt1000003", 120, 95),
    ] {
        let mut saved = episode("tt1000001", "2021");
        let mut reply = saved.clone();
        assert!(saved.set_episode_imdb_id("tt1000002"));
        assert!(reply.set_episode_imdb_id(page));
        saved.set_imdb_listed_unix_secs(saved_stamp);
        reply.set_imdb_listed_unix_secs(95);
        keep_live_choices(&mut reply, &saved);
        assert_eq!(reply.imdb_listed_unix_secs(), expected);
    }
    for tvdb in [true, false] {
        let mut saved = native_episode_row("", "456", tvdb);
        saved.set_imdb_listed_unix_secs(120);
        let mut first_page = native_episode_row("", "456", tvdb);
        assert!(first_page.set_episode_imdb_id("tt1000002"));
        keep_live_choices(&mut first_page, &saved);
        assert_eq!(first_page.imdb_listed_unix_secs(), 0);
        let mut new_episode = native_episode_row("", "457", tvdb);
        assert!(new_episode.set_episode_imdb_id("tt1000002"));
        assert!(saved.set_episode_imdb_id("tt1000002"));
        keep_live_choices(&mut new_episode, &saved);
        assert_eq!(new_episode.imdb_listed_unix_secs(), 0);
    }
}

#[test]
fn numbered_copy_scores_respect_visible_and_hidden_episode_pages() {
    for hidden_copy in [false, true] {
        for (n, other_id, allow) in [
            (1, "tt1000111", true),
            (3, "tt1000999", true),
            (1, "tt1000999", false),
            (3, "tt1000111", false),
        ] {
            let row = unlinked_copy(1);
            let mut result = result_seeing(&["a", "copy"]);
            result
                .ratings
                .push(copy_reply("a", &row, Some("tt1000111")));
            let mut expected = row.clone();
            if allow {
                expected.set_imdb_rating("8.1".into(), 120);
            }
            let mut catalog = catalog_with(vec![("a", row)]);
            let mut other = unlinked_copy(n);
            assert!(other.set_episode_imdb_id(other_id));
            other.set_title_imdb_rating("6.8");
            // A page-only import carries the same claim as the explicit ID.
            if hidden_copy
                && let AxonCatalogRecord::TvSeriesEpisode {
                    episode_imdb_id, ..
                } = &mut other
            {
                episode_imdb_id.clear();
            }
            let mut hidden = BTreeMap::new();
            if hidden_copy {
                hidden.insert("copy".to_owned(), other.clone());
            } else {
                catalog.entries.insert("copy".to_owned(), other.clone());
            }
            let summary = apply_scan_result_with_hidden(&mut catalog, &result, &hidden);
            assert_eq!(
                catalog.entries["a"], expected,
                "hidden {hidden_copy}, S01E{n} {other_id}"
            );
            assert_eq!(summary.updated, usize::from(allow));
            if !hidden_copy {
                assert_eq!(catalog.entries["copy"], other);
            }
        }
    }
}

#[test]
fn numbered_copy_claims_are_order_independent_and_saved_pages_take_priority() {
    for reverse in [false, true] {
        for (n, id, linked, first, second) in [
            (1, "tt1000111", false, "8.1", "8.1"),
            (1, "tt1000999", false, "", ""),
            (2, "tt1000111", false, "", ""),
            (1, "tt1000999", true, "", "6.8"),
            (2, "tt1000111", true, "", "6.8"),
        ] {
            let a = unlinked_copy(1);
            let mut b = unlinked_copy(n);
            if linked {
                assert!(b.set_episode_imdb_id(id));
            }
            let c = unlinked_copy(3);
            let mut result = result_seeing(&["a", "b", "c"]);
            result.ratings = vec![
                copy_reply("a", &a, Some("tt1000111")),
                copy_reply("b", &b, (!linked).then_some(id)),
                copy_reply("c", &c, Some("tt1000113")),
            ];
            if reverse {
                result.ratings.reverse();
            }
            let mut catalog = catalog_with(vec![("a", a), ("b", b), ("c", c)]);
            let before = catalog.entries.clone();
            apply_scan_result(&mut catalog, &result);
            for (key, expected) in [("a", first), ("b", second), ("c", "8.1")] {
                let mut wanted = before[key].clone();
                if !expected.is_empty() {
                    wanted.set_imdb_rating(expected.into(), 120);
                }
                assert_eq!(
                    catalog.entries[key], wanted,
                    "{key} linked {linked} reversed {reverse}"
                );
            }
        }
    }
}

#[test]
fn numbered_copy_scores_ignore_superseded_replies_before_checking_rivals() {
    let mut a = unlinked_copy(1);
    let b = unlinked_copy(1);
    let mut result = result_seeing(&["a", "b"]);
    result.ratings = vec![
        copy_reply("a", &a, Some("tt1000999")),
        copy_reply("b", &b, Some("tt1000111")),
    ];
    a.set_imdb_rating("9.1".into(), 121);
    let mut catalog = catalog_with(vec![("a", a.clone()), ("b", b)]);
    apply_scan_result(&mut catalog, &result);
    assert_eq!(catalog.entries["a"], a);
    assert_eq!(catalog.entries["b"].details().imdb_rating, "8.1");
    assert!(catalog.entries["b"].title_imdb_id().is_empty());
}

#[test]
fn numbered_copy_remount_does_not_make_a_stale_rating_current_on_replay() {
    for linked in [false, true] {
        let mut row = unlinked_copy(1);
        if linked {
            assert!(row.set_episode_imdb_id("tt1000111"));
        }
        let mut result = result_seeing(&["a"]);
        let mut reply = copy_reply("a", &row, (!linked).then_some("tt1000111"));
        reply.fingerprint.object = Some([1, 9]);
        result
            .refreshed
            .push(("a".into(), "/new/Show.S01E01.mkv".into(), reply.fingerprint));
        result.ratings.push(reply);
        row.set_fingerprint(FileFingerprint {
            object: Some([1, 10]),
            ..*row.fingerprint()
        });
        let mut catalog = catalog_with(vec![("a", row.clone())]);
        for _ in 0..2 {
            apply_scan_result(&mut catalog, &result);
            assert_eq!(catalog.entries["a"], row);
        }
    }
}

#[test]
fn missing_provider_ids_cannot_link_unrelated_movies() {
    for (imdb, tmdb) in [("N/A", ""), ("", "0"), ("", "-1"), ("tt0000000", "N/A")] {
        let mut old = movie("Old", imdb, true);
        let mut fresh = movie("New", imdb, false);
        for record in [&mut old, &mut fresh] {
            if let AxonCatalogRecord::Movie { tmdb_id, .. } = record {
                *tmdb_id = tmdb.into();
            }
        }
        if let AxonCatalogRecord::Movie { details, .. } = &mut old {
            details.plot = "Old plot".into();
        }
        keep_live_choices(&mut fresh, &old);
        assert!(fresh.is_watched());
        assert!(fresh.details().plot.is_empty());
    }
}

#[test]
fn a_movie_page_can_confirm_an_omitted_id_but_conflicting_pages_block_details() {
    for (field, page, shared_native, keep) in [
        (
            "",
            "https://www.imdb.com/title/tt9000000051/?ref_=tt9000000052",
            false,
            true,
        ),
        ("N/A", "https://m.imdb.com/title/tt9000000051/", false, true),
        (
            "",
            "https://unrelated.example/title/tt9000000051/",
            false,
            false,
        ),
        ("", "Notes tt9000000051?/", false, false),
        ("", "https://www.imdb.com/title/tt9000000052/", true, false),
        (
            "tt9000000051",
            "https://www.imdb.com/title/tt9000000052/",
            true,
            false,
        ),
    ] {
        let mut saved = movie("Heron", field, true);
        let mut reply = movie("Heron", "tt9000000051", false);
        if let AxonCatalogRecord::Movie {
            imdb_url, details, ..
        } = &mut saved
        {
            *imdb_url = page.into();
            details.genre = "Adventure".into();
            details.poster_url = "https://example.org/art.jpg".into();
        }
        if shared_native {
            for row in [&mut saved, &mut reply] {
                if let AxonCatalogRecord::Movie { tmdb_id, .. } = row {
                    *tmdb_id = "99741".into();
                }
            }
        }
        keep_live_choices(&mut reply, &saved);
        assert_eq!(reply.details().genre == "Adventure", keep, "{page}");
        assert_eq!(reply.poster_url() == saved.poster_url(), keep, "{page}");
        assert_eq!(reply.title_imdb_id(), "tt9000000051");
    }
}

#[test]
fn rescans_keep_collection_names_only_for_the_same_confirmed_collection() {
    let mut saved = movie("Aurora", "tt1000001", true);
    saved.set_collection("017", "Night Sky", 30);
    for (id, name, expected) in [
        ("17", "", "Night Sky"),
        ("17", "Sky", "Sky"),
        ("18", "", ""),
        ("", "", ""),
    ] {
        let mut fresh = movie("Aurora", "tt1000001", false);
        fresh.set_collection(id, name, 60);
        keep_live_choices(&mut fresh, &saved);
        assert_eq!(fresh.collection_tmdb_id(), id);
        assert_eq!(fresh.collection_checked_unix_secs(), 60);
        assert!(
            matches!(fresh, AxonCatalogRecord::Movie { collection, .. } if collection == expected)
        );
    }
}

#[test]
fn verified_episode_details_survive_a_reply_with_only_the_shows_synopsis() {
    let mut saved = episode("tt1000001", "2019");
    saved.set_episode_imdb_id("tt1000002");
    if let AxonCatalogRecord::TvSeriesEpisode {
        episode_name,
        details,
        ..
    } = &mut saved
    {
        *episode_name = "New Leaves".into();
        details.plot = "A forest in spring.".into();
        details.rotten_tomatoes = "97%".into();
        details.metacritic = "70".into();
    }
    for (id, same_episode) in [("tt1000002", true), ("tt1000003", false)] {
        let mut fresh = episode("tt1000001", "2019");
        fresh.set_episode_imdb_id(id);
        fresh.set_series_plot("A year in the forest.");
        if let AxonCatalogRecord::TvSeriesEpisode {
            episode_name,
            details,
            ..
        } = &mut fresh
        {
            *episode_name = "Episode".into();
            details.plot = "A year in the forest.".into();
            details.metacritic = "80".into();
        }
        keep_live_choices(&mut fresh, &saved);
        let AxonCatalogRecord::TvSeriesEpisode {
            episode_name,
            details,
            ..
        } = fresh
        else {
            unreachable!()
        };
        assert_eq!(
            episode_name,
            if same_episode {
                "New Leaves"
            } else {
                "Episode"
            }
        );
        assert_eq!(
            details.plot,
            if same_episode {
                "A forest in spring."
            } else {
                "A year in the forest."
            }
        );
        assert_eq!(
            details.rotten_tomatoes,
            if same_episode { "97%" } else { "" }
        );
        assert_eq!(details.metacritic, "80");
    }
}

#[test]
fn first_provider_match_keeps_the_shelf_across_case_variants_of_sigma() {
    let mut local = episode("", "2019");
    let mut fresh = episode("tt1000001", "2019");
    let fp = FileFingerprint {
        size_bytes: 130,
        modified_unix_secs: 7,
        ..FileFingerprint::default()
    };
    local.set_fingerprint(fp);
    fresh.set_fingerprint(fp);
    local.set_shelf_genre("Drama".into());
    if let AxonCatalogRecord::TvSeriesEpisode {
        show_name,
        series_imdb_url,
        ..
    } = &mut local
    {
        *show_name = "ΧΟΡΟΣ".into();
        series_imdb_url.clear();
    }
    if let AxonCatalogRecord::TvSeriesEpisode { show_name, .. } = &mut fresh {
        *show_name = "χοροσ".into();
    }
    keep_live_choices(&mut fresh, &local);
    assert_eq!(fresh.shelf_genre(), "Drama");
}

#[test]
fn series_page_refresh_preserves_imported_score_and_shelf_after_reopening() {
    use crate::Core::{
        catalogue::{CATALOGUE_FOLDER, CatalogUpdate, Catalogue},
        exchange,
        omdb::{FileFacts, OmdbClient},
        scanner::compute_fingerprint,
    };
    use std::fs;
    let dir = std::env::temp_dir().join(format!("kinochest-page-refresh-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let root = dir.join("Library");
    fs::create_dir(&root).unwrap();
    let key = "Harbour.S01E01.mkv";
    let path = root.join(key);
    fs::write(&path, [0u8; 48]).unwrap();
    let fp = compute_fingerprint(&path).unwrap();
    let mut saved = episode("tt1000001", "2021");
    if let AxonCatalogRecord::TvSeriesEpisode {
        series_imdb_id,
        series_imdb_url,
        show_name,
        last_lookup_unix_secs,
        ..
    } = &mut saved
    {
        series_imdb_id.clear();
        series_imdb_url.push_str("?ref_=episode");
        *show_name = "Harbour".into();
        // An offline rename left a fresh title lookup due.
        *last_lookup_unix_secs = 0;
    }
    saved.set_file_path(path.display().to_string());
    saved.set_raw_filename(key.into());
    saved.set_fingerprint(fp);
    assert!(saved.set_episode_imdb_id("tt1000002"));
    saved.set_title_imdb_rating("8.1");
    saved.set_series_imdb_rating("9.2");
    saved.set_imdb_rated_unix_secs(80);
    saved.set_shelf_genre("Mystery".into());
    saved.set_watched(true);
    let mut catalog = catalog_with(vec![(key, saved)]);
    catalog.library_root = root.display().to_string();
    catalog.root_identity = crate::Core::media_identity::root_id(&root).unwrap();
    let export = dir.join("catalogue.axn2");
    // Existing catalogues can retain the page without a separate ID.
    // A new import should restore that ID before any provider lookup.
    let mut page_only = catalog.clone();
    page_only.reindex_series();
    assert_eq!(page_only.entries[key].series_imdb_id(), "");
    exchange::export(&export, &catalog).unwrap();
    catalog
        .entries
        .get_mut(key)
        .unwrap()
        .set_title_imdb_rating("");
    catalog.entries = exchange::import(&export, &catalog).unwrap().matched;
    catalog.reindex_series();
    assert_eq!(catalog.entries[key].series_imdb_id(), "tt1000001");
    assert_eq!(catalog.entries[key].title_imdb_id(), "tt1000002");
    assert_eq!(catalog.entries[key].details().imdb_rating, "8.1");

    let (base, seen) = crate::Core::test_server::serve(vec![
        ("GET", "t=Harbour", 200, r#"{"Title":"Harbour","Year":"2021","Type":"series","totalSeasons":"1","imdbID":"tt1000001","imdbRating":"7.7","Response":"True"}"#.into()),
        ("GET", "Season=1&Episode=1", 200, r#"{"Title":"The Pier","Type":"episode","Season":"1","Episode":"1","imdbID":"tt1000002","seriesID":"tt1000001","imdbRating":"N/A","Response":"True"}"#.into()),
    ]);
    let mut client = OmdbClient::with_endpoint("test".into(), None, format!("{base}/"), true);
    let parsed = crate::Core::parser::parse_video_path(&path, Some(&root));
    let (incoming, info) = client
        .resolve_media_record(&parsed, FileFacts::new(&path, fp), 100)
        .unwrap();
    assert_eq!(seen.lock().unwrap().len(), 2);
    assert_eq!(incoming.title_imdb_id(), "tt1000002");
    assert!(incoming.details().imdb_rating.is_empty());
    let mut scan = result_seeing(&[key]);
    scan.resolved.push((key.into(), incoming));
    scan.series_info.extend(info);
    for (name, mut catalog) in [("page-only", page_only), ("imported", catalog)] {
        assert_eq!(apply_scan_result(&mut catalog, &scan).updated, 1);
        let store = dir.join(name);
        fs::create_dir(&store).unwrap();
        let catalogue_folder = store.join(CATALOGUE_FOLDER);
        Catalogue::open(&catalogue_folder)
            .unwrap()
            .save(&CatalogUpdate::full(catalog))
            .unwrap();
        let mut reopened = Catalogue::open(&catalogue_folder)
            .unwrap()
            .load(&root)
            .unwrap()
            .catalog;
        let row = &reopened.entries[key];
        assert_eq!(row.series_imdb_id(), "tt1000001");
        assert_eq!(row.title_imdb_id(), "tt1000002");
        assert_eq!(row.details().imdb_rating, "8.1");
        assert_eq!(row.series_imdb_rating(), "9.2");
        assert_eq!(row.imdb_rated_unix_secs(), 80);
        assert_eq!(row.shelf_genre(), "Mystery");
        assert!(row.is_watched());
        assert!(!apply_scan_result(&mut reopened, &scan).changed());
    }
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn series_page_refresh_rejects_unverified_pages_and_conflicting_providers() {
    for (field, page, old_provider, new_provider) in [
        ("", "https://www.imdb.com/title/tt1000003/", "", ""),
        ("", "https://example.invalid/title/tt1000001/", "", ""),
        ("", "https://www.imdb.com/name/tt1000001/", "", ""),
        ("tt1000003", "https://www.imdb.com/title/tt1000001/", "", ""),
        ("", "https://www.imdb.com/title/tt1000001/", "123", "456"),
        (
            "",
            "https://www.imdb.com/title/tt1000001/",
            "invalid",
            "456",
        ),
    ] {
        let mut saved = episode(field, "2021");
        assert!(saved.set_episode_imdb_id("tt1000002"));
        let mut fresh = episode("tt1000001", "2021");
        if let AxonCatalogRecord::TvSeriesEpisode {
            series_imdb_url,
            series_tvdb_id,
            ..
        } = &mut saved
        {
            *series_imdb_url = page.into();
            *series_tvdb_id = old_provider.into();
        }
        if let AxonCatalogRecord::TvSeriesEpisode { series_tvdb_id, .. } = &mut fresh {
            *series_tvdb_id = new_provider.into();
        }
        assert!(fresh.set_episode_imdb_id("tt1000002"));
        saved.set_shelf_genre("Mystery".into());
        saved.set_title_imdb_rating("8.1");
        keep_live_choices(&mut fresh, &saved);
        assert!(fresh.details().imdb_rating.is_empty());
        assert!(fresh.shelf_genre().is_empty());
    }
}

#[test]
fn series_page_refresh_keeps_the_genre_but_never_another_episodes_score() {
    let mut saved = episode("tt1000001", "2021");
    assert!(saved.set_episode_imdb_id("tt1000002"));
    if let AxonCatalogRecord::TvSeriesEpisode { series_imdb_id, .. } = &mut saved {
        *series_imdb_id = " N/A ".into();
    }
    saved.set_shelf_genre("Mystery".into());
    saved.set_title_imdb_rating("8.1");
    saved.set_imdb_rated_unix_secs(80);
    let mut fresh = episode("tt1000001", "2021");
    assert!(fresh.set_episode_imdb_id("tt1000003"));
    keep_live_choices(&mut fresh, &saved);
    assert_eq!(fresh.title_imdb_id(), "tt1000003");
    assert!(fresh.details().imdb_rating.is_empty());
    assert_eq!(fresh.imdb_rated_unix_secs(), 0);
    assert_eq!(fresh.shelf_genre(), "Mystery");
}

#[test]
fn missing_series_ids_cannot_carry_a_different_shows_shelf() {
    let mut old = episode("N/A", "2001");
    old.set_shelf_genre("Drama".into());
    let mut fresh = episode("N/A", "2020");
    keep_live_choices(&mut fresh, &old);
    assert!(fresh.shelf_genre().is_empty());
    assert!(same_identity(Some(("N/A", "")), [("007", "7")]));
    assert!(!same_identity(
        Some(("tt1000001", "tt1000002")),
        [("7", "7")]
    ));
    assert!(!same_identity(
        Some(("tt1000001", "tt1000001")),
        [("8", "7")]
    ));
}

#[test]
fn a_trailer_cannot_supply_the_manual_genre_after_a_rescan() {
    let mut trailer = episode("tt1000001", "2019");
    trailer.set_shelf_genre("Fantasy".into());
    let mut catalog = catalog_with(vec![("North.S01E02.mkv", episode("tt1000001", "2019"))]);
    let hidden = BTreeMap::from([("Extras/North.S01E01.mkv".to_owned(), trailer)]);
    assert!(apply_series_shelves(&mut catalog, &BTreeMap::new(), &hidden).is_empty());
    catalog.entries.extend(hidden);
    catalog.reindex_series();
    assert!(series_shelves(&catalog).is_empty());
    assert!(catalog.entries["North.S01E02.mkv"].shelf_genre().is_empty());
}

#[test]
fn a_filtered_extra_restores_a_shelf_only_without_a_visible_choice() {
    let mut extra = episode("tt1000001", "2019");
    extra.set_shelf_genre("Drama".into());
    let hidden = BTreeMap::from([("extra".to_owned(), extra)]);
    let mut catalog = catalog_with(vec![("first", episode("tt1000001", "2019"))]);
    let edits = apply_series_shelves(&mut catalog, &BTreeMap::new(), &hidden);
    assert_eq!(edits, ["first"]);
    assert_eq!(catalog.entries["first"].shelf_genre(), "Drama");
    catalog
        .entries
        .get_mut("first")
        .unwrap()
        .set_shelf_genre("Comedy".into());
    catalog
        .entries
        .insert("second".into(), episode("tt1000001", "2019"));
    let edits = apply_series_shelves(&mut catalog, &BTreeMap::new(), &hidden);
    assert_eq!(edits, ["second"]);
    assert_eq!(catalog.entries["second"].shelf_genre(), "Comedy");
    assert_eq!(hidden["extra"].shelf_genre(), "Drama");
}

#[test]
fn a_completed_score_lookup_can_still_omit_movie_details() {
    let mut live = movie("Film", "tt1000001", false);
    live.set_poster_url("https://example.invalid/p.jpg".into());
    if let AxonCatalogRecord::Movie { details, .. } = &mut live {
        details.runtime = "101 min".into();
        details.plot = "Earlier".into();
    }
    let mut fresh = movie("Film", "tt1000001", false);
    if let AxonCatalogRecord::Movie {
        details,
        scores_checked_unix_secs,
        ..
    } = &mut fresh
    {
        *scores_checked_unix_secs = 50;
        details.plot = "New".into();
    }
    keep_live_choices(&mut fresh, &live);
    assert_eq!(fresh.details().runtime, "101 min");
    assert_eq!(fresh.details().plot, "New");
    assert_eq!(fresh.poster_url(), live.poster_url());
}

#[test]
fn a_same_second_score_check_survives_a_rescan_without_copying_missing_values() {
    let mut live = movie("Film", "tt1000001", false);
    if let AxonCatalogRecord::Movie {
        details,
        tmdb_id,
        scores_checked_unix_secs,
        ..
    } = &mut live
    {
        *tmdb_id = "12".into();
        *scores_checked_unix_secs = 1;
        details.rotten_tomatoes = " n/A ".into();
        details.metacritic = " ".into();
    }
    let mut fresh = movie("Film", "tt1000001", false);
    if let AxonCatalogRecord::Movie {
        last_lookup_unix_secs,
        ..
    } = &mut fresh
    {
        *last_lookup_unix_secs = 50;
    }
    keep_live_choices(&mut fresh, &live);
    assert!(fresh.details().rotten_tomatoes.is_empty());
    assert!(matches!(
        fresh,
        AxonCatalogRecord::Movie {
            scores_checked_unix_secs: 1,
            ..
        }
    ));
    assert!(scores::wanted_at(&catalog_with(vec![("film.mkv", fresh.clone())]), 50).is_empty());
    if let AxonCatalogRecord::Movie { details, .. } = &mut fresh {
        details.rotten_tomatoes = "86%".into();
    }
    keep_live_choices(&mut live, &fresh);
    assert_eq!(live.details().rotten_tomatoes, "86%");
}

#[test]
fn restoring_a_tmdb_id_keeps_the_actual_time_of_an_empty_score_check() {
    let mut live = movie("Film", "tt1000001", false);
    let mut fresh = live.clone();
    if let AxonCatalogRecord::Movie { tmdb_id, .. } = &mut live {
        *tmdb_id = "12".into();
    }
    if let AxonCatalogRecord::Movie {
        scores_checked_unix_secs,
        last_lookup_unix_secs,
        ..
    } = &mut fresh
    {
        *scores_checked_unix_secs = *last_lookup_unix_secs;
    }
    keep_live_choices(&mut fresh, &live);
    assert!(matches!(&fresh, AxonCatalogRecord::Movie {
        tmdb_id, scores_checked_unix_secs: 1, last_lookup_unix_secs: 1, ..
    } if tmdb_id == "12"));
    assert!(scores::wanted_at(&catalog_with(vec![("film.mkv", fresh)]), 1).is_empty());
}

#[test]
fn rescan_does_not_restore_impossible_scores_over_a_valid_reply() {
    let mut saved = movie("Film", "tt1000001", false);
    let mut reply = saved.clone();
    if let AxonCatalogRecord::Movie {
        details,
        scores_checked_unix_secs,
        imdb_rated_unix_secs,
        ..
    } = &mut saved
    {
        details.imdb_rating = "11.0".into();
        details.metacritic = "-2".into();
        details.rotten_tomatoes = "190%".into();
        *scores_checked_unix_secs = 120;
        *imdb_rated_unix_secs = 120;
    }
    if let AxonCatalogRecord::Movie { details, .. } = &mut reply {
        details.imdb_rating = "8.7".into();
        details.metacritic = "91".into();
        details.rotten_tomatoes = "97%".into();
    }
    keep_live_choices(&mut reply, &saved);
    assert_eq!(reply.details().imdb_rating, "8.7");
    assert_eq!(reply.details().metacritic, "91");
    assert_eq!(reply.details().rotten_tomatoes, "97%");

    let mut episode = episode("tt1000001", "2019");
    episode.set_episode_imdb_id("tt1000002");
    let mut reply = episode.clone();
    episode.set_title_imdb_rating("N/A");
    episode.set_series_imdb_rating("20");
    episode.set_imdb_rated_unix_secs(120);
    reply.set_title_imdb_rating("8.8");
    reply.set_series_imdb_rating("7.6");
    keep_live_choices(&mut reply, &episode);
    assert_eq!(reply.details().imdb_rating, "8.8");
    assert_eq!(reply.series_imdb_rating(), "7.6");
}

#[test]
fn a_future_critic_timestamp_cannot_overwrite_a_new_check_after_clock_correction() {
    let mut live = movie("Film", "tt1000001", false);
    let mut fresh = live.clone();
    for (record, score, when) in [(&mut live, "12%", u64::MAX), (&mut fresh, "76%", 501)] {
        if let AxonCatalogRecord::Movie {
            details,
            scores_checked_unix_secs,
            ..
        } = record
        {
            details.rotten_tomatoes = score.into();
            *scores_checked_unix_secs = when;
        }
    }
    keep_live_choices(&mut fresh, &live);
    assert_eq!(fresh.details().rotten_tomatoes, "76%");
    assert!(matches!(
        fresh,
        AxonCatalogRecord::Movie {
            scores_checked_unix_secs: 501,
            ..
        }
    ));
}

#[test]
fn a_partial_native_reply_keeps_the_show_and_episode_links_together() {
    let mut live = episode("tt1000001", "2019");
    let mut incoming = episode("", "2019");
    for record in [&mut live, &mut incoming] {
        if let AxonCatalogRecord::TvSeriesEpisode {
            series_tmdb_id,
            episode_tmdb_id,
            series_imdb_id,
            series_imdb_url,
            ..
        } = record
        {
            *series_tmdb_id = "12".into();
            *episode_tmdb_id = "34".into();
            if series_imdb_id.is_empty() {
                series_imdb_url.clear();
            }
        }
    }
    assert!(live.set_episode_imdb_id("tt1000002"));
    let mut different = incoming.clone();
    if let AxonCatalogRecord::TvSeriesEpisode {
        episode_tmdb_id, ..
    } = &mut different
    {
        *episode_tmdb_id = "35".into();
    }
    keep_live_choices(&mut different, &live);
    assert!(different.title_imdb_id().is_empty());
    assert!(different.series_imdb_id().is_empty());

    let mut catalog = catalog_with(vec![
        ("first", live.clone()),
        ("second", episode("tt1000001", "2019")),
    ]);
    let mut scan = result_seeing(&["first", "second"]);
    scan.resolved.push(("first".into(), incoming));
    apply_scan_result(&mut catalog, &scan);
    let saved = &catalog.entries["first"];
    assert_eq!(saved.series_imdb_id(), live.series_imdb_id());
    assert_eq!(saved.primary_link(), live.primary_link());
    assert_eq!(
        models::series_info_link([saved]),
        models::series_info_link([&live])
    );
    assert_eq!(
        catalog.series_links.key(saved),
        catalog.series_links.key(&catalog.entries["second"])
    );
}

#[test]
fn an_omitted_rating_survives_before_the_first_imdb_dataset_check() {
    let mut live = episode("tt1000001", "2019");
    assert!(live.set_episode_imdb_id("tt1000002"));
    live.set_title_imdb_rating("7.6");
    live.set_series_imdb_rating("8.4");
    assert_eq!(live.imdb_rated_unix_secs(), 0);
    for (id, score) in [("tt1000002", "7.6"), ("tt1000003", "")] {
        let mut incoming = episode("tt1000001", "2019");
        assert!(incoming.set_episode_imdb_id(id));
        keep_live_choices(&mut incoming, &live);
        assert_eq!(incoming.details().imdb_rating, score);
        assert_eq!(incoming.series_imdb_rating(), "8.4");
        assert_eq!(incoming.imdb_rated_unix_secs(), 0);
        incoming.set_title_imdb_rating("9.2");
        incoming.set_series_imdb_rating("9.0");
        keep_live_choices(&mut incoming, &live);
        assert_eq!(incoming.details().imdb_rating, "9.2");
        assert_eq!(incoming.series_imdb_rating(), "9.0");
    }
}

#[test]
fn a_newer_empty_native_check_keeps_only_unambiguous_episode_pages() {
    let mut source = episode("tt1000001", "2022");
    if let AxonCatalogRecord::TvSeriesEpisode {
        series_tmdb_id,
        episode_tmdb_id,
        ..
    } = &mut source
    {
        *series_tmdb_id = "101".into();
        *episode_tmdb_id = "201".into();
    }
    let mut saved = source.clone();
    saved.set_title_imdb_rating("7.8");
    saved.set_series_imdb_rating("8.1");
    saved.set_imdb_rated_unix_secs(80);
    saved.set_imdb_listed_unix_secs(70);
    source.set_imdb_listed_unix_secs(100);
    for (field, page, retained) in [
        ("", "tt1000002", true),
        ("tt1000002", "tt1000002", true),
        ("tt1000002", "tt1000003", false),
        ("tt1000002", "tt1000001", false),
        ("", "tt1000001", false),
    ] {
        if let AxonCatalogRecord::TvSeriesEpisode {
            episode_imdb_id,
            episode_imdb_url,
            ..
        } = &mut saved
        {
            *episode_imdb_id = field.into();
            *episode_imdb_url = omdb::imdb_title_url(page);
        }
        let mut incoming = source.clone();
        keep_live_choices(&mut incoming, &saved);
        assert_eq!(
            incoming.title_imdb_id(),
            if retained { "tt1000002" } else { "" }
        );
        assert_eq!(
            incoming.details().imdb_rating,
            if retained { "7.8" } else { "" }
        );
        assert_eq!(incoming.imdb_listed_unix_secs(), 100);
        assert_eq!(incoming.series_imdb_rating(), "8.1");

        let mut corrected = source.clone();
        assert!(corrected.set_episode_imdb_id("tt1000004"));
        keep_live_choices(&mut corrected, &saved);
        assert_eq!(corrected.title_imdb_id(), "tt1000004");
        assert!(corrected.details().imdb_rating.is_empty());
        assert_eq!(corrected.imdb_rated_unix_secs(), 0);
    }
}

#[test]
fn a_title_refresh_does_not_repeat_a_recent_native_episode_id_check() {
    let mut live = episode("tt1000001", "2019");
    if let AxonCatalogRecord::TvSeriesEpisode {
        series_tvdb_id,
        episode_tvdb_id,
        ..
    } = &mut live
    {
        *series_tvdb_id = "123".into();
        *episode_tvdb_id = "456".into();
    }
    live.set_imdb_listed_unix_secs(100);
    for (id, check, expected) in [("456", 0, 100), ("457", 0, 0), ("456", 150, 150)] {
        let mut fresh = live.clone();
        fresh.set_imdb_listed_unix_secs(check);
        if let AxonCatalogRecord::TvSeriesEpisode {
            episode_tvdb_id, ..
        } = &mut fresh
        {
            *episode_tvdb_id = id.into();
        }
        keep_live_choices(&mut fresh, &live);
        assert_eq!(fresh.imdb_listed_unix_secs(), expected);
        assert_eq!(
            lookup::NativeEpisode::from_record(&fresh).unwrap().due(200),
            expected == 0
        );
    }
}

#[test]
fn only_the_same_episode_retains_native_links_and_details() {
    let mut live = episode("tt1000001", "2019");
    if let AxonCatalogRecord::TvSeriesEpisode {
        series_tvdb_id,
        episode_tvdb_id,
        details,
        ..
    } = &mut live
    {
        *series_tvdb_id = "11".into();
        *episode_tvdb_id = "22".into();
        details.runtime = "38 min".into();
    }
    let mut renumbered = live.clone();
    assert!(live.set_episode_imdb_id("tt1000002"));
    if let AxonCatalogRecord::TvSeriesEpisode { episode_number, .. } = &mut renumbered {
        *episode_number = 2;
    }
    keep_live_choices(&mut renumbered, &live);
    assert!(renumbered.title_imdb_id().is_empty());
    for (id, series, ep, runtime) in [
        ("tt1000002", "11", "22", "38 min"),
        ("tt1000003", "", "", ""),
    ] {
        let mut fresh = episode("tt1000001", "2019");
        assert!(fresh.set_episode_imdb_id(id));
        keep_live_choices(&mut fresh, &live);
        assert_eq!(fresh.details().runtime, runtime);
        assert!(matches!(&fresh, AxonCatalogRecord::TvSeriesEpisode {
            series_tvdb_id, episode_tvdb_id, ..
        } if series_tvdb_id == series && episode_tvdb_id == ep));
    }
}

#[test]
fn native_episode_identity_preserves_details_without_an_imdb_link() {
    let mut old = episode("", "2019");
    if let AxonCatalogRecord::TvSeriesEpisode {
        series_imdb_url,
        series_tvdb_id,
        episode_tvdb_id,
        details,
        ..
    } = &mut old
    {
        series_imdb_url.clear();
        *series_tvdb_id = "12".into();
        *episode_tvdb_id = "34".into();
        details.plot = "An older description".into();
    }
    for (id, expected) in [("34", "An older description"), ("35", ""), ("", "")] {
        let mut incoming = old.clone();
        if let AxonCatalogRecord::TvSeriesEpisode {
            episode_tvdb_id,
            details,
            ..
        } = &mut incoming
        {
            *episode_tvdb_id = id.into();
            details.plot.clear();
        }
        keep_live_choices(&mut incoming, &old);
        assert_eq!(incoming.details().plot, expected);
    }
    let mut incoming = old.clone();
    assert!(old.set_episode_imdb_id("tt1000001"));
    assert!(incoming.set_episode_imdb_id("tt1000002"));
    if let AxonCatalogRecord::TvSeriesEpisode { details, .. } = &mut incoming {
        details.plot.clear();
    }
    keep_live_choices(&mut incoming, &old);
    assert!(incoming.details().plot.is_empty());
}

#[test]
fn series_updates_follow_only_links_that_survive_pruning() {
    let mut bridge = episode("tt1000001", "2019");
    let mut other = episode("", "2019");
    for record in [&mut bridge, &mut other] {
        if let AxonCatalogRecord::TvSeriesEpisode { series_tvdb_id, .. } = record {
            *series_tvdb_id = "11".into();
        }
    }
    let mut catalog = catalog_with(vec![("a", bridge), ("b", other)]);
    let mut result = result_seeing(&["a", "b"]);
    result.series_info.insert(
        "id:tt1000001".into(),
        SeriesInfo {
            show_name: "Show".into(),
            year_display: "2019".into(),
            poster_url: String::new(),
            plot: "Shared".into(),
            imdb_rating: String::new(),
        },
    );
    let mut kept = catalog.clone();
    apply_scan_result(&mut kept, &result);
    assert_eq!(kept.entries["b"].series_plot(), "Shared");
    catalog.reindex_series();
    result.seen_keys.remove("a");
    apply_scan_result(&mut catalog, &result);
    assert!(!catalog.entries.contains_key("a"));
    assert!(catalog.entries["b"].series_plot().is_empty());
}

#[test]
fn watched_toggle_made_during_the_scan_survives_the_merge() {
    // The scan re-resolved A while the user marked it watched.
    let mut catalog = catalog_with(vec![("A.mkv", movie("A", "tt0000001", true))]);
    let mut result = result_seeing(&["A.mkv"]);
    result
        .resolved
        .push(("A.mkv".into(), movie("A Better Title", "tt0000001", false)));
    let summary = apply_scan_result(&mut catalog, &result);
    let merged = &catalog.entries["A.mkv"];
    assert!(merged.is_watched());
    assert!(matches!(merged, AxonCatalogRecord::Movie { title, .. } if title == "A Better Title"));
    assert_eq!(summary.updated, 1);
}

#[test]
fn manual_match_made_during_the_scan_is_never_replaced() {
    let mut manual = movie("Chosen", "tt0000009", false);
    manual.set_manual_match(true);
    let mut catalog = catalog_with(vec![("A.mkv", manual.clone())]);
    let mut result = result_seeing(&["A.mkv"]);
    result
        .resolved
        .push(("A.mkv".into(), movie("Guess", "tt0000001", false)));
    apply_scan_result(&mut catalog, &result);
    assert!(
        matches!(&catalog.entries["A.mkv"], AxonCatalogRecord::Movie { imdb_id, .. } if imdb_id == "tt0000009")
    );
}

#[test]
fn a_video_deleted_during_the_scan_stays_deleted() {
    // The scan looked A up (a changed file) and found B unchanged; then, before it ended, the
    // user deleted both. Merging its results puts A back; forgetting the deleted takes it out.
    let mut catalog = catalog_with(vec![("C.mkv", movie("C", "tt0000003", false))]);
    let mut result = result_seeing(&["A.mkv", "B.mkv", "C.mkv"]);
    result
        .resolved
        .push(("A.mkv".into(), movie("A", "tt0000001", false)));
    apply_scan_result(&mut catalog, &result);
    assert!(catalog.entries.contains_key("A.mkv"));
    let deleted: HashSet<String> = ["A.mkv".to_string(), "B.mkv".to_string()].into();
    assert_eq!(forget_deleted(&mut catalog, &deleted), 1);
    assert_eq!(
        catalog.entries.keys().collect::<Vec<_>>(),
        vec!["C.mkv"],
        "the rest is kept"
    );
    assert_eq!(forget_deleted(&mut catalog, &HashSet::new()), 0);
}

#[test]
fn pruning_skips_unreadable_folders_and_incomplete_walks() {
    let mut catalog = catalog_with(vec![
        ("Gone.mkv", movie("Gone", "", false)),
        ("TV/Show/Season 01/E1.mkv", movie("E1", "", true)),
        ("Kept.mkv", movie("Kept", "", false)),
    ]);
    let mut result = result_seeing(&["Kept.mkv"]);
    result.unreadable_dirs.push("TV/Show".into());
    let summary = apply_scan_result(&mut catalog, &result);
    assert_eq!(summary.pruned, 1);
    assert!(catalog.entries.contains_key("TV/Show/Season 01/E1.mkv"));
    assert!(!catalog.entries.contains_key("Gone.mkv"));

    let mut catalog = catalog_with(vec![("Gone.mkv", movie("Gone", "", false))]);
    let mut result = result_seeing(&[]);
    result.walk_incomplete = true;
    assert_eq!(apply_scan_result(&mut catalog, &result).pruned, 0);
    let mut result = result_seeing(&[]);
    result.cancelled = true;
    assert_eq!(apply_scan_result(&mut catalog, &result).pruned, 0);
}

#[test]
fn merged_series_keep_earliest_shelf_recent_corrections_and_distinct_old_posters() {
    let _activity = resources::activity();
    let mut first = episode("tt1000001", "2019");
    first.set_shelf_genre("Mystery".into());
    first.set_poster_url("a.jpg".into());
    let mut last = first.clone();
    last.set_poster_url("b.jpg".into());
    last.set_shelf_genre("Drama".into());
    last.set_series_imdb_rating("8.8");
    last.set_imdb_rated_unix_secs(100);
    let mut pinned = episode("tt1000001", "2019");
    pinned.set_manual_match(true);
    pinned.set_poster_url("pinned.jpg".into());
    let mut catalog = catalog_with(vec![("a.mkv", first), ("y.mkv", pinned), ("z.mkv", last)]);
    // Two identical episode numbers straddle a full window. The first
    // filename breaks the shelf tie even when a later reply renames both.
    for i in 0..parallel::ROW_BATCH {
        catalog
            .entries
            .insert(format!("film-{i}.mkv"), movie("Film", "", false));
    }
    let mut scan = ScanResult {
        seen_keys: catalog.entries.keys().cloned().collect(),
        started_unix_secs: 1,
        ..Default::default()
    };
    scan.series_info.insert(
        "id:tt1000001".into(),
        SeriesInfo {
            show_name: "Renamed".into(),
            year_display: "2019 - 2024".into(),
            poster_url: "new.jpg".into(),
            plot: "Shared".into(),
            imdb_rating: "7.5".into(),
        },
    );
    let summary = apply_scan_result(&mut catalog, &scan);
    assert_eq!(summary.updated, 3);
    assert_eq!(
        summary.edits.keys,
        BTreeSet::from(["a.mkv".into(), "y.mkv".into(), "z.mkv".into()])
    );
    assert_eq!(
        summary.edits.old_posters,
        BTreeSet::from([
            (PosterKind::Show, "a.jpg".into()),
            (PosterKind::Show, "b.jpg".into()),
        ])
    );
    for key in ["a.mkv", "y.mkv", "z.mkv"] {
        assert_eq!(catalog.entries[key].shelf_genre(), "Mystery");
    }
    assert_eq!(catalog.entries["y.mkv"].poster_url(), "pinned.jpg");
    assert_eq!(catalog.entries["z.mkv"].poster_url(), "new.jpg");
    assert_eq!(catalog.entries["z.mkv"].series_imdb_rating(), "8.8");
    assert_eq!(catalog.entries["a.mkv"].series_imdb_rating(), "7.5");
    assert!(!apply_scan_result(&mut catalog, &scan).changed());
}

#[test]
fn an_incomplete_scan_checks_volume_conflicts_beyond_the_first_window() {
    let _activity = resources::activity();
    let file = |volume, number| {
        let mut row = movie("Film", "", true);
        row.set_fingerprint(FileFingerprint {
            object: Some([volume, number]),
            ..*row.fingerprint()
        });
        row
    };
    let mut catalog = catalog_with(vec![("a", file(1, 1)), ("z", file(2, 1))]);
    let mut scan = result_seeing(&["new"]);
    scan.walk_incomplete = true;
    scan.resolved.push(("new".into(), file(1, 2)));
    for i in 0..parallel::ROW_BATCH {
        let key = format!("middle-{i}");
        catalog
            .entries
            .insert(key.clone(), movie("Skip", "", false));
        scan.seen_keys.insert(key);
    }
    // The late source is on a different volume, so its old file number
    // cannot rule out a move. Report it present and only volume 1 remains.
    assert!(!apply_scan_result(&mut catalog, &scan).changed());
    assert!(!catalog.entries.contains_key("new"));
    scan.seen_keys.insert("z".into());
    assert_eq!(apply_scan_result(&mut catalog, &scan).added, 1);
    assert!(catalog.entries["a"].is_watched());
}

#[test]
fn batched_rating_checks_keep_reply_order_and_late_remount_vetoes() {
    let _activity = resources::activity();
    let mut row = unlinked_copy(1);
    assert!(row.set_episode_imdb_id("tt1000111"));
    row.set_fingerprint(FileFingerprint {
        object: Some([1, 1]),
        ..*row.fingerprint()
    });
    let mut catalog = catalog_with(vec![("a", row.clone()), ("b", row.clone())]);
    let mut scan = result_seeing(&["a", "b"]);
    scan.ratings.push(copy_reply("a", &row, None));
    scan.ratings
        .resize(parallel::ROW_BATCH, copy_reply("gone", &row, None));
    let mut newer = copy_reply("a", &row, None);
    newer.rating = "9.1".into();
    scan.ratings.push(newer);
    let mut stale = copy_reply("b", &row, None);
    stale.fingerprint.object = Some([1, 2]);
    scan.refreshed
        .push(("b".into(), "/new/Show.S01E01.mkv".into(), stale.fingerprint));
    scan.ratings.push(stale);
    let summary = apply_scan_result(&mut catalog, &scan);
    assert_eq!(summary.updated, 1);
    assert_eq!(summary.refreshed, 0);
    assert_eq!(catalog.entries["a"].details().imdb_rating, "9.1");
    assert_eq!(catalog.entries["b"], row);
}

#[test]
fn metadata_only_scan_saves_each_affected_episode_once() {
    let mut first = episode("tt1000001", "2019");
    first.set_shelf_genre("Mystery".into());
    first.set_poster_url("old.jpg".into());
    let second = episode("tt1000001", "2019");
    let mut catalog = catalog_with(vec![
        ("first", first.clone()),
        ("second", second),
        ("other", movie("Other", "", false)),
    ]);
    catalog.reindex_series();
    let mut result = result_seeing(&["first", "second", "other"]);
    first.set_series_plot("new plot");
    result.resolved.push(("first".into(), first));
    result.series_info.insert(
        "id:tt1000001".into(),
        SeriesInfo {
            show_name: "Show".into(),
            year_display: "2019 - 2022".into(),
            poster_url: "fresh.jpg".into(),
            plot: "Newer".into(),
            imdb_rating: "7".into(),
        },
    );
    let summary = apply_scan_result(&mut catalog, &result);
    assert_eq!(summary.updated, 2);
    assert!(!summary.needs_full_save());
    assert_eq!(
        summary.edits.keys,
        BTreeSet::from(["first".into(), "second".into()])
    );
    assert_eq!(
        summary.edits.old_posters,
        BTreeSet::from([(PosterKind::Show, "old.jpg".into())])
    );
    assert_eq!(catalog.entries["second"].shelf_genre(), "Mystery");
    assert_eq!(catalog.entries["second"].series_plot(), "Newer");
    let no_change = apply_scan_result(&mut catalog, &result_seeing(&["first", "second", "other"]));
    assert!(!no_change.changed() && no_change.edits.keys.is_empty());
}

#[test]
fn renamed_or_replaced_files_require_a_complete_catalogue_save() {
    let first = movie("Film", "", false);
    let mut catalog = catalog_with(vec![("Film.mkv", first.clone())]);
    let mut result = result_seeing(&["Film.mkv"]);
    let mut fresh = first.clone();
    fresh.set_file_path("/other/Film.mkv".into());
    result.resolved.push(("Film.mkv".into(), fresh));
    assert!(apply_scan_result(&mut catalog, &result).needs_full_save());
    let mut fresh = catalog.entries["Film.mkv"].clone();
    fresh.set_fingerprint(FileFingerprint {
        modified_subsec_nanos: 100,
        ..*first.fingerprint()
    });
    result.resolved[0].1 = fresh;
    assert!(apply_scan_result(&mut catalog, &result).needs_full_save());
    let pruned = apply_scan_result(&mut catalog, &result_seeing(&[]));
    assert!(pruned.needs_full_save());
}

#[test]
fn a_new_episode_receiving_a_shelf_is_not_counted_as_an_edit_too() {
    let mut first = episode("tt1000001", "2019");
    first.set_shelf_genre("Comedy".into());
    let mut catalog = catalog_with(vec![("one", first)]);
    catalog.reindex_series();
    let mut result = result_seeing(&["one", "two"]);
    result
        .resolved
        .push(("two".into(), episode("tt1000001", "2019")));
    let summary = apply_scan_result(&mut catalog, &result);
    assert_eq!(catalog.entries["two"].shelf_genre(), "Comedy");
    assert_eq!((summary.added, summary.updated), (1, 0));
    assert!(summary.needs_full_save());
}

#[test]
fn the_posters_of_pruned_videos_are_noted() {
    let mut gone = movie("Gone", "tt0000001", false);
    gone.set_poster_url("https://example.invalid/gone.jpg".into());
    let mut gone_episode = episode("tt1000001", "2019 - 2023");
    gone_episode.set_poster_url("https://example.invalid/show.jpg".into());
    let mut catalog = catalog_with(vec![
        ("Gone.mkv", gone),
        ("Show.S01E01.mkv", gone_episode),
        ("Plain.mkv", movie("Plain", "", false)),
        ("Kept.mkv", movie("Kept", "tt0000002", false)),
    ]);
    let summary = apply_scan_result(&mut catalog, &result_seeing(&["Kept.mkv"]));
    assert_eq!(summary.pruned, 3);
    let mut posters = summary.pruned_posters.clone();
    posters.sort();
    assert_eq!(
        posters,
        vec![
            (PosterKind::Movie, String::new()),
            (
                PosterKind::Movie,
                "https://example.invalid/gone.jpg".to_string()
            ),
            (
                PosterKind::Show,
                "https://example.invalid/show.jpg".to_string()
            ),
        ],
        "one poster each, a movie's or a show's, empty for a video without one"
    );
    // Nothing pruned, nothing noted.
    let mut result = result_seeing(&[]);
    result.walk_incomplete = true;
    assert!(
        apply_scan_result(&mut catalog, &result)
            .pruned_posters
            .is_empty()
    );
}

#[test]
fn moves_rekey_records_and_keep_everything_else() {
    let mut moved = movie("A", "tt0000001", true);
    moved.set_added_unix_secs(1_700_000_000);
    let mut catalog = catalog_with(vec![("Old/A.mkv", moved)]);
    let mut result = result_seeing(&["New/A.mkv"]);
    result.moved.push(MovedEntry {
        from: "Old/A.mkv".into(),
        to: "New/A.mkv".into(),
        file_path: "/lib/New/A.mkv".into(),
        raw_filename: "A.mkv".into(),
        fingerprint: FileFingerprint {
            size_bytes: 100,
            modified_unix_secs: 7,
            modified_subsec_nanos: 0,
            object: None,
        },
    });
    let summary = apply_scan_result(&mut catalog, &result);
    assert_eq!(summary.moved, 1);
    assert_eq!(summary.pruned, 0);
    let record = &catalog.entries["New/A.mkv"];
    assert!(record.is_watched());
    assert_eq!(record.file_path(), "/lib/New/A.mkv");
    assert_eq!(record.added_unix_secs(), 1_700_000_000);
}

#[test]
fn a_video_keeps_when_it_was_added_and_one_new_has_the_scans_date() {
    // A video looked up again keeps the catalog's date, whatever the scan's record says.
    let mut known = movie("Heat", "tt0113277", false);
    known.set_added_unix_secs(1_700_000_000);
    let mut catalog = catalog_with(vec![("Heat.mkv", known)]);
    let mut result = result_seeing(&["Heat.mkv", "Ronin.mkv"]);
    result
        .resolved
        .push(("Heat.mkv".into(), movie("Heat (1995)", "tt0113277", false)));
    let mut new = movie("Ronin", "tt0122690", false);
    new.set_added_unix_secs(1_800_000_000);
    result.resolved.push(("Ronin.mkv".into(), new));
    let summary = apply_scan_result(&mut catalog, &result);
    assert_eq!((summary.added, summary.updated), (1, 1));
    assert_eq!(catalog.entries["Heat.mkv"].added_unix_secs(), 1_700_000_000);
    assert_eq!(
        catalog.entries["Ronin.mkv"].added_unix_secs(),
        1_800_000_000
    );
}

#[test]
fn renamed_file_inherits_watched_flag() {
    let mut catalog = catalog_with(vec![("Old.mkv", movie("Old", "tt0000001", true))]);
    let mut result = result_seeing(&["New.mkv"]);
    result
        .resolved
        .push(("New.mkv".into(), movie("New", "tt0000002", false)));
    result
        .renamed_from
        .insert("New.mkv".into(), "Old.mkv".into());
    apply_scan_result(&mut catalog, &result);
    assert!(catalog.entries["New.mkv"].is_watched());
    assert!(!catalog.entries.contains_key("Old.mkv"));
}

#[test]
fn swapped_local_show_folders_keep_the_shelf_with_the_files() {
    let a = "East/Show.S01E01.mkv";
    let b = "West/Show.S01E01.mkv";
    let sibling = "West/Show.S01E02.mkv";
    for stays in [false, true] {
        let mut catalog = catalog_with(vec![]);
        let mut scan = result_seeing(&[a, b]);
        for (from, to, id, shelf) in [(a, b, 1, "Comedy"), (b, a, 2, "Drama")] {
            let mut row = episode("", "2019");
            if let AxonCatalogRecord::TvSeriesEpisode {
                series_imdb_url, ..
            } = &mut row
            {
                series_imdb_url.clear();
            }
            let fp = movie("Test", "", false)
                .fingerprint()
                .with_object(Some([1, id]));
            row.set_fingerprint(fp);
            row.set_file_path(format!("/lib/{from}"));
            row.set_watched(id == 1);
            row.set_shelf_genre(shelf.into());
            scan.exchanged.insert(to.into(), from.into());
            scan.moved.push(MovedEntry {
                from: from.into(),
                to: to.into(),
                file_path: format!("/lib/{to}"),
                raw_filename: row.raw_filename().to_owned(),
                fingerprint: fp,
            });
            catalog.entries.insert(from.into(), row);
        }
        if stays {
            let mut row = catalog.entries[b].clone();
            if let AxonCatalogRecord::TvSeriesEpisode { episode_number, .. } = &mut row {
                *episode_number = 2;
            }
            row.set_file_path(format!("/lib/{sibling}"));
            row.set_raw_filename("Show.S01E02.mkv".into());
            row.set_fingerprint(row.fingerprint().with_object(Some([1, 3])));
            scan.seen_keys.insert(sibling.into());
            catalog.entries.insert(sibling.into(), row);
        }
        catalog.reindex_series();
        let change = apply_scan_result(&mut catalog, &scan);
        assert_eq!(change.moved, 2);
        assert!(change.needs_full_save());
        assert!(catalog.entries[b].is_watched());
        assert_eq!(catalog.entries[a].shelf_genre(), "Drama");
        assert_eq!(
            catalog.entries[b].shelf_genre(),
            if stays { "Drama" } else { "Comedy" }
        );
        assert!(!apply_scan_result(&mut catalog, &result_seeing(&[a, b, sibling])).changed());
    }
}

#[test]
fn first_provider_match_accepts_a_new_file_number_but_rejects_a_replacement_shelf() {
    let key = "Show.S01E01.mkv";
    let stamp = *movie("Test", "", false).fingerprint();
    for (stored, expected) in [
        (None, "Mystery"),
        (Some([1, 2]), "Mystery"),
        (Some([1, 3]), ""),
    ] {
        let mut row = episode("", "2019");
        if let AxonCatalogRecord::TvSeriesEpisode {
            series_imdb_url, ..
        } = &mut row
        {
            series_imdb_url.clear();
        }
        row.set_fingerprint(stamp.with_object(stored));
        row.set_shelf_genre("Mystery".into());
        let mut catalog = catalog_with(vec![(key, row)]);
        let mut scan = result_seeing(&[key]);
        let mut fresh = episode("tt1000001", "2019");
        fresh.set_fingerprint(stamp.with_object(Some([1, 2])));
        scan.resolved.push((key.into(), fresh));
        apply_scan_result(&mut catalog, &scan);
        assert_eq!(catalog.entries[key].shelf_genre(), expected);
    }
}

#[test]
fn a_local_show_keeps_its_shelf_and_live_edits_across_a_folder_and_file_rename() {
    let old = "Old/Show.S01E01.mkv";
    let new = "New/Show.S01E01.HD.mkv";
    let mut local = episode("", "2019");
    if let AxonCatalogRecord::TvSeriesEpisode {
        series_imdb_url, ..
    } = &mut local
    {
        series_imdb_url.clear();
    }
    local.set_fingerprint(FileFingerprint {
        size_bytes: 130,
        modified_unix_secs: 7,
        modified_subsec_nanos: 0,
        object: None,
    });
    local.set_file_path(format!("/lib/{old}"));
    local.set_added_unix_secs(42);
    let mut fresh = local.clone();
    fresh.set_file_path(format!("/lib/{new}"));
    fresh.set_raw_filename("Show.S01E01.HD.mkv".into());
    let mut result = result_seeing(&[new]);
    result.renamed_from.insert(new.into(), old.into());
    result.resolved.push((new.into(), fresh));

    local.set_watched(true);
    local.set_shelf_genre("Drama".into());
    let mut catalog = catalog_with(vec![(old, local)]);
    let summary = apply_scan_result(&mut catalog, &result);
    assert_eq!((summary.moved, summary.pruned), (1, 0));
    assert!(!catalog.entries.contains_key(old));
    let moved = &catalog.entries[new];
    assert!(moved.is_watched());
    assert_eq!(moved.shelf_genre(), "Drama");
    assert_eq!(moved.added_unix_secs(), 42);
    assert_eq!(moved.file_path(), format!("/lib/{new}"));
}

#[test]
fn a_reparsed_episode_keeps_its_shelf_when_the_folder_supplies_its_title() {
    let mut original = episode("", "Unknown");
    if let AxonCatalogRecord::TvSeriesEpisode {
        show_name,
        series_imdb_url,
        ..
    } = &mut original
    {
        *show_name = "S01E01".into();
        series_imdb_url.clear();
    }
    original.set_raw_filename("S01E01.mkv".into());
    original.set_file_path("/library/North Valley (2019)/S01E01.mkv".into());
    original.set_fingerprint(FileFingerprint {
        size_bytes: 130,
        modified_unix_secs: 7,
        modified_subsec_nanos: 0,
        object: None,
    });
    let mut corrected = original.clone();
    if let AxonCatalogRecord::TvSeriesEpisode {
        show_name,
        year_display,
        ..
    } = &mut corrected
    {
        *show_name = "North Valley".into();
        *year_display = "2019".into();
    }
    original.set_shelf_genre("Mystery".into());
    keep_live_choices(&mut corrected, &original);
    assert_eq!(corrected.shelf_genre(), "Mystery");
    corrected.set_fingerprint(FileFingerprint {
        size_bytes: 131,
        modified_unix_secs: 7,
        modified_subsec_nanos: 0,
        object: None,
    });
    keep_live_choices(&mut corrected, &original);
    assert!(corrected.shelf_genre().is_empty());
}

#[test]
fn a_remounted_library_retains_a_local_shelf_when_the_relative_key_is_unchanged() {
    let key = "Show/Show.S01E01.mkv";
    let mut local = episode("", "2019");
    if let AxonCatalogRecord::TvSeriesEpisode {
        series_imdb_url, ..
    } = &mut local
    {
        series_imdb_url.clear();
    }
    local.set_file_path(format!("/old/{key}"));
    local.set_shelf_genre("Mystery".into());
    let mut fresh = local.clone();
    fresh.set_file_path(format!("/new/{key}"));
    fresh.set_shelf_genre(String::new());
    let mut catalog = catalog_with(vec![(key, local)]);
    let mut result = result_seeing(&[key]);
    result.resolved.push((key.to_owned(), fresh));
    assert_eq!(apply_scan_result(&mut catalog, &result).updated, 1);
    assert_eq!(catalog.entries[key].shelf_genre(), "Mystery");
    assert_eq!(catalog.entries[key].file_path(), format!("/new/{key}"));
    assert!(!apply_scan_result(&mut catalog, &result).changed());
}

#[test]
fn learning_a_local_series_year_preserves_its_shelf_but_a_remake_does_not() {
    let key = "Show.S01E01.mkv";
    let mut old = episode("", "Unknown");
    if let AxonCatalogRecord::TvSeriesEpisode {
        series_imdb_url, ..
    } = &mut old
    {
        series_imdb_url.clear();
    }
    old.set_fingerprint(FileFingerprint {
        size_bytes: 200,
        modified_unix_secs: 42,
        modified_subsec_nanos: 0,
        object: None,
    });
    old.set_file_path(key.to_owned());
    let mut fresh = old.clone();
    old.set_shelf_genre("Drama".into());
    let mut catalog = catalog_with(vec![(key, old)]);
    for (year, expected) in [("2018", "Drama"), ("2024", "")] {
        if let AxonCatalogRecord::TvSeriesEpisode { year_display, .. } = &mut fresh {
            *year_display = year.into();
        }
        let mut scan = result_seeing(&[key]);
        scan.resolved.push((key.into(), fresh.clone()));
        apply_scan_result(&mut catalog, &scan);
        assert_eq!(catalog.entries[key].shelf_genre(), expected);
    }
}

#[test]
fn a_first_provider_match_keeps_a_local_shelf_only_for_the_same_show() {
    let mut local = episode("", "2019");
    if let AxonCatalogRecord::TvSeriesEpisode {
        series_imdb_url, ..
    } = &mut local
    {
        series_imdb_url.clear();
    }
    let fp = FileFingerprint {
        size_bytes: 130,
        modified_unix_secs: 7,
        modified_subsec_nanos: 0,
        object: None,
    };
    local.set_fingerprint(fp);
    local.set_shelf_genre("Mystery".into());
    let mut fresh = episode("tt1000001", "2019 - 2024");
    fresh.set_fingerprint(fp);
    let mut result = result_seeing(&["a.mkv"]);
    result.resolved.push(("a.mkv".into(), fresh.clone()));
    let mut catalog = catalog_with(vec![("a.mkv", local.clone())]);
    apply_scan_result(&mut catalog, &result);
    assert_eq!(catalog.entries["a.mkv"].shelf_genre(), "Mystery");

    let mut destination = fresh.clone();
    destination.set_shelf_genre("Drama".into());
    let mut catalog = catalog_with(vec![("a.mkv", local.clone()), ("b.mkv", destination)]);
    result.seen_keys.insert("b.mkv".into());
    apply_scan_result(&mut catalog, &result);
    assert_eq!(catalog.entries["a.mkv"].shelf_genre(), "Drama");

    let mut remake = episode("tt1000002", "2025");
    remake.set_fingerprint(fp);
    keep_live_choices(&mut remake, &local);
    assert!(remake.shelf_genre().is_empty());
    fresh.set_fingerprint(FileFingerprint {
        size_bytes: 140,
        ..fp
    });
    keep_live_choices(&mut fresh, &local);
    assert!(fresh.shelf_genre().is_empty());
}

#[test]
fn a_series_rating_survives_a_scan_before_the_episode_has_an_imdb_id() {
    let mut live = episode("tt1000001", "2019");
    live.set_series_imdb_rating("8.4");
    live.set_imdb_rated_unix_secs(101);
    live.set_title_imdb_rating("7.1");
    let mut incoming = episode("tt1000001", "2019");
    incoming.set_series_imdb_rating("6.2");
    let mut result = result_seeing(&["Show.S01E01.mkv"]);
    result
        .resolved
        .push(("Show.S01E01.mkv".into(), incoming.clone()));
    result.series_info.insert(
        "id:tt1000001".into(),
        SeriesInfo {
            show_name: "Show".into(),
            year_display: "2019".into(),
            poster_url: String::new(),
            plot: String::new(),
            imdb_rating: "6.2".into(),
        },
    );
    let mut catalog = catalog_with(vec![("Show.S01E01.mkv", live.clone())]);
    apply_scan_result(&mut catalog, &result);
    let saved = &catalog.entries["Show.S01E01.mkv"];
    assert_eq!(saved.series_imdb_rating(), "8.4");
    assert_eq!(saved.imdb_rated_unix_secs(), 101);
    assert!(saved.details().imdb_rating.is_empty());

    assert!(incoming.set_episode_imdb_id("tt1000002"));
    keep_live_choices(&mut incoming, &live);
    assert_eq!(incoming.series_imdb_rating(), "8.4");
    assert!(incoming.details().imdb_rating.is_empty());
    assert_eq!(incoming.imdb_rated_unix_secs(), 0);
}

#[test]
fn series_updates_respect_newer_fix_match_details_on_the_same_show() {
    let mut chosen = episode("tt1000001", "2019 - 2024");
    chosen.set_manual_match(true);
    chosen.set_poster_url("https://example.invalid/chosen.jpg".into());
    chosen.set_imdb_rating("8.0".into(), 101);
    let mut earlier = episode("tt1000001", "2019 - Present");
    earlier.set_manual_match(true);
    let mut catalog = catalog_with(vec![("A.mkv", chosen.clone()), ("B.mkv", earlier)]);
    let mut result = result_seeing(&["A.mkv", "B.mkv"]);
    result.started_unix_secs = 100;
    result.series_info.insert(
        "id:tt1000001".into(),
        SeriesInfo {
            show_name: "Older title".into(),
            year_display: "2019 - 2023".into(),
            poster_url: "https://example.invalid/older.jpg".into(),
            plot: "Earlier details".into(),
            imdb_rating: "6.2".into(),
        },
    );

    assert_eq!(apply_scan_result(&mut catalog, &result).updated, 1);
    assert_eq!(catalog.entries["A.mkv"], chosen);
    assert_eq!(catalog.entries["B.mkv"].series_plot(), "Earlier details");
}

#[test]
fn a_re_resolved_record_keeps_the_shelf_the_user_chose() {
    let mut chosen = movie("Film", "tt0000001", true);
    chosen.set_shelf_genre("Western".into());
    let mut catalog = catalog_with(vec![("Film.mkv", chosen)]);
    let mut result = result_seeing(&["Film.mkv"]);
    let mut fresh = movie("Film (Remastered)", "tt0000001", false);
    fresh.set_fingerprint(FileFingerprint {
        size_bytes: 2,
        modified_unix_secs: 2,
        modified_subsec_nanos: 0,
        object: None,
    });
    result.resolved.push(("Film.mkv".into(), fresh));
    apply_scan_result(&mut catalog, &result);
    let record = &catalog.entries["Film.mkv"];
    assert_eq!(record.shelf_genre(), "Western");
    assert!(record.is_watched());
}

#[test]
fn a_re_resolved_movie_keeps_its_series_while_it_is_the_same_movie() {
    let mut known = movie("Pines", "tt9000010101", false);
    known.set_collection("295", "Pines of the North Collection", 500);
    let mut other = movie("Other", "tt0000002", false);
    other.set_collection("295", "Pines of the North Collection", 500);
    let mut catalog = catalog_with(vec![("P.mkv", known), ("O.mkv", other)]);
    let mut result = result_seeing(&["P.mkv", "O.mkv"]);
    // OMDb looked both up again: the first is the same movie, the second another one now.
    result
        .resolved
        .push(("P.mkv".into(), movie("Pines!", "tt9000010101", false)));
    result
        .resolved
        .push(("O.mkv".into(), movie("Another", "tt0000003", false)));
    apply_scan_result(&mut catalog, &result);
    let kept = &catalog.entries["P.mkv"];
    assert_eq!(
        (
            kept.collection_tmdb_id(),
            kept.collection_checked_unix_secs()
        ),
        ("295", 500)
    );
    let asked_again = &catalog.entries["O.mkv"];
    assert_eq!(
        (
            asked_again.collection_tmdb_id(),
            asked_again.collection_checked_unix_secs()
        ),
        ("", 0)
    );
    // A scan that asked TMDB has its answer kept.
    let mut result = result_seeing(&["P.mkv"]);
    let mut fresh = movie("Pines", "tt9000010101", false);
    fresh.set_collection("", "", 900);
    result.resolved.push(("P.mkv".into(), fresh));
    apply_scan_result(&mut catalog, &result);
    let answered = &catalog.entries["P.mkv"];
    assert_eq!(
        (
            answered.collection_tmdb_id(),
            answered.collection_checked_unix_secs()
        ),
        ("", 900)
    );
}

#[test]
fn stale_paths_are_refreshed_and_series_info_propagates() {
    let mut catalog = catalog_with(vec![
        ("Film.mkv", movie("Film", "tt0000001", false)),
        ("Show.S01E01.mkv", episode("tt1000001", "2019 - Present")),
        ("Show.S01E02.mkv", episode("tt1000001", "2019 - Present")),
    ]);
    let mut result = result_seeing(&["Film.mkv", "Show.S01E01.mkv", "Show.S01E02.mkv"]);
    result.refreshed.push((
        "Film.mkv".into(),
        "/new/mount/Film.mkv".into(),
        FileFingerprint {
            size_bytes: 100,
            modified_unix_secs: 7,
            modified_subsec_nanos: 0,
            object: None,
        },
    ));
    result.series_info.insert(
        "id:tt1000001".into(),
        SeriesInfo {
            show_name: "Show".into(),
            year_display: "2019 - 2023".into(),
            poster_url: "https://example.invalid/show.jpg".into(),
            plot: "A show about a show.".into(),
            imdb_rating: "8.1".into(),
        },
    );
    let summary = apply_scan_result(&mut catalog, &result);
    assert_eq!(
        catalog.entries["Film.mkv"].file_path(),
        "/new/mount/Film.mkv"
    );
    assert_eq!(summary.refreshed, 1);
    for key in ["Show.S01E01.mkv", "Show.S01E02.mkv"] {
        assert!(
            matches!(&catalog.entries[key], AxonCatalogRecord::TvSeriesEpisode { year_display, .. } if year_display == "2019 - 2023")
        );
        assert_eq!(
            catalog.entries[key].poster_url(),
            "https://example.invalid/show.jpg",
            "the series poster reaches every episode"
        );
        assert_eq!(
            catalog.entries[key].series_plot(),
            "A show about a show.",
            "so does what the series is about"
        );
        assert_eq!(
            catalog.entries[key].series_imdb_rating(),
            "8.1",
            "and IMDb's rating of it"
        );
    }
    assert_eq!(summary.updated, 2);
}

#[test]
fn identical_results_change_nothing() {
    let mut catalog = catalog_with(vec![("A.mkv", movie("A", "tt0000001", false))]);
    let mut result = result_seeing(&["A.mkv"]);
    result
        .resolved
        .push(("A.mkv".into(), movie("A", "tt0000001", false)));
    assert!(!apply_scan_result(&mut catalog, &result).changed());
}

#[test]
fn corrected_clock_keeps_fresh_imdb_values_and_fills_only_gaps() {
    let mut show = episode("tt1000001", "2019");
    show.set_episode_imdb_id("tt1000002");
    for mut live in [movie("Film", "tt1000003", false), show] {
        let tv = matches!(live, AxonCatalogRecord::TvSeriesEpisode { .. });
        live.set_title_imdb_rating("6.2");
        if tv {
            live.set_series_imdb_rating("7.1");
        }
        for (old, incoming, expect, stamp) in [
            (u64::MAX, 501, "8.4", 501),
            (u64::MAX, 0, "8.4", 0),
            (502, 501, "6.2", 502),
            (501, 501, "8.4", 501),
            (499, 501, "8.4", 501),
        ] {
            live.set_imdb_rated_unix_secs(old);
            let mut fresh = live.clone();
            fresh.set_title_imdb_rating("8.4");
            if tv {
                fresh.set_series_imdb_rating("9.1");
            }
            fresh.set_imdb_rated_unix_secs(incoming);
            keep_live_choices(&mut fresh, &live);
            assert_eq!(fresh.details().imdb_rating, expect);
            assert_eq!(fresh.imdb_rated_unix_secs(), stamp);
            if tv {
                assert_eq!(
                    fresh.series_imdb_rating(),
                    if expect == "8.4" { "9.1" } else { "7.1" }
                );
            }
        }
        live.set_imdb_rated_unix_secs(u64::MAX);
        let mut partial = live.clone();
        partial.set_title_imdb_rating("");
        partial.set_imdb_rated_unix_secs(501);
        keep_live_choices(&mut partial, &live);
        assert_eq!(partial.details().imdb_rating, "6.2");
        assert_eq!(partial.imdb_rated_unix_secs(), 501);
    }
}

#[test]
fn partial_reply_collection_placeholder_is_not_a_new_name() {
    let mut live = movie("Film", "tt1000001", false);
    live.set_collection("017", "Night Sky", 30);
    for (id, name, expected) in [
        ("17", " N/a ", "Night Sky"),
        ("18", "N/A", ""),
        ("17", "Spring", "Spring"),
    ] {
        let mut fresh = movie("Film", "tt1000001", false);
        fresh.set_collection(id, name, 60);
        keep_live_choices(&mut fresh, &live);
        assert!(matches!(fresh,AxonCatalogRecord::Movie{collection,..} if collection==expected));
    }
}

#[test]
fn partial_reply_keeps_matching_numeric_provider_pairs() {
    for tvdb in [true, false] {
        for (show, ep, want_show, want_ep) in [
            ("12", "", "12", "0034"),
            ("", "34", "0012", "34"),
            ("13", "", "13", ""),
            ("", "35", "", "35"),
        ] {
            let mut live = episode("tt1000001", "2019");
            live.set_episode_imdb_id("tt1000002");
            let mut fresh = live.clone();
            for (row, s, e) in [(&mut live, "0012", "0034"), (&mut fresh, show, ep)] {
                if let AxonCatalogRecord::TvSeriesEpisode {
                    series_tmdb_id,
                    episode_tmdb_id,
                    series_tvdb_id,
                    episode_tvdb_id,
                    ..
                } = row
                {
                    let (a, b) = if tvdb {
                        (series_tvdb_id, episode_tvdb_id)
                    } else {
                        (series_tmdb_id, episode_tmdb_id)
                    };
                    *a = s.into();
                    *b = e.into();
                }
            }
            keep_live_choices(&mut fresh, &live);
            if let AxonCatalogRecord::TvSeriesEpisode {
                series_tmdb_id,
                episode_tmdb_id,
                series_tvdb_id,
                episode_tvdb_id,
                ..
            } = fresh
            {
                let (a, b) = if tvdb {
                    (series_tvdb_id, episode_tvdb_id)
                } else {
                    (series_tmdb_id, episode_tmdb_id)
                };
                assert_eq!(a, want_show);
                assert_eq!(b, want_ep);
            }
        }
    }
}

#[test]
fn partial_reply_conflicting_episode_page_blocks_detail_transfer() {
    let mut live = episode("tt1000001", "2019");
    live.set_episode_imdb_id("tt1000002");
    let mut fresh = live.clone();
    if let AxonCatalogRecord::TvSeriesEpisode { details, .. } = &mut live {
        details.director = "Original director".into();
    }
    if let AxonCatalogRecord::TvSeriesEpisode {
        episode_imdb_url, ..
    } = &mut fresh
    {
        *episode_imdb_url = "https://www.imdb.com/title/tt1000003/".into();
    }
    keep_live_choices(&mut fresh, &live);
    assert!(fresh.details().director.is_empty());
}

fn native_episode_row(show: &str, id: &str, tvdb: bool) -> AxonCatalogRecord {
    let mut r = episode(show, "2021");
    if let AxonCatalogRecord::TvSeriesEpisode {
        series_imdb_url,
        series_tvdb_id,
        episode_tvdb_id,
        series_tmdb_id,
        episode_tmdb_id,
        ..
    } = &mut r
    {
        if scores::missing(show) {
            series_imdb_url.clear();
        }
        let (s, e) = if tvdb {
            (series_tvdb_id, episode_tvdb_id)
        } else {
            (series_tmdb_id, episode_tmdb_id)
        };
        *s = "123".into();
        *e = id.into();
    }
    r
}

#[test]
fn linked_refresh_new_series_keeps_a_verified_episode_without_delaying_series_check() {
    for tvdb in [true, false] {
        let mut live = native_episode_row("", "456", tvdb);
        assert!(live.set_episode_imdb_id("tt1000002"));
        live.set_title_imdb_rating("8.1");
        live.set_imdb_rated_unix_secs(123);
        live.set_imdb_listed_unix_secs(100);
        for (show, id, expected) in [
            ("tt1000001", "456", "tt1000002"),
            ("tt1000002", "456", ""),
            ("tt1000001", "457", ""),
        ] {
            let mut fresh = native_episode_row(show, id, tvdb);
            keep_live_choices(&mut fresh, &live);
            assert_eq!(fresh.title_imdb_id(), expected);
            assert_eq!(
                fresh.details().imdb_rating,
                if expected.is_empty() { "" } else { "8.1" }
            );
            assert_eq!(fresh.imdb_rated_unix_secs(), 0);
            assert_eq!(
                fresh.imdb_listed_unix_secs(),
                if expected.is_empty() { 0 } else { 100 }
            );
            assert_eq!(fresh.series_imdb_id(), show);
        }
    }
}

#[test]
fn partial_native_refresh_retains_only_the_verified_episode_score() {
    for tvdb in [true, false] {
        for (old_parent, parent) in [("", "tt1000001"), ("tt1000001", "")] {
            let mut live = native_episode_row(old_parent, "456", tvdb);
            assert!(live.set_episode_imdb_id("tt1000002"));
            live.set_title_imdb_rating("8.1");
            live.set_series_imdb_rating("9.3");
            live.set_imdb_rated_unix_secs(123);
            live.set_imdb_listed_unix_secs(100);
            for (score, expected) in [("", "8.1"), ("N/A", "8.1"), ("6.2", "6.2")] {
                let mut fresh = native_episode_row(parent, "", tvdb);
                assert!(fresh.set_episode_imdb_id("tt1000002"));
                fresh.set_title_imdb_rating(score);
                let mut wanted = fresh.clone();
                wanted.set_title_imdb_rating(expected);
                keep_live_choices(&mut fresh, &live);
                assert_eq!(fresh, wanted);
            }
        }
    }
}

#[test]
fn partial_native_refresh_rejects_conflicts_and_missing_evidence() {
    let mut live = native_episode_row("", "456", true);
    assert!(live.set_episode_imdb_id("tt1000002"));
    live.set_title_imdb_rating("8.1");
    for (id, tvdb, imdb) in [
        ("457", true, "tt1000002"),
        ("invalid", true, "tt1000002"),
        ("", false, "tt1000002"),
        ("", true, "tt1000003"),
        ("", true, ""),
    ] {
        let mut fresh = native_episode_row("tt1000001", id, tvdb);
        if !imdb.is_empty() {
            assert!(fresh.set_episode_imdb_id(imdb));
        }
        keep_live_choices(&mut fresh, &live);
        assert!(fresh.details().imdb_rating.is_empty());
    }
    for (number, page) in [(2, "tt1000002"), (1, "tt1000003")] {
        let mut fresh = native_episode_row("tt1000001", "", true);
        assert!(fresh.set_episode_imdb_id("tt1000002"));
        if let AxonCatalogRecord::TvSeriesEpisode {
            episode_number,
            episode_imdb_url,
            ..
        } = &mut fresh
        {
            *episode_number = number;
            *episode_imdb_url = omdb::imdb_title_url(page);
        }
        keep_live_choices(&mut fresh, &live);
        assert!(fresh.details().imdb_rating.is_empty());
    }
}

#[test]
fn linked_refresh_native_pair_retains_only_its_own_missing_score() {
    for tvdb in [true, false] {
        let mut live = native_episode_row("tt1000001", "456", tvdb);
        live.set_title_imdb_rating("7.3");
        live.set_series_imdb_rating("9.1");
        live.set_imdb_rated_unix_secs(55);
        for (id, rating, expected) in [
            ("456", "", "7.3"),
            ("457", "", ""),
            ("456", "6.2", "6.2"),
            ("", "", ""),
        ] {
            let mut fresh = native_episode_row("tt1000001", id, tvdb);
            fresh.set_title_imdb_rating(rating);
            keep_live_choices(&mut fresh, &live);
            assert_eq!(fresh.details().imdb_rating, expected);
            assert_eq!(fresh.series_imdb_rating(), "9.1");
        }
    }
}

#[test]
fn a_first_episode_link_preserves_the_verified_native_score_and_stays_due() {
    for tvdb in [true, false] {
        let mut live = native_episode_row("tt1000001", "456", tvdb);
        live.set_title_imdb_rating("7.3");
        live.set_series_imdb_rating("9.1");
        live.set_imdb_rated_unix_secs(55);
        for (show, id, score, expected) in [
            ("tt1000001", "456", "", "7.3"),
            ("tt1000001", "0456", "N/A", "7.3"),
            ("", "456", "", "7.3"),
            ("tt1000001", "456", "6.2", "6.2"),
            ("tt1000001", "457", "", ""),
            ("tt1000001", "", "", ""),
            ("tt1000003", "456", "", ""),
        ] {
            let mut fresh = native_episode_row(show, id, tvdb);
            assert!(fresh.set_episode_imdb_id("tt1000002"));
            fresh.set_title_imdb_rating(score);
            keep_live_choices(&mut fresh, &live);
            assert_eq!(fresh.title_imdb_id(), "tt1000002");
            assert_eq!(fresh.details().imdb_rating, expected);
            assert_eq!(fresh.imdb_rated_unix_secs(), 0);
        }
        let mut wrong_page = native_episode_row("tt1000001", "456", tvdb);
        assert!(wrong_page.set_episode_imdb_id("tt1000002"));
        if let AxonCatalogRecord::TvSeriesEpisode {
            episode_imdb_url, ..
        } = &mut wrong_page
        {
            *episode_imdb_url = omdb::imdb_title_url("tt1000003");
        }
        keep_live_choices(&mut wrong_page, &live);
        assert!(wrong_page.details().imdb_rating.is_empty());

        let mut show_page = native_episode_row("", "456", tvdb);
        assert!(show_page.set_episode_imdb_id("tt1000001"));
        keep_live_choices(&mut show_page, &live);
        assert!(show_page.details().imdb_rating.is_empty());
    }
}

#[test]
fn linked_refresh_placeholder_series_restores_verified_links() {
    let mut live = native_episode_row("tt1000001", "456", false);
    live.set_episode_imdb_id("tt1000002");
    live.set_title_imdb_rating("7.4");
    for placeholder in [" N/A ", " ", "n/a"] {
        let mut fresh = native_episode_row(placeholder, "456", false);
        keep_live_choices(&mut fresh, &live);
        assert_eq!(fresh.series_imdb_id(), "tt1000001");
        assert_eq!(fresh.series_group_key(), live.series_group_key());
        assert_eq!(fresh.title_imdb_id(), "tt1000002");
        assert_eq!(fresh.details().imdb_rating, "7.4");
    }
}

#[test]
fn a_show_chosen_by_hand_drops_the_imdb_title_it_does_not_confirm() {
    for tvdb in [true, false] {
        let mut live = native_episode_row("tt1000001", "456", tvdb);
        assert!(live.set_episode_imdb_id("tt1000002"));
        live.set_title_imdb_rating("7.4");
        live.set_series_imdb_rating("9.1");
        live.set_imdb_rated_unix_secs(55);
        live.set_shelf_genre("Mystery".into());
        live.set_watched(true);
        live.set_added_unix_secs(77);
        for (series, kept) in [("tt1000001", true), ("", false), ("tt1000003", false)] {
            let mut fresh = native_episode_row(series, "456", tvdb);
            keep_show_choices(&mut fresh, &live);
            assert_eq!(fresh.series_imdb_id(), series);
            assert_eq!(fresh.title_imdb_id() == "tt1000002", kept, "{series}");
            assert_eq!(fresh.series_imdb_rating(), if kept { "9.1" } else { "" });
            assert_eq!(fresh.details().imdb_rating, if kept { "7.4" } else { "" });
            // The show is the same by the ID of the service that knows it, unless IMDb disagrees.
            let same = series != "tt1000003";
            assert_eq!(fresh.shelf_genre(), if same { "Mystery" } else { "" });
            assert!(fresh.is_watched() && fresh.added_unix_secs() == 77);
        }
        // Without an IMDb title in the old match, its other details still fill what is missing.
        let mut unlinked = native_episode_row("", "456", tvdb);
        unlinked.set_title_imdb_rating("6.6");
        let mut fresh = native_episode_row("tt1000001", "456", tvdb);
        keep_show_choices(&mut fresh, &unlinked);
        assert_eq!(fresh.details().imdb_rating, "6.6");
    }
}
