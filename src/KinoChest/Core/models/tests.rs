use crate::Core::{axon_store, catalogue, fixtures::movie, merge};
#[test]
fn missing_episode_page_uses_its_own_id() {
    let mut r = episode("tt1000001", "tt1000002");
    if let AxonCatalogRecord::TvSeriesEpisode {
        episode_imdb_url, ..
    } = &mut r
    {
        episode_imdb_url.clear();
    }
    assert_eq!(r.info_link().0, omdb::imdb_title_url("tt1000002"));
}

#[test]
fn episode_page_cannot_reopen_the_series_by_referral() {
    let mut r = episode("tt1000001", "");
    if let AxonCatalogRecord::TvSeriesEpisode {
        episode_imdb_url, ..
    } = &mut r
    {
        *episode_imdb_url = "https://m.imdb.com/title/tt1000001/?ref_=x".into();
    }
    assert!(r.info_link().0.is_empty());
}

#[test]
fn contradictory_episode_page_falls_back_to_tmdb() {
    let mut r = episode("tt1000001", "tt1000002");
    if let AxonCatalogRecord::TvSeriesEpisode {
        episode_imdb_url,
        series_tmdb_id,
        episode_tmdb_id,
        ..
    } = &mut r
    {
        *episode_imdb_url = omdb::imdb_title_url("tt1000003");
        *series_tmdb_id = "42".into();
        *episode_tmdb_id = "55".into();
    }
    assert_eq!(r.info_link().0, tmdb::episode_url(42, 1, 1));
}

#[test]
fn an_episode_identifier_alone_counts_as_a_match() {
    let mut r = episode("", "tt1000002");
    if let AxonCatalogRecord::TvSeriesEpisode {
        episode_imdb_url, ..
    } = &mut r
    {
        episode_imdb_url.clear();
    }
    assert!(r.has_match());
}

#[test]
fn native_episode_pages_are_not_unmatched() {
    let mut r = episode("", "");
    if let AxonCatalogRecord::TvSeriesEpisode {
        episode_tvdb_id, ..
    } = &mut r
    {
        *episode_tvdb_id = "42".into();
    }
    assert!(r.has_match());
}

#[test]
fn series_id_without_a_url_is_still_matched() {
    let mut r = episode("tt1000001", "");
    if let AxonCatalogRecord::TvSeriesEpisode {
        series_imdb_url, ..
    } = &mut r
    {
        series_imdb_url.clear();
    }
    assert!(r.has_match());
}

#[test]
fn a_placeholder_address_is_eligible_for_poster_recovery() {
    let mut lib = AxonDirectoryCatalog::default();
    let mut r = episode("tt1000001", "");
    r.set_poster_url(" N/A ".into());
    lib.entries.insert("one".into(), r);
    let edits = lib.apply_poster_url("tt1000001", "", "https://example.org/poster.jpg", true);
    assert!(edits.keys.contains("one"));
    assert_eq!(
        lib.entries["one"].poster_url(),
        "https://example.org/poster.jpg"
    );
}

#[test]
fn a_missing_replacement_cannot_erase_poster_artwork() {
    let mut lib = AxonDirectoryCatalog::default();
    let mut r = episode("tt1000001", "");
    let url = "https://example.org/old.jpg";
    r.set_poster_url(url.into());
    lib.entries.insert("one".into(), r);
    assert!(
        lib.apply_poster_url("tt1000001", url, "N/A", true)
            .keys
            .is_empty()
    );
    assert_eq!(lib.entries["one"].poster_url(), url);
}

#[test]
fn missing_series_title_keeps_the_verified_name() {
    let mut r = episode("tt1000001", "tt1000002");
    assert!(!r.apply_series_info(" N/A ", "2019", "", "", ""));
}

#[test]
fn missing_artwork_does_not_displace_a_known_poster() {
    let mut r = episode("tt1000001", "tt1000002");
    r.set_poster_url("https://example.org/show.jpg".into());
    r.apply_series_info("Show", "2019", " n/a ", "", "");
    assert_eq!(r.poster_url(), "https://example.org/show.jpg");
}

#[test]
fn missing_plot_does_not_erase_the_saved_synopsis() {
    let mut r = episode("tt1000001", "tt1000002");
    r.set_series_plot("Saved synopsis");
    r.apply_series_info("Show", "2019", "", "   ", "");
    assert_eq!(r.series_plot(), "Saved synopsis");
}

#[test]
fn bad_series_rating_keeps_the_rating_and_check_time() {
    for bad in ["N/A", "12.0", "0.0", "  ", "8.22"] {
        let mut r = episode("tt1000001", "tt1000002");
        r.set_series_imdb_rating("8.2");
        r.set_imdb_rated_unix_secs(42);
        r.apply_series_info("Show", "2019", "", "", bad);
        assert_eq!(r.series_imdb_rating(), "8.2");
        assert_eq!(r.imdb_rated_unix_secs(), 42);
    }
}

#[test]
fn placeholder_plot_cannot_hide_a_real_synopsis() {
    let mut first = episode("tt1000001", "tt1000002");
    let mut second = episode("tt1000001", "tt1000003");
    first.set_series_plot("N/A");
    second.set_series_plot("Available plot");
    assert_eq!(series_plot_of([&first, &second]), "Available plot");
}

#[test]
fn episode_placeholder_uses_the_numbered_label() {
    assert_eq!(episode_display_line("n/a", Some(2), 5), "S02E05");
    assert_eq!(episode_display_line(" N/A ", None, 5), "Episode 5");
}

#[test]
fn equivalent_imdb_links_agree_across_episodes() {
    let a = episode("tt1000001", "tt1000002");
    let mut b = episode("tt1000001", "tt1000003");
    if let AxonCatalogRecord::TvSeriesEpisode {
        series_imdb_url, ..
    } = &mut b
    {
        *series_imdb_url = "https://m.imdb.com/title/tt1000001/?ref_=abc".into();
    }
    for records in [[&a, &b], [&b, &a]] {
        assert_eq!(
            series_info_link(records).0,
            "https://www.imdb.com/title/tt1000001/"
        );
    }
}

#[test]
fn conflicting_imdb_link_uses_the_agreed_tmdb_page() {
    let mut r = linked_episode("tt1000001", "", "12");
    if let AxonCatalogRecord::TvSeriesEpisode {
        series_imdb_url, ..
    } = &mut r
    {
        *series_imdb_url = "https://www.imdb.com/title/tt1000002/".into();
    }
    assert_eq!(series_open_link([&r]).0, tmdb::show_url(12));
}

#[test]
fn missing_series_url_can_be_restored_from_the_verified_id() {
    let mut r = episode("tt1000001", "tt1000002");
    if let AxonCatalogRecord::TvSeriesEpisode {
        series_imdb_url, ..
    } = &mut r
    {
        series_imdb_url.clear();
    }
    assert_eq!(
        series_info_link([&r]).0,
        "https://www.imdb.com/title/tt1000001/"
    );
}

use super::*;

#[test]
fn blank_episode_names_still_have_a_readable_label() {
    assert_eq!(episode_display_line(" ", Some(0), 3), "S00E03");
    assert_eq!(episode_display_line("", None, 3), "Episode 3");
    assert_eq!(
        episode_display_line(" Pilot ", Some(1), 1),
        "Pilot · S01E01"
    );
}

#[test]
fn episode_positions_preserve_long_numbers_and_distinguish_absolute_numbering() {
    assert_eq!(
        episode_display_line("Overture", Some(0), 5),
        "Overture · S00E05"
    );
    assert_eq!(
        episode_display_line("Overture", None, 5),
        "Overture: Episode 5"
    );
    assert_eq!(episode_display_line("Episode", None, 5), "Episode 5");
    assert_eq!(episode_display_line("Episode 5", None, 5), "Episode 5");
    assert_eq!(episode_display_line("Episode", Some(2), 5), "S02E05");
    assert_eq!(episode_display_line("s02e05", Some(2), 5), "S02E05");
    assert_eq!(episode_position(Some(1923), 10012), "S1923E10012");
}

#[test]
fn an_episode_known_by_its_day_shows_the_day() {
    for season in [None, Some(29)] {
        assert_eq!(episode_position(season, 20240315), "2024-03-15");
        assert_eq!(
            episode_display_line("Guest", season, 20240315),
            "Guest · 2024-03-15"
        );
        assert_eq!(
            episode_display_line("Episode", season, 20240315),
            "2024-03-15"
        );
    }
}

#[test]
fn matching_local_show_titles_share_one_watch_history_across_sigma_forms() {
    let mut catalog = AxonDirectoryCatalog::default();
    for (number, title) in [(1, "ΧΟΡΟΣ"), (2, "χοροσ")] {
        let mut record = episode("", "");
        let AxonCatalogRecord::TvSeriesEpisode {
            show_name,
            episode_number,
            ..
        } = &mut record
        else {
            unreachable!()
        };
        *show_name = title.into();
        *episode_number = number;
        record.set_watched(number == 1);
        let file = format!("{title}.S01E{number:02}.mkv");
        record.set_file_path(format!("/tv/{file}"));
        record.set_raw_filename(file.clone());
        catalog.entries.insert(file, record);
    }
    catalog.reindex_series();
    assert_eq!(
        shelf::totals::compute_library_stats(&catalog).series_count,
        1
    );
    assert_eq!(shelf::partly_watched_count(&catalog), 1);
}

fn episode(series_id: &str, episode_id: &str) -> AxonCatalogRecord {
    AxonCatalogRecord::TvSeriesEpisode {
        show_name: "Show".into(),
        year_display: "2019".into(),
        series_imdb_id: series_id.into(),
        series_imdb_url: if series_id.is_empty() {
            String::new()
        } else {
            format!("https://www.imdb.com/title/{series_id}/")
        },
        episode_name: "Pilot".into(),
        season_number: Some(1),
        episode_number: 1,
        episode_imdb_id: episode_id.into(),
        episode_imdb_url: if episode_id.is_empty() {
            String::new()
        } else {
            format!("https://www.imdb.com/title/{episode_id}/")
        },
        raw_filename: "Show.S01E01.mkv".into(),
        file_path: "/tv/Show.S01E01.mkv".into(),
        watched: false,
        fingerprint: FileFingerprint::default(),
        details: ExtendedDetails::default(),
        manual_match: false,
        last_lookup_unix_secs: 0,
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
fn a_duplicate_series_id_cannot_supply_an_episode_link() {
    let duplicate = episode("tt0000001", "tt0000001");
    assert_eq!(duplicate.episode_imdb_url_effective(), "");
    // Its info page has no page of the episode's to open (Series Info opens the series').
    assert_eq!(duplicate.info_link(), (String::new(), "Open on TVDb"));
    assert_eq!(
        series_info_link([&duplicate]),
        (
            "https://www.imdb.com/title/tt0000001/".to_string(),
            "Series Info"
        )
    );

    let proper = episode("tt0000001", "tt0000002");
    assert_eq!(
        proper.episode_imdb_url_effective(),
        "https://www.imdb.com/title/tt0000002/"
    );
}

#[test]
fn tv_links_go_to_tvdb_first_an_episode_to_its_own_page_a_series_to_its() {
    // TVDb identified the episode, and OMDb gave IMDb's pages for it and its series.
    let mut record = episode("tt0000001", "tt0000002");
    if let AxonCatalogRecord::TvSeriesEpisode {
        series_tvdb_id,
        episode_tvdb_id,
        ..
    } = &mut record
    {
        *series_tvdb_id = "81189".into();
        *episode_tvdb_id = "349232".into();
    }
    let tvdb_episode = "https://thetvdb.com/dereferrer/episode/349232".to_string();
    let tvdb_series = "https://thetvdb.com/dereferrer/series/81189".to_string();
    // The episode's info page (and its context menu) opens the episode's own page; Series
    // Info, and a series' context menu, the series' page.
    assert_eq!(record.info_link(), (tvdb_episode.clone(), "Open on TVDb"));
    assert_eq!(record.primary_link(), (tvdb_episode, "TVDb"));
    assert_eq!(
        series_info_link([&record]),
        (tvdb_series.clone(), "Series Info")
    );
    assert_eq!(
        series_open_link([&record]),
        (tvdb_series.clone(), "Open on TVDb")
    );
    // Both of the series' take TVDb's page for it from whichever of its episodes has it.
    let imdb_only = episode("tt0000001", "tt0000003");
    assert_eq!(
        imdb_only.info_link(),
        (
            "https://www.imdb.com/title/tt0000003/".to_string(),
            "Open on IMDb"
        )
    );
    for episodes in [[&imdb_only, &record], [&record, &imdb_only]] {
        assert_eq!(
            series_info_link(episodes),
            (tvdb_series.clone(), "Series Info")
        );
        assert_eq!(
            series_open_link(episodes),
            (tvdb_series.clone(), "Open on TVDb")
        );
    }
    // An episode TVDb's list lacks: its IMDb page, never the series'.
    if let AxonCatalogRecord::TvSeriesEpisode {
        episode_tvdb_id, ..
    } = &mut record
    {
        episode_tvdb_id.clear();
    }
    let imdb_episode = "https://www.imdb.com/title/tt0000002/".to_string();
    assert_eq!(record.info_link(), (imdb_episode, "Open on IMDb"));
    // No site has a page for the episode: nothing to open, named for TVDb, though its
    // series has one.
    if let AxonCatalogRecord::TvSeriesEpisode {
        episode_imdb_id,
        episode_imdb_url,
        ..
    } = &mut record
    {
        episode_imdb_id.clear();
        episode_imdb_url.clear();
    }
    assert_eq!(record.info_link(), (String::new(), "Open on TVDb"));
    assert_eq!(series_info_link([&record]), (tvdb_series, "Series Info"));
    // A series TVDb did not identify: its IMDb page.
    if let AxonCatalogRecord::TvSeriesEpisode { series_tvdb_id, .. } = &mut record {
        series_tvdb_id.clear();
    }
    let imdb_series = "https://www.imdb.com/title/tt0000001/".to_string();
    assert_eq!(
        series_info_link([&record]),
        (imdb_series.clone(), "Series Info")
    );
    assert_eq!(
        series_open_link([&record]),
        (imdb_series.clone(), "Open on IMDb")
    );
    assert_eq!(record.info_link(), (String::new(), "Open on TVDb"));
    // Nothing identified: nothing to open, the info page's button named for TVDb.
    let nothing = episode("", "");
    assert_eq!(nothing.info_link(), (String::new(), "Open on TVDb"));
    assert_eq!(
        series_open_link([&nothing]),
        (String::new(), "Open on TVDb")
    );
    assert_eq!(series_info_link([&nothing]), (String::new(), "Series Info"));
    assert_eq!(nothing.primary_link(), (String::new(), "TVDb"));
}

#[test]
fn a_rating_omdb_gives_leaves_imdbs_own_due_again() {
    let mut record = episode("tt0000001", "");
    assert!(record.set_imdb_rated_unix_secs(500));
    assert!(!record.set_imdb_rated_unix_secs(500));
    assert!(record.set_series_imdb_rating("7.5"));
    // A scan that gives the series' rating OMDb has, the same as kept, keeps IMDb's stamp.
    assert!(!record.apply_series_info("Show", "2019", "", "", "7.5"));
    assert_eq!(record.imdb_rated_unix_secs(), 500);
    // OMDb's different one replaces it and makes IMDb's own due again; so does an episode's
    // own rating OMDb gives.
    assert!(record.apply_series_info("Show", "2019", "", "", "7.0"));
    assert_eq!(record.imdb_rated_unix_secs(), 0);
    record.set_imdb_rated_unix_secs(600);
    record.set_imdb_rating("8.0".into(), 700);
    assert_eq!(
        (
            record.imdb_rated_unix_secs(),
            record.last_lookup_unix_secs()
        ),
        (0, 700)
    );
    // IMDb's own rating is set without touching when the episode was looked up.
    assert!(record.set_title_imdb_rating("8.3"));
    assert!(!record.set_title_imdb_rating("8.3"));
    assert_eq!(
        (
            record.details().imdb_rating.as_str(),
            record.last_lookup_unix_secs()
        ),
        ("8.3", 700)
    );
    // An episode IMDb's list gives an ID gets its page too; one it has keeps it.
    assert_eq!(record.title_imdb_id(), "");
    assert_eq!(record.episode_numbers(), Some((Some(1), 1)));
    assert!(record.set_episode_imdb_id("tt0000009"));
    assert_eq!(record.title_imdb_id(), "tt0000009");
    assert_eq!(
        record.episode_imdb_url_effective(),
        "https://www.imdb.com/title/tt0000009/"
    );
    assert!(!record.set_episode_imdb_id("tt0000010"));
    assert!(record.set_imdb_listed_unix_secs(800));
    assert_eq!(record.imdb_listed_unix_secs(), 800);
    // A movie has no series, numbers, or listing.
    let mut film = AxonCatalogRecord::Movie {
        title: "Film".into(),
        year: "2001".into(),
        imdb_id: "tt0000005".into(),
        imdb_url: String::new(),
        raw_filename: "f.mkv".into(),
        file_path: "/f.mkv".into(),
        watched: false,
        fingerprint: FileFingerprint::default(),
        details: ExtendedDetails::default(),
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
    assert_eq!(
        (
            film.title_imdb_id(),
            film.series_imdb_id(),
            film.episode_numbers()
        ),
        ("tt0000005", "", None)
    );
    assert!(!film.set_episode_imdb_id("tt0000009"));
    assert!(!film.set_imdb_listed_unix_secs(800));
    assert_eq!(film.imdb_listed_unix_secs(), 0);
    assert!(film.set_imdb_rated_unix_secs(900));
}

#[test]
fn a_movie_keeps_the_series_tmdb_puts_it_in_and_when_tmdb_was_asked() {
    let mut film = AxonCatalogRecord::Movie {
        title: "Pines of the North: Dawn's Hill".into(),
        year: "2006".into(),
        imdb_id: "tt9000010102".into(),
        imdb_url: String::new(),
        raw_filename: "p2.mkv".into(),
        file_path: "/p2.mkv".into(),
        watched: false,
        fingerprint: FileFingerprint::default(),
        details: ExtendedDetails::default(),
        manual_match: false,
        last_lookup_unix_secs: 0,
        shelf_genre: String::new(),
        tmdb_id: " 58 ".into(),
        omdb_pending: false,
        imdb_rated_unix_secs: 0,
        collection: String::new(),
        collection_tmdb_id: String::new(),
        collection_checked_unix_secs: 0,
        scores_checked_unix_secs: 0,
        added_unix_secs: 0,
    };
    assert_eq!(film.movie_tmdb_id(), Some(58));
    assert_eq!(
        (
            film.collection_tmdb_id(),
            film.collection_checked_unix_secs()
        ),
        ("", 0)
    );
    // TMDB's answer: the series, then the same series asked again later (only the stamp
    // changes), then no series at all.
    let name = "Pines of the North Collection";
    assert_eq!(film.set_collection("295", name, 100), (true, true));
    assert_eq!(
        (
            film.collection_tmdb_id(),
            film.collection_checked_unix_secs()
        ),
        ("295", 100)
    );
    assert_eq!(film.set_collection("295", name, 100), (false, false));
    assert_eq!(film.set_collection("295", name, 200), (false, true));
    assert_eq!(film.set_collection("", "", 300), (true, true));
    assert_eq!(film.collection_tmdb_id(), "");
    // An episode has neither a TMDB movie ID nor a series of movies.
    let mut record = episode("tt0000001", "tt0000002");
    assert_eq!(record.movie_tmdb_id(), None);
    assert_eq!(record.set_collection("295", name, 100), (false, false));
    assert_eq!(record.collection_tmdb_id(), "");
}

#[test]
fn what_a_series_is_about_and_its_rating_are_kept_and_a_scan_leaves_them_unless_it_has_them() {
    let mut record = episode("tt0000001", "tt0000002");
    assert_eq!(record.series_plot(), "");
    assert_eq!(record.series_imdb_rating(), "");
    // A scan that learned the series' plot and rating gives them to the episode.
    assert!(record.apply_series_info("Show", "2019", "", "A chemistry teacher...", "9.5"));
    assert_eq!(record.series_plot(), "A chemistry teacher...");
    assert_eq!(record.series_imdb_rating(), "9.5");
    // One that had neither, or the same, changes nothing.
    assert!(!record.apply_series_info("Show", "2019", "", "", ""));
    assert!(!record.apply_series_info("Show", "2019", "", "A chemistry teacher...", "9.5"));
    assert_eq!(
        (record.series_plot(), record.series_imdb_rating()),
        ("A chemistry teacher...", "9.5")
    );
    // A new rating alone is taken.
    assert!(record.apply_series_info("Show", "2019", "", "", "9.4"));
    assert_eq!(record.series_imdb_rating(), "9.4");
    // Ones asked for on the series' page.
    assert!(record.set_series_plot("A high school chemistry teacher..."));
    assert!(!record.set_series_plot("A high school chemistry teacher..."));
    assert_eq!(record.series_plot(), "A high school chemistry teacher...");
    assert!(record.set_series_imdb_rating("9.5"));
    assert!(!record.set_series_imdb_rating("9.5"));
    assert_eq!(record.series_imdb_rating(), "9.5");
    // The first episode of a series that has them gives them for the series.
    let other = episode("tt0000001", "tt0000003");
    assert_eq!(series_imdb_rating_of([&other, &record]), "9.5");
    assert_eq!(
        series_plot_of([&other, &record]),
        "A high school chemistry teacher..."
    );
    assert_eq!(series_imdb_rating_of([&other]), "");
    // A movie has no series.
    let mut movie = AxonCatalogRecord::Movie {
        title: "Heat".into(),
        year: "1995".into(),
        imdb_id: String::new(),
        imdb_url: String::new(),
        raw_filename: "Heat.1995.mkv".into(),
        file_path: "/films/Heat.1995.mkv".into(),
        watched: false,
        fingerprint: FileFingerprint::default(),
        details: ExtendedDetails::default(),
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
    assert!(!movie.set_series_plot("A heist..."));
    assert!(!movie.set_series_imdb_rating("8.3"));
    assert_eq!((movie.series_plot(), movie.series_imdb_rating()), ("", ""));
    // Written only when known.
    let text = axon_store::document_text(&record).unwrap();
    assert!(text.contains("series_plot") && text.contains("series_imdb_rating"));
    let text = axon_store::document_text(&episode("tt1", "tt2")).unwrap();
    assert!(!text.contains("series_plot") && !text.contains("series_imdb_rating"));
}

#[test]
fn filling_an_episode_link_keeps_its_score_but_never_borrows_the_series_score() {
    for (field, page, kept) in [
        ("", "", true),
        ("  ", "", true),
        (" N/A ", "n/a", true),
        (" TT1000002 ", "", true),
        ("tt1000002 ", "https://www.imdb.com/title/tt1000002/", true),
        ("", "https://m.imdb.com/title/tt1000002/?ref_=other", true),
        ("tt1000001", "", false),
        ("", "https://www.imdb.com/title/tt1000001/", false),
    ] {
        let mut row = episode("tt1000001", "");
        if let AxonCatalogRecord::TvSeriesEpisode {
            episode_imdb_id,
            episode_imdb_url,
            ..
        } = &mut row
        {
            *episode_imdb_id = field.into();
            *episode_imdb_url = page.into();
        }
        row.set_title_imdb_rating("7.4");
        row.set_series_imdb_rating("8.2");
        row.set_imdb_rated_unix_secs(90);
        assert!(row.set_episode_imdb_id("tt1000002"), "{field:?} {page:?}");
        assert_eq!(row.title_imdb_id(), "tt1000002");
        assert_eq!(row.details().imdb_rating, if kept { "7.4" } else { "" });
        assert_eq!(row.series_imdb_rating(), "8.2");
        assert_eq!(row.imdb_rated_unix_secs(), 0);
        assert!(!row.set_episode_imdb_id("tt1000002"));
    }
}

#[test]
fn a_conflicting_episode_field_or_page_cannot_be_replaced_or_lose_its_score() {
    for (field, page) in [
        (" TT1000003 ", ""),
        ("tt1000003 ", "https://www.imdb.com/title/tt1000003/"),
        ("N/A", "https://m.imdb.com/title/tt1000003/?ref_=tt1000002"),
        (" TT1000002 ", "https://www.imdb.com/title/tt1000003/"),
        (" TT1000003 ", "https://www.imdb.com/title/tt1000002/"),
        ("", "https://example.org/title/tt1000002/"),
    ] {
        let mut row = episode("tt1000001", "");
        if let AxonCatalogRecord::TvSeriesEpisode {
            episode_imdb_id,
            episode_imdb_url,
            ..
        } = &mut row
        {
            *episode_imdb_id = field.into();
            *episode_imdb_url = page.into();
        }
        row.set_title_imdb_rating("7.4");
        row.set_imdb_rated_unix_secs(90);
        let before = row.clone();
        assert!(!row.set_episode_imdb_id("tt1000002"), "{field:?} {page:?}");
        assert_eq!(row, before);
    }
}

#[test]
fn padded_series_ids_cannot_supply_an_episode_rating_or_link() {
    let mut record = episode(" tt1000001 ", "tt1000001");
    assert_eq!(record.title_imdb_id(), "");
    assert_eq!(record.episode_imdb_url_effective(), "");
    assert!(!record.set_episode_imdb_id("tt1000001"));
    assert!(record.set_episode_imdb_id("tt1000002"));
    assert_eq!(record.title_imdb_id(), "tt1000002");
    let duplicate = episode("tt1000001", " tt1000001 ");
    assert_eq!(duplicate.title_imdb_id(), "");
    assert_eq!(duplicate.episode_imdb_url_effective(), "");
}

#[test]
fn invalid_native_ids_do_not_match_link_or_group_unrelated_shows() {
    let mut record = episode("", "");
    for bad in ["0", "00", "bad", "+4", "  ", "18446744073709551616"] {
        if let AxonCatalogRecord::TvSeriesEpisode {
            series_tvdb_id,
            series_tmdb_id,
            episode_tmdb_id,
            episode_tvdb_id,
            ..
        } = &mut record
        {
            for field in [
                series_tvdb_id,
                series_tmdb_id,
                episode_tmdb_id,
                episode_tvdb_id,
            ] {
                *field = bad.into();
            }
        }
        assert!(!record.has_match());
        assert!(record.series_group_key().unwrap().starts_with("name:"));
        assert!(record.primary_link().0.is_empty());
        assert!(series_info_link([&record]).0.is_empty());
    }
    assert_eq!(native_id(" 0045 "), Some(45));
}

#[test]
fn series_and_poster_replies_keep_newer_fields_across_catalogue_windows() {
    let mut catalog = AxonDirectoryCatalog::default();
    let count = parallel::ROW_BATCH + 5;
    let mut selected = std::collections::BTreeSet::new();
    let mut expected = Vec::new();
    for i in 0..count {
        let key = format!("Video {i:05}");
        let mut row = episode(if i % 4 == 0 { "tt1000002" } else { "" }, "");
        if let AxonCatalogRecord::TvSeriesEpisode {
            series_tvdb_id,
            series_imdb_id,
            ..
        } = &mut row
            && i % 4 != 0
        {
            *series_tvdb_id = "71".into();
            if i == count - 2 {
                *series_imdb_id = "tt1000001".into();
            }
        }
        let protected = i % 3 == 0;
        if protected {
            row.set_series_plot("Newer description");
            row.set_series_imdb_rating("8.7");
            row.set_poster_url("new.jpg".into());
        } else {
            row.set_poster_url(" old.jpg ".into());
            if i % 4 != 0 {
                selected.insert(key.clone());
                expected.push(key.clone());
            }
        }
        catalog.entries.insert(key, row);
    }
    catalog.reindex_series();
    let found = crate::Core::lookup::SeriesFound {
        plot: "A new show".into(),
        imdb_rating: "7.9".into(),
    };
    assert_eq!(
        crate::Core::metadata::fill_series_gaps(&mut catalog, "id:tt1000001", &found),
        (expected, true)
    );
    let update = catalog.apply_poster_url("tt1000001", "old.jpg", "fixed.jpg", false);
    assert_eq!(update.keys, selected);
    assert_eq!(
        update.old_posters,
        std::collections::BTreeSet::from([(PosterKind::Show, "old.jpg".to_string())])
    );
    assert_eq!(
        crate::Core::metadata::fill_series_gaps(&mut catalog, "id:tt1000001", &found),
        (Vec::new(), false)
    );
    for (i, (_, row)) in catalog.entries.iter().enumerate() {
        if i % 3 == 0 {
            assert_eq!(
                (
                    row.series_plot(),
                    row.series_imdb_rating(),
                    row.poster_url()
                ),
                ("Newer description", "8.7", "new.jpg")
            );
        } else if i % 4 != 0 {
            assert_eq!(
                (
                    row.series_plot(),
                    row.series_imdb_rating(),
                    row.poster_url()
                ),
                ("A new show", "7.9", "fixed.jpg")
            );
        } else {
            assert_eq!(row.poster_url(), " old.jpg ");
            assert_ne!(row.series_plot(), "A new show");
        }
    }
}

#[test]
fn poster_replacement_follows_unambiguous_series_links_and_respects_newer_urls() {
    let mut catalog = AxonDirectoryCatalog::default();
    for (key, imdb, url) in [
        ("bridge", "tt1000001", "  "),
        ("origin", "", "gone"),
        ("fresh", "", "newer"),
    ] {
        let mut item = episode(imdb, "");
        if let AxonCatalogRecord::TvSeriesEpisode { series_tvdb_id, .. } = &mut item {
            *series_tvdb_id = if key == "bridge" { " 0042 " } else { "42" }.into();
        }
        item.set_poster_url(url.into());
        catalog.entries.insert(key.into(), item);
    }
    let mut other = episode("tt1000002", "");
    other.set_poster_url("gone".into());
    catalog.entries.insert("other".into(), other);
    catalog.reindex_series();
    let edit = catalog.apply_poster_url("tt1000001", "gone", "fixed", false);
    assert_eq!(
        edit.keys,
        std::collections::BTreeSet::from(["origin".into()])
    );
    assert_eq!(
        edit.old_posters,
        std::collections::BTreeSet::from([(PosterKind::Show, "gone".into())])
    );
    assert!(!edit.identity_changed);
    assert_eq!(catalog.entries["origin"].poster_url(), "fixed");
    assert_eq!(catalog.entries["fresh"].poster_url(), "newer");
    assert_eq!(catalog.entries["other"].poster_url(), "gone");
    assert_eq!(catalog.entries["bridge"].poster_url(), "  ");
    let fill = catalog.apply_poster_url("tt1000001", "", "fixed", true);
    assert_eq!(
        fill.keys,
        std::collections::BTreeSet::from(["bridge".into()])
    );
    assert!(fill.old_posters.is_empty());
    assert_eq!(catalog.entries["bridge"].poster_url(), "fixed");
    assert!(
        catalog
            .apply_poster_url("tt1000001", "gone", "late", false)
            .keys
            .is_empty()
    );

    let dir = std::env::temp_dir().join(format!(
        "kinochest-poster-reload-{}-{}",
        std::process::id(),
        crate::Core::unix_now()
    ));
    std::fs::create_dir(&dir).unwrap();
    let path = dir.join(catalogue::CATALOGUE_FOLDER);
    catalog.library_root = dir.to_str().unwrap().to_owned();
    for (key, record) in &mut catalog.entries {
        record.set_raw_filename(key.clone());
        record.set_file_path(dir.join(key).display().to_string());
    }
    catalogue::Catalogue::open(&path)
        .unwrap()
        .save(&catalogue::CatalogUpdate::full(catalog))
        .unwrap();
    let mut catalog = catalogue::Catalogue::open(&path)
        .unwrap()
        .load(&dir)
        .unwrap()
        .catalog;
    std::fs::remove_dir_all(&dir).unwrap();
    assert_eq!(catalog.entries["origin"].poster_url(), "fixed");
    assert_eq!(catalog.entries["other"].poster_url(), "gone");
    assert_eq!(catalog.entries["fresh"].poster_url(), "newer");
    assert_eq!(
        catalog
            .series_links
            .key(&catalog.entries["origin"])
            .as_deref(),
        Some("id:tt1000001")
    );
    if let AxonCatalogRecord::TvSeriesEpisode { series_tvdb_id, .. } =
        catalog.entries.get_mut("other").unwrap()
    {
        *series_tvdb_id = "42".into();
    }
    catalog.reindex_series();
    assert!(
        catalog
            .apply_poster_url("tt1000002", "fixed", "wrong", false)
            .keys
            .is_empty()
    );
    assert_eq!(catalog.entries["origin"].poster_url(), "fixed");
}

fn linked_episode(imdb: &str, tvdb: &str, tmdb: &str) -> AxonCatalogRecord {
    let mut record = episode(imdb, "");
    if let AxonCatalogRecord::TvSeriesEpisode {
        series_tvdb_id,
        series_tmdb_id,
        ..
    } = &mut record
    {
        *series_tvdb_id = tvdb.into();
        *series_tmdb_id = tmdb.into();
    }
    record
}

#[test]
fn a_provider_conflict_in_the_last_window_breaks_the_whole_alias_chain() {
    crate::Core::resources::worker_limit();
    let mut catalog = AxonDirectoryCatalog::default();
    for i in 0..=parallel::ROW_BATCH {
        let row = match i % 3 {
            0 => linked_episode("tt1000001", "42", ""),
            1 => linked_episode("", "0042", "8"),
            _ => linked_episode("", "", "8"),
        };
        catalog.entries.insert(format!("{i:06}"), row);
    }
    catalog.reindex_series();
    assert_eq!(catalog.series_links.resolve("tmdb:8"), "id:tt1000001");
    let hidden = BTreeMap::from([("late".into(), linked_episode("tt1000002", "", "8"))]);
    catalog.reindex_series_with_hidden(&hidden);
    assert_eq!(catalog.series_links.resolve("tmdb:8"), "tmdb:8");
    assert_eq!(catalog.series_links.resolve("tvdb:42"), "tvdb:42");
}

#[test]
fn a_placeholder_cannot_hide_two_valid_series_ids_or_a_conflicting_bridge() {
    let mut catalog = AxonDirectoryCatalog::default();
    catalog
        .entries
        .insert("a".into(), linked_episode("tt1000001", "42", "0"));
    catalog
        .entries
        .insert("b".into(), linked_episode("N/A", "0042", "8"));
    catalog
        .entries
        .insert("c".into(), linked_episode("", "", "8"));
    catalog.entries.get_mut("a").unwrap().set_watched(true);
    catalog.reindex_series();
    assert_eq!(shelf::series_episodes(&catalog, "id:tt1000001").len(), 3);
    assert_eq!(shelf::partly_watched_count(&catalog), 1);
    assert_eq!(catalog.series_links.resolve("id:N/A"), "id:N/A");
    assert_eq!(catalog.series_links.resolve("tmdb:0"), "tmdb:0");

    // An extra with a malformed TVDb ID still discloses that the same
    // TMDB number is associated with a second IMDb show.
    let hidden = BTreeMap::from([("extra".into(), linked_episode("tt1000002", "bad", "8"))]);
    catalog.reindex_series_with_hidden(&hidden);
    assert_eq!(
        shelf::totals::compute_library_stats(&catalog).series_count,
        3
    );
    assert_eq!(shelf::partly_watched_count(&catalog), 0);
    assert_eq!(catalog.series_links.resolve("tmdb:8"), "tmdb:8");
}

#[test]
fn a_conflicting_tvdb_page_falls_back_to_the_agreed_series_page_in_either_order() {
    let a = linked_episode("tt1000001", "42", "12");
    let b = linked_episode("tt1000001", "43", "12");
    let imdb = "https://www.imdb.com/title/tt1000001/".to_owned();
    for episodes in [[&a, &b], [&b, &a]] {
        assert_eq!(series_info_link(episodes), (imdb.clone(), "Series Info"));
        assert_eq!(series_open_link(episodes), (imdb.clone(), "Open on IMDb"));
    }
    assert_eq!(series_info_link([&a, &b, &a]).0, imdb);
    let padded = linked_episode("tt1000001", " 0042 ", "12");
    assert_eq!(
        series_open_link([&a, &padded]),
        (crate::Core::tvdb::series_url(42), "Open on TVDb")
    );
    let c = linked_episode("tt1000002", "43", "12");
    assert_eq!(
        series_open_link([&a, &c]),
        (tmdb::show_url(12), "Open on TMDB")
    );
    let d = linked_episode("tt1000002", "43", "13");
    assert!(series_info_link([&a, &d]).0.is_empty());
}

fn local_or_approved(
    id: &str,
    years: &str,
    path: &str,
    name: &str,
    number: u32,
) -> AxonCatalogRecord {
    let episode_id = if id.is_empty() {
        String::new()
    } else {
        format!("tt991{number:04}")
    };
    let mut row = episode(id, &episode_id);
    if let AxonCatalogRecord::TvSeriesEpisode {
        manual_match,
        year_display,
        show_name,
        episode_number,
        file_path,
        raw_filename,
        ..
    } = &mut row
    {
        *manual_match = !id.is_empty();
        *show_name = name.into();
        *year_display = years.into();
        *episode_number = number;
        *file_path = path.into();
        *raw_filename = Path::new(path)
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .into();
    }
    row
}

#[test]
fn automatic_matches_keep_new_seasons_visible_without_assigning_metadata() {
    for path in [
        "Harbour/Harbour.S02E01.mkv",
        "Harbour/S02E01.mkv",
        "Harbour/Season 2/S02E01.mkv",
    ] {
        let mut catalog = AxonDirectoryCatalog {
            library_root: "/tv".into(),
            ..Default::default()
        };
        let mut known = local_or_approved(
            "tt1000001",
            "2019 - 2023",
            "/tv/Harbour/Harbour.S01E01.mkv",
            "Harbour",
            1,
        );
        known.set_manual_match(false);
        known.set_watched(true);
        known.set_series_imdb_rating("8.4");
        let mut local = local_or_approved("", "Unknown", &format!("/tv/{path}"), "Harbour", 1);
        if let AxonCatalogRecord::TvSeriesEpisode { season_number, .. } = &mut local {
            *season_number = Some(2);
        }
        catalog
            .entries
            .insert("Harbour/Harbour.S01E01.mkv".into(), known);
        catalog.entries.insert(path.into(), local.clone());
        catalog.reindex_series();
        let stats = shelf::totals::compute_library_stats(&catalog);
        assert_eq!(
            (stats.series_count, stats.unmatched_count),
            (1, 1),
            "{path}"
        );
        assert_eq!(shelf::partly_watched_count(&catalog), 1);
        assert_eq!(
            shelf::next_episode(&catalog, "id:tt1000001").map(String::as_str),
            Some(path)
        );
        assert_eq!(
            catalog.series_links.identity_key(&local),
            local.series_group_key()
        );
        catalog.apply_poster_url("tt1000001", "", "https://example.org/cover.jpg", true);
        assert_eq!(catalog.entries[path], local);
    }
}

const LOCAL_THIRD: &str = "Harbour/Harbour.S01E03.mkv";

fn check_series_refresh(sources: [(&str, &str); 2], new_year: &str, linked_after: bool) {
    let mut catalog = AxonDirectoryCatalog {
        library_root: "/tv".into(),
        ..Default::default()
    };
    for (offset, (key, year)) in sources.into_iter().enumerate() {
        let mut row = local_or_approved(
            "tt1000001",
            year,
            &format!("/tv/{key}"),
            "Harbour",
            offset as u32 + 1,
        );
        row.set_manual_match(false);
        row.set_watched(true);
        catalog.entries.insert(key.into(), row);
    }
    let local = local_or_approved("", "Unknown", &format!("/tv/{LOCAL_THIRD}"), "Harbour", 3);
    catalog.entries.insert(LOCAL_THIRD.into(), local.clone());
    catalog.reindex_series();

    let check_view = |view: &AxonDirectoryCatalog, linked: bool| {
        // Play starts a completed series over. Continue Watching excludes it.
        let play = if linked { LOCAL_THIRD } else { sources[0].0 };
        assert_eq!(
            shelf::next_episode(view, "id:tt1000001").map(String::as_str),
            Some(play)
        );
        assert_eq!(shelf::partly_watched_count(view), usize::from(linked));
        let stats = shelf::totals::compute_library_stats(view);
        assert_eq!(stats.series_count, if linked { 1 } else { 2 });
        assert_eq!(stats.unmatched_count, 1);
    };
    check_view(&catalog, !linked_after);

    let mut scan = crate::Core::scanner::ScanResult {
        seen_keys: catalog.entries.keys().cloned().collect(),
        ..Default::default()
    };
    scan.series_info.insert(
        "id:tt1000001".into(),
        omdb::SeriesInfo {
            show_name: "Harbour".into(),
            year_display: new_year.into(),
            poster_url: String::new(),
            plot: String::new(),
            imdb_rating: "8.2".into(),
        },
    );
    let summary = merge::apply_scan_result(&mut catalog, &scan);
    assert_eq!(summary.updated, 2);
    assert_eq!(catalog.entries[LOCAL_THIRD], local);

    let mut reopened = catalog.clone();
    reopened.reindex_series();
    check_view(&reopened, linked_after);
    check_view(&catalog, linked_after);
    assert_eq!(catalog.series_links, reopened.series_links);
    assert!(!merge::apply_scan_result(&mut catalog, &scan).changed());
}

#[test]
fn series_refresh_reunites_the_next_local_episode_as_soon_as_start_years_agree() {
    check_series_refresh(
        [
            ("Harbour/Harbour.S01E01.mkv", "2018"),
            ("Harbour/Harbour.S01E02.mkv", "2019"),
        ],
        "2019 - 2023",
        true,
    );
}

#[test]
fn series_refresh_withdraws_the_local_episode_when_the_year_conflicts_with_filenames() {
    check_series_refresh(
        [
            ("Harbour/Harbour.2019.S01E01.mkv", "2019"),
            ("Harbour/Harbour.2019.S01E02.mkv", "2019"),
        ],
        "2024",
        false,
    );
}

#[test]
fn a_native_series_and_episode_match_keeps_local_seasons_together() {
    for tvdb in [true, false] {
        let mut known = local_or_approved(
            "",
            "2019",
            "/tv/Harbour/Harbour.2019.S1E1.mkv",
            "Harbour",
            1,
        );
        known.set_watched(true);
        if let AxonCatalogRecord::TvSeriesEpisode {
            series_tvdb_id,
            episode_tvdb_id,
            series_tmdb_id,
            episode_tmdb_id,
            ..
        } = &mut known
        {
            let (series, child) = if tvdb {
                (series_tvdb_id, episode_tvdb_id)
            } else {
                (series_tmdb_id, episode_tmdb_id)
            };
            *series = "123".into();
            *child = "456".into();
        }
        let second = local_or_approved("", "Unknown", "/tv/Harbour/Harbour.S1E2.mkv", "Harbour", 2);
        let third = local_or_approved(
            "",
            "2019",
            "/tv/Harbour/Season 1/Harbour.2019.S1E3.mkv",
            "Harbour",
            3,
        );
        for records in [[&known, &second, &third], [&third, &second, &known]] {
            let links = SeriesLinks::build(records.into_iter(), Path::new("/tv"));
            for local in [&second, &third] {
                assert_eq!(links.key(local), known.series_group_key());
                assert_eq!(links.identity_key(local), local.series_group_key());
            }
        }
        let mut catalog = AxonDirectoryCatalog::default();
        catalog.entries.insert("first".into(), known);
        catalog.entries.insert("second".into(), second.clone());
        catalog.entries.insert("third".into(), third);
        catalog.reindex_series();
        assert_eq!(
            shelf::totals::compute_library_stats(&catalog).series_count,
            1
        );
        assert_eq!(shelf::partly_watched_count(&catalog), 1);
        let group = catalog.series_links.key(&catalog.entries["first"]).unwrap();
        assert_eq!(
            shelf::next_episode(&catalog, &group).map(String::as_str),
            Some("second")
        );
        assert_eq!(catalog.entries["second"], second);
    }
}

#[test]
fn incomplete_native_ids_and_conflicting_references_cannot_link_a_season() {
    let local = local_or_approved("", "Unknown", "/tv/Meadow/Meadow.S1E2.mkv", "Meadow", 2);
    let native = |show: &str, child: &str, alternate: &str, page: &str| {
        let mut row = local_or_approved("", "2019", "/tv/Meadow/Meadow.2019.S1E1.mkv", "Meadow", 1);
        if let AxonCatalogRecord::TvSeriesEpisode {
            series_tvdb_id,
            episode_tvdb_id,
            episode_tmdb_id,
            episode_imdb_url,
            ..
        } = &mut row
        {
            *series_tvdb_id = show.into();
            *episode_tvdb_id = child.into();
            *episode_tmdb_id = alternate.into();
            *episode_imdb_url = page.into();
        }
        row
    };
    for other in [
        native("12", "", "", ""),
        native("", "34", "", ""),
        native("12", "", "56", ""),
        native("12", "0", "", ""),
        native("12", "34", "", "https://example.invalid/title/tt0012345/"),
    ] {
        let links = SeriesLinks::build([&local, &other].into_iter(), Path::new("/tv"));
        assert_eq!(links.key(&local), local.series_group_key());
    }
    let first = native("12", "34", "", "");
    let rival = native("99", "78", "", "");
    let links = SeriesLinks::build([&first, &local, &rival].into_iter(), Path::new("/tv"));
    assert_eq!(links.key(&local), local.series_group_key());
}

#[test]
fn a_provider_display_link_never_writes_a_genre_or_metadata_to_an_unmatched_episode() {
    let mut catalog = AxonDirectoryCatalog {
        library_root: "/tv".into(),
        ..Default::default()
    };
    let local = local_or_approved("", "Unknown", "/tv/Meadow/Meadow.S1E2.mkv", "Meadow", 2);
    let mut known = local_or_approved("", "2019", "/tv/Meadow/Meadow.2019.S1E1.mkv", "Meadow", 1);
    if let AxonCatalogRecord::TvSeriesEpisode {
        series_tmdb_id,
        episode_tmdb_id,
        ..
    } = &mut known
    {
        *series_tmdb_id = "123".into();
        *episode_tmdb_id = "987".into();
    }
    known.set_shelf_genre("Mystery".into());
    catalog.entries.insert("first".into(), known.clone());
    catalog.entries.insert("second".into(), local.clone());
    let edits = merge::apply_series_shelves(&mut catalog, &BTreeMap::new(), &BTreeMap::new());
    assert!(edits.is_empty());
    assert_eq!(catalog.series_links.key(&local), known.series_group_key());
    assert_eq!(catalog.entries["second"], local);
    assert_eq!(catalog.entries["first"], known);
}

#[test]
fn automatic_grouping_requires_consistent_folder_title_positions_and_year() {
    for (folder, title, filename, years, next, next_year) in [
        ("TV", "Bay", "Bay.S1E1", "2019", "Bay.S1E2", ""),
        ("Bay", "Sea", "Bay.S1E1", "2019", "Bay.S1E2", ""),
        ("Bay", "Bay", "Sea.S1E1", "2019", "Bay.S1E2", ""),
        ("Bay", "Bay", "Bay.S1E3", "2019", "Bay.S1E2", ""),
        ("Bay", "Bay", "Bay.S1E1", "2019", "Bay.S1E3", ""),
        ("Bay", "Bay", "Bay.S1E1", "2019", "Sea.S1E2", ""),
        ("Bay", "Bay", "Bay.S1E1", "", "Bay.S1E2", ""),
        ("Bay", "Bay", "Bay.S1E1", "2019", "Bay.S1E2", "2024"),
        ("Bay (2024)", "Bay", "Bay.S1E1", "2019", "Bay.S1E2", ""),
    ] {
        let mut known = local_or_approved(
            "tt1000001",
            years,
            &format!("/tv/{folder}/{filename}.mkv"),
            title,
            1,
        );
        known.set_manual_match(false);
        let local = local_or_approved("", next_year, &format!("/tv/{folder}/{next}.mkv"), "Bay", 2);
        let links = SeriesLinks::build([&known, &local].into_iter(), Path::new("/tv"));
        assert_eq!(
            links.key(&local),
            local.series_group_key(),
            "{folder}/{filename}: {next}"
        );
    }
}

#[test]
fn a_manual_match_does_not_select_between_local_remakes() {
    let known = local_or_approved(
        "tt1000001",
        "2019",
        "/tv/Harbour/Harbour.2019.S1E1.mkv",
        "Harbour",
        1,
    );
    let remake = local_or_approved(
        "",
        "2024",
        "/tv/Harbour/Harbour.2024.S1E2.mkv",
        "Harbour",
        2,
    );
    let unknown = local_or_approved("", "Unknown", "/tv/Harbour/Harbour.S1E3.mkv", "Harbour", 3);
    let same = local_or_approved(
        "",
        "2019",
        "/tv/Harbour/Harbour.2019.S1E4.mkv",
        "Harbour",
        4,
    );
    let root = Path::new("/tv");
    let alone = SeriesLinks::build([&known, &unknown].into_iter(), root);
    assert_eq!(alone.key(&unknown), known.series_group_key());
    for rows in [
        [&known, &remake, &unknown, &same],
        [&unknown, &same, &remake, &known],
    ] {
        let links = SeriesLinks::build(rows.into_iter(), root);
        assert_eq!(links.key(&unknown), unknown.series_group_key());
        assert_eq!(links.key(&remake), remake.series_group_key());
        assert_eq!(links.key(&same), known.series_group_key());
        assert_eq!(links.identity_key(&same), same.series_group_key());
    }
}

#[test]
fn a_hidden_remake_or_an_invalid_page_prevents_automatic_grouping() {
    let mut known = local_or_approved(
        "tt1000001",
        "2019",
        "/tv/Harbour/Harbour.S1E1.mkv",
        "Harbour",
        1,
    );
    known.set_manual_match(false);
    let mut remake = local_or_approved(
        "tt1000002",
        "2024",
        "/tv/Harbour/Harbour.S1E3.mkv",
        "Harbour",
        3,
    );
    remake.set_manual_match(false);
    let local = local_or_approved("", "Unknown", "/tv/Harbour/Harbour.S1E2.mkv", "Harbour", 2);
    let mut catalog = AxonDirectoryCatalog::default();
    catalog.entries.insert("one".into(), known.clone());
    catalog.entries.insert("two".into(), local.clone());
    catalog.reindex_series_with_hidden(&BTreeMap::from([("three".into(), remake)]));
    assert_eq!(catalog.series_links.key(&local), local.series_group_key());
    let unconfirmed = local_or_approved(
        "",
        "2024",
        "/tv/Harbour/Harbour.2024.S1E3.mkv",
        "Harbour",
        3,
    );
    for rows in [
        [&known, &local, &unconfirmed],
        [&unconfirmed, &local, &known],
    ] {
        let links = SeriesLinks::build(rows.into_iter(), Path::new("/tv"));
        assert_eq!(links.key(&local), local.series_group_key());
        assert_eq!(links.key(&unconfirmed), unconfirmed.series_group_key());
    }
    if let AxonCatalogRecord::TvSeriesEpisode {
        episode_imdb_url, ..
    } = &mut known
    {
        *episode_imdb_url = "https://www.imdb.com/title/tt1000003/".into();
    }
    let links = SeriesLinks::build([&known, &local].into_iter(), Path::new("/tv"));
    assert_eq!(links.key(&local), local.series_group_key());
}

#[test]
fn partial_approval_display_does_not_authorise_other_episode_updates() {
    let mut catalog = AxonDirectoryCatalog::default();
    let mut known = local_or_approved(
        "tt1000001",
        "2019 - 2023",
        "/tv/Show/Season 1/Show.S1E1.mkv",
        "Show",
        1,
    );
    known.set_watched(true);
    let other = local_or_approved("", "Unknown", "/tv/Show/Season 2/Show.2x2.mkv", "Show", 2);
    catalog.entries.insert("a".into(), known);
    catalog.entries.insert("b".into(), other.clone());
    catalog.reindex_series();
    let stats = shelf::totals::compute_library_stats(&catalog);
    assert_eq!(
        (
            stats.series_count,
            stats.unmatched_count,
            stats.episode_count
        ),
        (1, 1, 2)
    );
    assert_eq!(shelf::partly_watched_count(&catalog), 1);
    assert_eq!(
        catalog.series_links.key(&other).as_deref(),
        Some("id:tt1000001")
    );
    assert_eq!(
        catalog.series_links.identity_key(&other),
        other.series_group_key()
    );
    let edits = catalog.apply_poster_url("tt1000001", "", "https://example.org/cover.jpg", true);
    assert!(!edits.keys.contains("b"));
    assert_eq!(catalog.entries["b"], other);
    catalog.entries.remove("a");
    catalog.reindex_series();
    assert_eq!(catalog.series_links.key(&other), other.series_group_key());
}

#[test]
fn local_sibling_uses_the_original_name_when_a_provider_changes_the_title() {
    let mut catalog = AxonDirectoryCatalog::default();
    let known = local_or_approved(
        "tt1000001",
        "2019 - 2022",
        "/tv/Show.S1E1.mkv",
        "Provider Title",
        1,
    );
    let pending = local_or_approved("", "2019", "/tv/Show.1x02.mkv", "Show", 2);
    catalog.entries.insert("a".into(), known);
    catalog.entries.insert("b".into(), pending.clone());
    catalog.reindex_series();
    assert_eq!(
        catalog.series_links.key(&pending).as_deref(),
        Some("id:tt1000001")
    );
    assert_eq!(
        catalog
            .series_links
            .display_group(&pending.series_group_key().unwrap()),
        "id:tt1000001"
    );
    catalog
        .entries
        .get_mut("a")
        .unwrap()
        .set_file_path("/tv/Show.S1E9.mkv".into());
    catalog.reindex_series();
    assert_eq!(
        catalog.series_links.key(&pending),
        pending.series_group_key()
    );
}

#[test]
fn conflicting_remakes_or_folders_cannot_bridge_unverified_episodes() {
    let mut catalog = AxonDirectoryCatalog::default();
    let known = local_or_approved("tt1000001", "2019", "/tv/Show.S1E1.mkv", "Show", 1);
    let remake = local_or_approved("tt1000002", "2024", "/tv/Show.S1E2.mkv", "Show", 2);
    let dated = local_or_approved("", "2019", "/tv/Show.1x3.mkv", "Show", 3);
    let unknown = local_or_approved("", "", "/tv/Show.1x4.mkv", "Show", 4);
    let elsewhere = local_or_approved("", "2019", "/other/Show.1x5.mkv", "Show", 5);
    let earlier = local_or_approved("", "1998", "/tv/Show.1x6.mkv", "Show", 6);
    for (k, row) in [
        ("a", &known),
        ("c", &dated),
        ("d", &unknown),
        ("e", &elsewhere),
        ("f", &earlier),
    ] {
        catalog.entries.insert(k.into(), row.clone());
    }
    let mut hidden = BTreeMap::from([("b".to_owned(), remake)]);
    catalog.reindex_series_with_hidden(&hidden);
    assert_eq!(
        catalog.series_links.key(&dated).as_deref(),
        Some("id:tt1000001")
    );
    for local in [&unknown, &elsewhere, &earlier] {
        assert_eq!(catalog.series_links.key(local), local.series_group_key());
    }
    hidden.insert(
        "g".into(),
        local_or_approved("tt1000003", "2019", "/tv/Show.S1E7.mkv", "Show", 7),
    );
    catalog.reindex_series_with_hidden(&hidden);
    assert_eq!(catalog.series_links.key(&dated), dated.series_group_key());
}

#[test]
fn only_a_matching_show_folder_can_supply_the_missing_start_year() {
    for (folder, joins) in [
        ("Show (2019)", true),
        ("Show (2024)", false),
        ("Collection (2024)", true),
    ] {
        let known = local_or_approved(
            "tt1000001",
            "2019 - 2022",
            &format!("/tv/{folder}/Show.S1E1.mkv"),
            "Show",
            1,
        );
        let mut catalog = AxonDirectoryCatalog::default();
        catalog.entries.insert("1".into(), known);
        for number in 2..=4 {
            let path = format!("/tv/{folder}/Show.S1E{number}.mkv");
            let pending = local_or_approved("", "Unknown", &path, "Show", number);
            catalog.entries.insert(number.to_string(), pending);
        }
        catalog.reindex_series();
        let stats = shelf::totals::compute_library_stats(&catalog);
        assert_eq!(stats.series_count, if joins { 1 } else { 2 }, "{folder}");
        assert_eq!((stats.episode_count, stats.unmatched_count), (4, 3));
    }
}

#[test]
fn an_undated_rival_can_veto_a_translated_title_even_without_manual_approval() {
    let known = local_or_approved("tt1000001", "2019", "/tv/Show.S1E1.mkv", "Title A", 1);
    let pending = local_or_approved("", "2019", "/tv/Show.1x2.mkv", "Show", 2);
    let mut rival = local_or_approved("tt1000002", "", "/tv/Show.S1E3.mkv", "Title B", 3);
    if let AxonCatalogRecord::TvSeriesEpisode { manual_match, .. } = &mut rival {
        *manual_match = false;
    }
    for records in [[&known, &pending, &rival], [&rival, &pending, &known]] {
        let links = SeriesLinks::build(records.into_iter(), Path::new("/tv"));
        assert_eq!(links.key(&pending), pending.series_group_key());
    }
}

#[test]
fn invalid_imdb_pages_cannot_authorise_another_episode() {
    let pending = local_or_approved("", "2019", "/tv/Show.1x2.mkv", "Show", 2);
    for bad_series in [true, false] {
        let mut known = local_or_approved("tt1000001", "2019", "/tv/Show.S1E1.mkv", "Show", 1);
        if let AxonCatalogRecord::TvSeriesEpisode {
            series_imdb_url,
            episode_imdb_url,
            ..
        } = &mut known
        {
            let page = if bad_series {
                series_imdb_url
            } else {
                episode_imdb_url
            };
            *page = "https://example.org/not-imdb/".into();
        }
        let links = SeriesLinks::build([&known, &pending].into_iter(), Path::new("/tv"));
        assert_eq!(links.key(&pending), pending.series_group_key());
    }
}

#[test]
fn partial_provider_ids_group_only_inside_an_unambiguous_library() {
    let make = linked_episode;
    let mut catalog = AxonDirectoryCatalog::default();
    catalog
        .entries
        .insert("a".into(), make("tt1000001", "42", ""));
    catalog.entries.insert("b".into(), make("", "42", "8"));
    catalog.entries.insert("c".into(), make("", "", "8"));
    catalog.entries.get_mut("a").unwrap().set_watched(true);
    let original = catalog.entries.clone();
    catalog.reindex_series();
    assert_eq!(catalog.entries, original);
    assert_eq!(shelf::series_episodes(&catalog, "id:tt1000001").len(), 3);
    assert_eq!(shelf::partly_watched_count(&catalog), 1);
    assert_eq!(
        shelf::totals::compute_library_stats(&catalog).series_count,
        1
    );
    shelf::choose_shelf(&mut catalog, shelf::CoverTarget::Movie("c"), "Drama");
    assert!(catalog.entries.values().all(|e| e.shelf_genre() == "Drama"));
    assert!(catalog.entries["c"].series_imdb_id().is_empty());
    catalog
        .entries
        .insert("d".into(), make("tt1000002", "", "8"));
    catalog.reindex_series();
    assert_eq!(shelf::series_episodes(&catalog, "id:tt1000001").len(), 1);
    assert_eq!(shelf::series_episodes(&catalog, "id:tt1000002").len(), 1);
    assert_eq!(
        shelf::totals::compute_library_stats(&catalog).series_count,
        4
    );
    catalog.entries.remove("d");
    catalog.entries.remove("b");
    catalog.reindex_series();
    assert_eq!(
        shelf::totals::compute_library_stats(&catalog).series_count,
        2
    );
    assert_eq!(
        SeriesLinks::default().key(&catalog.entries["c"]).as_deref(),
        Some("tmdb:8")
    );
}

#[test]
fn a_hidden_link_keeps_the_visible_series_together_after_rescans_and_manual_matches() {
    let episode_with = |tv: &str, tm: &str| {
        let mut record = episode("", "");
        if let AxonCatalogRecord::TvSeriesEpisode {
            series_tvdb_id,
            series_tmdb_id,
            ..
        } = &mut record
        {
            *series_tvdb_id = tv.to_owned();
            *series_tmdb_id = tm.to_owned();
        }
        record
    };
    let mut catalog = AxonDirectoryCatalog::default();
    catalog
        .entries
        .insert("one.mkv".into(), episode_with("42", ""));
    catalog
        .entries
        .insert("two.mkv".into(), episode_with("", "85"));
    let mut hidden = BTreeMap::from([("Extras/clip.mkv".into(), episode_with("42", "85"))]);
    catalog.reindex_series_with_hidden(&hidden);
    let scan = crate::Core::scanner::ScanResult {
        seen_keys: catalog.entries.keys().cloned().collect(),
        ..Default::default()
    };
    merge::apply_scan_result_with_hidden(&mut catalog, &scan, &hidden);
    assert_eq!(shelf::series_episodes(&catalog, "tvdb:42").len(), 2);
    let stats = shelf::totals::compute_library_stats(&catalog);
    assert_eq!((stats.series_count, stats.episode_count), (1, 2));
    let shelves = BTreeMap::from([("tvdb:42".into(), "Mystery".into())]);
    merge::apply_series_shelves(&mut catalog, &shelves, &hidden);
    assert!(
        catalog
            .entries
            .values()
            .all(|record| record.shelf_genre() == "Mystery")
    );
    assert_eq!(hidden["Extras/clip.mkv"].shelf_genre(), "");
    hidden.insert("Extras/other.mkv".into(), episode_with("43", "85"));
    merge::apply_scan_result_with_hidden(&mut catalog, &scan, &hidden);
    assert_eq!(
        shelf::totals::compute_library_stats(&catalog).series_count,
        2
    );
    hidden.remove("Extras/other.mkv");
    catalog.reindex_series_with_hidden(&hidden);
    assert_eq!(
        shelf::totals::compute_library_stats(&catalog).series_count,
        1
    );
}

#[test]
fn placeholder_imdb_ids_cannot_link_unrelated_shows() {
    let mut shows = [episode("N/A", ""), episode("N/A", "")];
    for (record, id) in shows.iter_mut().zip(["11", "22"]) {
        if let AxonCatalogRecord::TvSeriesEpisode { series_tvdb_id, .. } = record {
            *series_tvdb_id = id.into();
        }
    }
    assert_eq!(shows[0].series_group_key().as_deref(), Some("tvdb:11"));
    assert_eq!(shows[1].series_group_key().as_deref(), Some("tvdb:22"));
}

#[test]
fn a_move_checks_file_numbers_only_within_the_same_volume() {
    let fp = FileFingerprint::from_metadata(
        71,
        std::time::UNIX_EPOCH + std::time::Duration::from_secs(24),
    )
    .with_object(Some([1, 9]));
    assert!(fp.can_move_to(fp));
    assert!(fp.can_move_to(fp.with_object(Some([2, 7]))));
    assert!(!fp.can_move_to(fp.with_object(Some([1, 7]))));
    assert!(!fp.can_move_to(fp.with_object(None)));
    assert!(!fp.can_move_to(FileFingerprint {
        size_bytes: 57,
        ..fp
    }));
}

#[test]
fn file_identity_round_trips_without_losing_integer_precision() {
    let stamp =
        FileFingerprint::from_metadata(71, std::time::UNIX_EPOCH + std::time::Duration::new(24, 3));
    for id in [[1, 2], [u64::MAX, u64::MAX - 1]] {
        let fp = stamp.with_object(Some(id));
        assert_ne!(fp, stamp);
        assert_eq!(stamp, fp.content_stamp());
        let encoded = serde_axon::to_string(&fp).unwrap();
        assert_eq!(
            serde_axon::from_str::<FileFingerprint>(&encoded).unwrap(),
            fp
        );
    }
}

#[test]
fn equal_sizes_in_the_same_second_keep_their_fractional_timestamps() {
    use std::time::{Duration, UNIX_EPOCH};
    // Windows keeps file times in steps of 100 ns.
    let first = FileFingerprint::from_metadata(50, UNIX_EPOCH + Duration::new(20, 100));
    let second = FileFingerprint::from_metadata(50, UNIX_EPOCH + Duration::new(20, 200));
    assert_ne!(first, second);
    for fingerprint in [first, second] {
        let text = serde_axon::to_string(&fingerprint).unwrap();
        assert_eq!(
            serde_axon::from_str::<FileFingerprint>(&text).unwrap(),
            fingerprint
        );
    }
}

#[test]
fn series_group_key_prefers_imdb_id() {
    assert_eq!(
        episode("tt0000001", "").series_group_key().as_deref(),
        Some("id:tt0000001")
    );
    assert_eq!(
        episode("", "").series_group_key().as_deref(),
        Some("name:4:show:4:2019:/tv")
    );
}

#[test]
fn windows_catalogue_and_export_names_follow_the_folder_rules() {
    for name in [
        "cOm¹.mkv",
        "LPT².axn2",
        "com³ .avi",
        "CLOCK$.mp4",
        "AUX.mkv",
        "a*b.mkv",
        "one|two",
        "a<b",
        "trailer?.mkv",
        "a>b",
        "film\".avi",
        "video\u{1b}.mkv",
        r"nested\path",
        "name:stream",
        "name ",
        "name.",
    ] {
        assert!(!ordinary_windows_component(name), "{name:?}");
        #[cfg(windows)]
        assert!(!valid_library_key(&format!("Series/{name}")), "{name:?}");
    }
    for name in [
        "COM10.mkv",
        "COM¹one.mkv",
        "clockwork.mkv",
        "Épisode 3.mkv",
        "A+B.axn2",
    ] {
        assert!(ordinary_windows_component(name), "{name:?}");
    }
    #[cfg(unix)]
    assert!(valid_library_key("Series/Season 1/Episode?.mkv"));
}

#[test]
fn a_resolved_windows_path_gets_its_ordinary_form_only_when_it_names_the_same_file() {
    for (path, ordinary) in [
        (
            r"\\?\D:\Films\Alien (1979)\Alien.mkv",
            r"D:\Films\Alien (1979)\Alien.mkv",
        ),
        (r"\\?\D:\", r"D:\"),
        (r"\\?\UNC\nas\Video\Alien.mkv", r"\\nas\Video\Alien.mkv"),
        (r"\\?\unc\nas\Video", r"\\nas\Video"),
    ] {
        assert_eq!(ordinary_windows_path(path).as_deref(), Some(ordinary));
        assert_eq!(ordinary_windows_path(ordinary), None);
    }
    for path in [
        r"\\?\D:\Films\Alien.",
        r"\\?\D:\Films\Alien ",
        r"\\?\D:\Films\..\Alien.mkv",
        r"\\?\D:\Films\\Alien.mkv",
        r"\\?\D:\Films\AUX.mkv",
        r"\\?\D:Alien.mkv",
        r"\\?\UNC\nas",
        r"\\?\Volume{0123}\Alien.mkv",
        r"\\.\D:\Alien.mkv",
    ] {
        assert_eq!(ordinary_windows_path(path), None, "{path}");
    }
}

#[test]
fn explorer_quotes_apply_only_to_video_searches() {
    assert_eq!(unquote_video_search(r#"  "Été.MKV" "#), "Été.MKV");
    assert!(!is_video_path_query(r#""S02E05.mkv""#));
    assert!(is_video_path_query(r#""TV\Season 1\S02E05.HEVC""#));
    for query in [r#""North Shore""#, r#""TV/Show""#, r#""""#, "AC/DC", "2x5"] {
        assert_eq!(unquote_video_search(query), query);
        assert!(!is_video_path_query(query));
    }
}

#[test]
fn pasted_video_paths_use_library_keys_and_preserve_exact_spelling() {
    let keys = ["TV/Été.MKV", "TV/été.mkv", "TV/Other.mkv"];
    for (root, path) in [
        (r"\\?\D:\Media", r#""D:\Media\TV\Été.MKV""#),
        (r"D:\Media", r"\\?\D:\Media\TV\Été.MKV"),
        (r"\\?\UNC\Server\Shows", r"\\Server\Shows\TV\Été.MKV"),
        (r"\\Server\Shows", r"\\?\UNC\Server\Shows\TV\Été.MKV"),
        (r"D:\Media", "TV/Été.MKV"),
        (r"D:\Media", r"TV\Été.MKV"),
    ] {
        assert_eq!(pasted_file(path, root, keys), Some(keys[0]), "{path}");
    }
    assert_eq!(pasted_file(r"TV\été.mkv", r"D:\Media", keys), Some(keys[1]));
    assert_eq!(pasted_file(r"TV\ÉTÉ.MKV", r"D:\Media", keys), None);
    assert_eq!(
        pasted_file(r"tv\other.MKV", r"D:\Media", keys),
        Some(keys[2])
    );
}

#[test]
fn pasted_video_paths_never_redirect_to_a_different_library_or_basename() {
    for path in [
        r"E:\Media\TV\Film.mkv",
        r"D:\Media Two\TV\Film.mkv",
        r"D:\Media\TV\..\Film.mkv",
        r"D:\Media\TV\Film.mkv\",
        r"\\?\D:\Media.\TV\Film.mkv",
        r"D:Film.mkv",
        r"Missing\Film.mkv",
        r"TV\\Film.mkv",
    ] {
        assert!(is_video_path_query(path), "{path}");
        assert_eq!(
            pasted_file(path, r"D:\Media", ["Film.mkv", "TV/Film.mkv"]),
            None,
            "{path}"
        );
    }
}

#[test]
fn library_path_stays_inside_the_library() {
    let root = Path::new("/media/videos");
    assert_eq!(
        library_path(root, "Chernobyl/Season 01/01 - 1.23.45.mkv"),
        root.join("Chernobyl")
            .join("Season 01")
            .join("01 - 1.23.45.mkv")
    );
    assert_eq!(library_path(root, "../../etc/passwd"), PathBuf::new());
    assert_eq!(library_path(root, "/abs/x.mkv"), PathBuf::new());
}

#[test]
fn new_fields_are_omitted_when_default() {
    let text = axon_store::document_text(&episode("tt1", "tt2")).unwrap();
    assert!(!text.contains("manual_match"));
    assert!(!text.contains("last_lookup_unix_secs"));
}

#[test]
fn movie_id_without_url_is_linked_and_matched() {
    let mut r = movie("Film", "2000", "", false);
    if let AxonCatalogRecord::Movie { imdb_url, .. } = &mut r {
        imdb_url.clear();
    }
    assert!(r.has_match());
    assert_eq!(r.primary_link().0, omdb::imdb_title_url("tt0000001"));
}

#[test]
fn unusable_movie_urls_do_not_hide_unmatched_files() {
    let mut r = movie("Film", "2000", "", false);
    if let AxonCatalogRecord::Movie {
        imdb_url, imdb_id, ..
    } = &mut r
    {
        *imdb_url = "N/A".into();
        imdb_id.clear();
    }
    assert!(!r.has_match());
    assert!(r.info_link().0.is_empty());
}

#[test]
fn wrong_movie_page_uses_the_verified_tmdb_fallback() {
    let mut r = movie("Film", "2000", "", false);
    if let AxonCatalogRecord::Movie {
        imdb_url, tmdb_id, ..
    } = &mut r
    {
        *imdb_url = omdb::imdb_title_url("tt1000003");
        *tmdb_id = "42".into();
    }
    assert_eq!(r.primary_link().0, tmdb::movie_url(42));
}
