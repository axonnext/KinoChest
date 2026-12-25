#[test]
fn fix_match_skips_duplicate_ids_before_the_limit() {
    let hits = (0..11)
        .map(|i| OmdbSearchHit {
            title: "Film".into(),
            year: "2000".into(),
            imdb_id: if i == 10 { "tt1000002" } else { "tt1000001" }.into(),
            media_type: "movie".into(),
        })
        .collect();
    let found = candidates_from_hits(hits);
    assert_eq!(found.len(), 2);
    assert_eq!(found[1].imdb_id, "tt1000002");
}

#[test]
fn fix_match_normalises_the_media_type_and_title() {
    let found = candidates_from_hits(vec![OmdbSearchHit {
        title: " Film ".into(),
        year: " 2001 ".into(),
        imdb_id: "tt1000001".into(),
        media_type: " MOVIE ".into(),
    }]);
    assert_eq!(found[0].media_type, "movie");
    assert_eq!(found[0].title, "Film");
    assert_eq!(found[0].year, "2001");
}

#[test]
fn placeholder_titles_do_not_become_choices() {
    let found = candidates_from_hits(vec![OmdbSearchHit {
        title: " N/A ".into(),
        year: "2001".into(),
        imdb_id: "tt1000001".into(),
        media_type: "movie".into(),
    }]);
    assert!(found.is_empty());
}

#[test]
fn lowercase_placeholders_keep_the_filename_title() {
    let title = OmdbTitleResponse {
        title: Some(" n/a ".into()),
        ..Default::default()
    };
    assert!(
        matches!(movie_record(&title,&parsed_movie(),facts(),1),AxonCatalogRecord::Movie{title,..} if title==parsed_movie().title)
    );
}

#[test]
fn zero_dates_cannot_rank_as_a_release_year() {
    assert_eq!(first_year_in("0000-00-00"), None);
    assert_eq!(first_year_in("0001"), None);
    assert_eq!(first_year_in("1999-03-31"), Some(1999));
}

#[test]
fn film_records_store_the_year_without_date_components() {
    let title = OmdbTitleResponse {
        year: Some("2002-03-01".into()),
        ..Default::default()
    };
    assert!(
        matches!(movie_record(&title,&parsed_movie(),facts(),1),AxonCatalogRecord::Movie{year,..} if year=="2002")
    );
}

#[test]
fn invalid_provider_years_keep_the_filename_year() {
    for year in ["0000", "0000–0000", "not known"] {
        let title = OmdbTitleResponse {
            year: Some(year.into()),
            ..Default::default()
        };
        assert!(
            matches!(movie_record(&title,&parsed_movie(),facts(),1),AxonCatalogRecord::Movie{year,..} if year=="1999")
        );
        let parsed = ParsedMediaFilename {
            year: Some("2010".into()),
            ..parsed_episode()
        };
        assert!(
            matches!(series_record(&title,None,&parsed,Some(1),2,facts(),1),AxonCatalogRecord::TvSeriesEpisode{year_display,..} if year_display=="2010")
        );
    }
}

#[test]
fn series_end_cannot_precede_the_premiere() {
    for range in ["2019–2010", "2019–0000", "2019–N/A", "2019-03-21"] {
        assert_eq!(format_tv_series_years(range, Some(3)), "2019");
    }
}

#[test]
fn unrelated_links_do_not_select_an_imdb_title() {
    for url in [
        "https://example.org/title/tt0133093",
        "imdb.com.example.org/title/tt0133093",
        "https://imdb.com/name/tt0133093",
        "https://imdb.com/title/bad/tt0133093",
    ] {
        assert_eq!(normalize_imdb_id(url), None, "{url}");
    }
    assert_eq!(
        normalize_imdb_id("m.imdb.com/title/tt0133093/reviews").as_deref(),
        Some("tt0133093")
    );
}

#[test]
fn unicode_words_cannot_contain_a_pasted_id() {
    for text in ["ététt0133093", "tt0133093é"] {
        assert_eq!(normalize_imdb_id(text), None);
    }
}

use super::*;
use crate::Core::test_server::serve;

fn facts() -> FileFacts {
    FileFacts {
        raw_filename: "Show.S01E02.mkv".into(),
        file_path: "/tv/Show.S01E02.mkv".into(),
        fingerprint: FileFingerprint {
            size_bytes: 10,
            modified_unix_secs: 20,
            modified_subsec_nanos: 0,
            object: None,
        },
    }
}

fn parsed_episode() -> ParsedMediaFilename {
    ParsedMediaFilename {
        title: "Show".into(),
        season: Some(1),
        episode: Some(2),
        ..ParsedMediaFilename::default()
    }
}

fn parsed_movie() -> ParsedMediaFilename {
    ParsedMediaFilename {
        title: "The Matrix".into(),
        year: Some("1999".into()),
        ..ParsedMediaFilename::default()
    }
}

#[test]
fn single_season_series_formats_as_single_year() {
    assert_eq!(format_tv_series_years("2019", Some(1)), "2019");
    assert_eq!(format_tv_series_years("2019–2019", Some(1)), "2019");
}

#[test]
fn finished_multi_season_series_formats_as_year_range() {
    assert_eq!(format_tv_series_years("2008–2013", Some(5)), "2008 - 2013");
    assert_eq!(format_tv_series_years("2011-2019", Some(8)), "2011 - 2019");
}

#[test]
fn ongoing_multi_season_series_formats_with_present() {
    assert_eq!(format_tv_series_years("2022–", Some(2)), "2022 - Present");
}

#[test]
fn unknown_season_count_follows_year_shape() {
    assert_eq!(format_tv_series_years("2008–2013", None), "2008 - 2013");
    assert_eq!(format_tv_series_years("2019", None), "2019");
    assert_eq!(format_tv_series_years("2022–", None), "2022 - Present");
    assert_eq!(format_tv_series_years("2019–2019", Some(3)), "2019");
    assert_eq!(format_tv_series_years("2019", Some(3)), "2019");
    assert_eq!(format_tv_series_years("2022– ", Some(4)), "2022 - Present");
}

#[test]
fn omdb_errors_are_classified() {
    for error in [
        "unknown upstream signal",
        "Invalid API key with private sample",
    ] {
        assert!(!classify_omdb_error(error).to_string().contains(error));
    }
    let not_found = interpret_response::<OmdbTitleResponse>(
        200,
        r#"{"Response":"False","Error":"Movie not found!"}"#,
    );
    assert!(matches!(not_found, Err(OmdbError::NotFound(_))));

    let bad_key = interpret_response::<OmdbTitleResponse>(
        401,
        r#"{"Response":"False","Error":"Invalid API key!"}"#,
    );
    assert!(matches!(bad_key, Err(OmdbError::Fatal(_))));

    let quota = interpret_response::<OmdbTitleResponse>(
        401,
        r#"{"Response":"False","Error":"Request limit reached!"}"#,
    );
    assert!(matches!(quota, Err(OmdbError::Fatal(_))));

    let outage = interpret_response::<OmdbTitleResponse>(503, "<html>Service Unavailable</html>");
    assert!(matches!(outage, Err(OmdbError::Transient(_))));

    let rejected = interpret_response::<OmdbTitleResponse>(401, "Unauthorized");
    assert!(matches!(rejected, Err(OmdbError::Fatal(_))));

    let ok = interpret_response::<OmdbTitleResponse>(
        200,
        r#"{"Title":"The Matrix","Year":"1999","imdbID":"tt0133093","Type":"movie","Response":"True"}"#,
    )
    .expect("valid title");
    assert_eq!(ok.imdb_id.as_deref(), Some("tt0133093"));
}

#[test]
fn imdb_ids_are_normalized_from_ids_and_urls() {
    assert_eq!(normalize_imdb_id("tt0133093").as_deref(), Some("tt0133093"));
    assert_eq!(
        normalize_imdb_id("  TT0133093 ").as_deref(),
        Some("tt0133093")
    );
    assert_eq!(
        normalize_imdb_id("https://www.imdb.com/title/tt12345678/?ref_=nv_sr_srsg_0").as_deref(),
        Some("tt12345678")
    );
    assert_eq!(normalize_imdb_id("0133093"), None);
    assert_eq!(normalize_imdb_id("tt0000000"), None);
    assert_eq!(normalize_imdb_id("tt01234567"), None);
    assert_eq!(
        normalize_imdb_id("tt10000000").as_deref(),
        Some("tt10000000")
    );
    assert_eq!(normalize_imdb_id("tt12"), None);
    assert_eq!(normalize_imdb_id("mutt0133093"), None);
}

#[test]
fn search_hits_drop_games() {
    let hits = vec![
        OmdbSearchHit {
            title: "The Matrix".into(),
            year: "1999".into(),
            imdb_id: "tt0133093".into(),
            media_type: "movie".into(),
        },
        OmdbSearchHit {
            title: "The Matrix: Path of Neo".into(),
            year: "2005".into(),
            imdb_id: "tt0451393".into(),
            media_type: "game".into(),
        },
    ];
    let candidates = candidates_from_hits(hits);
    assert_eq!(candidates.len(), 1);
    assert_eq!(candidates[0].imdb_id, "tt0133093");
}

#[test]
fn placeholders_keep_the_release_year_and_episode_name_from_the_file() {
    let placeholder = OmdbTitleResponse {
        year: Some(" N/A ".into()),
        title: Some("N/A".into()),
        ..OmdbTitleResponse::default()
    };
    let movie = OmdbTitleResponse {
        title: Some("The Matrix".into()),
        year: Some(" N/A ".into()),
        ..OmdbTitleResponse::default()
    };
    let record = movie_record(&movie, &parsed_movie(), facts(), 1);
    assert!(matches!(record, AxonCatalogRecord::Movie { year, .. } if year == "1999"));
    let parsed = ParsedMediaFilename {
        episode_title: Some("On the Road".into()),
        year: Some("2010".into()),
        ..parsed_episode()
    };
    let show = OmdbTitleResponse {
        title: Some("Show".into()),
        year: Some("N/A".into()),
        ..OmdbTitleResponse::default()
    };
    let record = series_record(&show, Some(&placeholder), &parsed, Some(1), 2, facts(), 1);
    assert!(matches!(record, AxonCatalogRecord::TvSeriesEpisode {
        year_display, episode_name, ..
    } if year_display == "2010" && episode_name == "On the Road"));
}

#[test]
fn missing_episode_keeps_episode_link_empty() {
    let series = OmdbTitleResponse {
        title: Some("Show".into()),
        year: Some("2019–2021".into()),
        imdb_id: Some("tt1000001".into()),
        total_seasons: Some("2".into()),
        plot: Some("Series plot".into()),
        imdb_rating: Some("7.2".into()),
        ..OmdbTitleResponse::default()
    };
    let record = series_record(&series, None, &parsed_episode(), Some(1), 2, facts(), 99);
    match record {
        AxonCatalogRecord::TvSeriesEpisode {
            episode_imdb_id,
            episode_imdb_url,
            series_imdb_url,
            year_display,
            details,
            last_lookup_unix_secs,
            series_plot,
            series_imdb_rating,
            ..
        } => {
            assert!(episode_imdb_id.is_empty());
            assert!(episode_imdb_url.is_empty());
            assert_eq!(series_imdb_url, "https://www.imdb.com/title/tt1000001/");
            assert_eq!(year_display, "2019 - 2021");
            assert_eq!(details.plot, "Series plot");
            assert_eq!(series_plot, "Series plot");
            assert_eq!(
                details.imdb_rating, "",
                "the series' rating is not the episode's"
            );
            assert_eq!(series_imdb_rating, "7.2", "it is the series'");
            assert_eq!(last_lookup_unix_secs, 99);
        }
        other => panic!("expected an episode, got {other:?}"),
    }
}

#[test]
fn episode_data_overrides_series_details() {
    let series = OmdbTitleResponse {
        title: Some("Show".into()),
        year: Some("2019".into()),
        imdb_id: Some("tt1000001".into()),
        total_seasons: Some("1".into()),
        imdb_rating: Some("8.0".into()),
        metascore: Some("90".into()),
        poster: Some("https://m.media-amazon.com/images/M/series.jpg".into()),
        plot: Some("What the show is about.".into()),
        ..OmdbTitleResponse::default()
    };
    let episode = OmdbTitleResponse {
        title: Some("The Second One".into()),
        imdb_id: Some("tt1000003".into()),
        imdb_rating: Some("9.1".into()),
        metascore: Some("65".into()),
        runtime: Some("N/A".into()),
        poster: Some("https://m.media-amazon.com/images/M/episode-still.jpg".into()),
        plot: Some("What happens in it.".into()),
        ..OmdbTitleResponse::default()
    };
    let record = series_record(
        &series,
        Some(&episode),
        &parsed_episode(),
        Some(1),
        2,
        facts(),
        5,
    );
    match record {
        AxonCatalogRecord::TvSeriesEpisode {
            episode_name,
            episode_imdb_url,
            details,
            series_plot,
            ..
        } => {
            assert_eq!(details.metacritic, "65");
            assert_eq!(episode_name, "The Second One");
            assert_eq!(episode_imdb_url, "https://www.imdb.com/title/tt1000003/");
            assert_eq!(details.imdb_rating, "9.1");
            assert_eq!(details.runtime, "");
            // The episode's own plot on its info page; the show's on the show's page.
            assert_eq!(details.plot, "What happens in it.");
            assert_eq!(series_plot, "What the show is about.");
            assert_eq!(
                details.poster_url, "https://m.media-amazon.com/images/M/series.jpg",
                "an episode carries the series poster, not its own still"
            );
        }
        other => panic!("expected an episode, got {other:?}"),
    }
}

#[test]
fn an_episode_omdb_has_no_rating_for_has_none_not_its_series() {
    // Sweetpea: the show is rated 7.2, its episodes 7.3 to 7.8, and OMDb may not have them.
    let series = OmdbTitleResponse {
        title: Some("Sweetpea".into()),
        year: Some("2024–".into()),
        imdb_id: Some("tt1000001".into()),
        total_seasons: Some("1".into()),
        imdb_rating: Some("7.2".into()),
        genre: Some("Crime, Drama, Thriller".into()),
        ..OmdbTitleResponse::default()
    };
    let mut episode = OmdbTitleResponse {
        title: Some("Episode #1.1".into()),
        imdb_id: Some("tt1000002".into()),
        imdb_rating: Some("N/A".into()),
        ..OmdbTitleResponse::default()
    };
    let rating_and_genre = |episode: &OmdbTitleResponse| {
        let record = series_record(
            &series,
            Some(episode),
            &parsed_episode(),
            Some(1),
            1,
            facts(),
            5,
        );
        let details = record.details();
        (details.imdb_rating.clone(), details.genre.clone())
    };
    // No rating of its own: none, though the show's genres still place it on its shelf.
    assert_eq!(
        rating_and_genre(&episode),
        (String::new(), "Crime, Drama, Thriller".to_string())
    );
    // Its own rating, whatever the show's.
    episode.imdb_rating = Some("7.8".into());
    assert_eq!(rating_and_genre(&episode).0, "7.8");
}

#[test]
fn movie_posters_are_kept_and_missing_ones_are_empty() {
    let movie = OmdbTitleResponse {
        title: Some("The Matrix".into()),
        year: Some("1999".into()),
        imdb_id: Some("tt0133093".into()),
        genre: Some("Action, Sci-Fi".into()),
        poster: Some("https://m.media-amazon.com/images/M/matrix.jpg".into()),
        ..OmdbTitleResponse::default()
    };
    let record = movie_record(&movie, &parsed_movie(), facts(), 1);
    assert_eq!(
        record.poster_url(),
        "https://m.media-amazon.com/images/M/matrix.jpg"
    );
    assert_eq!(record.genres(), ["Action", "Sci-Fi"]);
    let without = OmdbTitleResponse {
        poster: Some("N/A".into()),
        ..movie
    };
    assert_eq!(
        movie_record(&without, &parsed_movie(), facts(), 1).poster_url(),
        ""
    );
}

#[test]
fn unmatched_record_follows_parsed_kind() {
    let ep = unmatched_record(&parsed_episode(), facts(), 0);
    assert!(matches!(
        ep,
        AxonCatalogRecord::TvSeriesEpisode {
            season_number: Some(1),
            episode_number: 2,
            ..
        }
    ));
    let movie = unmatched_record(
        &ParsedMediaFilename {
            title: "Film".into(),
            year: Some("2001".into()),
            ..ParsedMediaFilename::default()
        },
        facts(),
        0,
    );
    assert!(matches!(movie, AxonCatalogRecord::Movie { .. }));
}

#[test]
fn an_unmatched_episode_without_a_season_keeps_none_and_its_own_title() {
    let parsed = ParsedMediaFilename {
        title: "Northern Lanterns".into(),
        year: Some("1988".into()),
        season: None,
        episode: Some(3),
        episode_title: Some("Maria".into()),
    };
    match unmatched_record(&parsed, facts(), 0) {
        AxonCatalogRecord::TvSeriesEpisode {
            show_name,
            year_display,
            episode_name,
            season_number,
            episode_number,
            ..
        } => {
            assert_eq!(show_name, "Northern Lanterns");
            assert_eq!(year_display, "1988");
            assert_eq!(episode_name, "Maria");
            assert_eq!(season_number, None);
            assert_eq!(episode_number, 3);
        }
        other => panic!("expected an episode, got {other:?}"),
    }
}

#[test]
fn missing_api_key_is_fatal_and_needs_no_network() {
    let mut client = OmdbClient::new("  ".into(), None);
    assert!(!client.has_api_key());
    let err = client
        .resolve_media_record(&parsed_episode(), facts(), 0)
        .expect_err("no key");
    assert!(matches!(err, OmdbError::Fatal(_)));
    assert!(client.search_candidates("Matrix", None).is_err());
}

#[test]
fn invalid_imdb_id_is_rejected_before_any_request() {
    let mut client = OmdbClient::new("key".into(), None);
    let err = client
        .fetch_by_imdb_id("not-an-id", &parsed_episode(), facts(), 0)
        .expect_err("invalid id");
    assert!(err.contains("not an IMDb title ID"));
}

#[test]
fn cancel_interrupts_a_request_in_flight() {
    use std::net::TcpListener;
    // A server that accepts the connection but never answers: without cancellation the
    // request would hang for the full request timeout.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    thread::spawn(move || {
        let held = listener.accept();
        thread::sleep(Duration::from_secs(5));
        drop(held);
    });
    let flag = Arc::new(AtomicBool::new(false));
    let mut client = OmdbClient::with_endpoint(
        "key".into(),
        Some(flag.clone()),
        format!("http://{addr}/"),
        true,
    );
    let canceller = {
        let flag = flag.clone();
        thread::spawn(move || {
            thread::sleep(Duration::from_millis(300));
            flag.store(true, Ordering::Relaxed);
        })
    };
    let started = Instant::now();
    let err = client
        .resolve_media_record(&parsed_episode(), facts(), 0)
        .expect_err("cancelled");
    let elapsed = started.elapsed();
    canceller.join().unwrap();
    assert_eq!(err, OmdbError::Cancelled);
    assert!(
        elapsed < Duration::from_secs(1),
        "cancel took {elapsed:?} (request timeout is {REQUEST_TIMEOUT:?})"
    );
}

/// Serves the replies in order with the same scoped server as the other provider fixtures.
fn serve_replies(bodies: Vec<&'static str>) -> (String, crate::Core::test_server::TestServer) {
    let routes = bodies
        .into_iter()
        .map(|body| ("GET", "/", 200, body.to_owned()))
        .collect();
    serve(routes)
}

#[test]
fn fix_match_distinguishes_broken_titles_from_game_only_results() {
    let (endpoint, _server) = serve_replies(vec![
        r#"{"Response":"True","Search":[{"Title":"Broken","Type":"movie","imdbID":"bad"}]}"#,
        r#"{"Response":"True","Search":[{"Title":"A Game","Type":"game","imdbID":"tt0451393"}]}"#,
        r#"{"Response":"True","Search":[{"Title":"Broken","Type":"movie","imdbID":"bad"},
                {"Title":"The Matrix","Type":"movie","imdbID":"tt0133093"}]}"#,
    ]);
    let client = OmdbClient::with_endpoint("key".into(), None, endpoint, true);
    assert!(matches!(
        client.search_candidates("Matrix", None),
        Err(OmdbError::InvalidRecord(_))
    ));
    assert!(client.search_candidates("Matrix", None).unwrap().is_empty());
    let choices = client.search_candidates("Matrix", None).unwrap();
    assert_eq!(choices.len(), 1);
    assert_eq!(choices[0].imdb_id, "tt0133093");
}

#[test]
fn pasted_ids_must_be_unambiguous_and_outside_url_parameters() {
    assert_eq!(normalize_imdb_id("tt0133093 tt1234567"), None);
    assert_eq!(
        normalize_imdb_id("https://www.imdb.com/title/bad/?from=tt1234567"),
        None
    );
    assert_eq!(
        normalize_imdb_id("https://www.imdb.com/title/tt0133093/?from=tt1234567").as_deref(),
        Some("tt0133093")
    );
    assert_eq!(
        normalize_imdb_id("TT0133093 tt0133093").as_deref(),
        Some("tt0133093")
    );
}

#[test]
fn duplicate_title_score_prefers_only_a_corroborated_page_over_a_listing() {
    let page = r#"{"Type":"episode","Title":"First Light","Season":"1","Episode":"1","seriesID":"tt1000001","imdbID":"tt1000111","imdbRating":"7.9","Response":"True"}"#;
    for sparse in [false, true] {
        for (reply, expected) in [
            (page.to_owned(), "7.9"),
            (page.replace("7.9", "N/A"), "6.1"),
            (page.replace("First Light", "Another Title"), "6.1"),
            (page.replace("tt1000001", "tt1000002"), "6.1"),
            (page.replace(r#""seriesID":"tt1000001","#, ""), "6.1"),
            (page.replace(r#""Season":"1""#, r#""Season":"2""#), "6.1"),
            (page.replace(r#""Episode":"1""#, r#""Episode":"2""#), "6.1"),
        ] {
            let listed_id = if sparse { "N/A" } else { "tt1000111" };
            let (base, seen) = serve(vec![
                ("GET", "i=tt1000111", 200, reply),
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
            let mut client =
                OmdbClient::with_endpoint("key".into(), None, format!("{base}/"), true);
            client
                .title_by_imdb_id("tt1000111", Some("episode"))
                .unwrap()
                .unwrap();
            // For a sparse list the first call has to verify the slot.
            // The second must use the same evidence from the cache.
            for _ in 0..2 {
                assert_eq!(
                    client.season_match("tt1000001", 1, "First Light").unwrap(),
                    Some(("tt1000111".into(), expected.into()))
                );
            }
            assert_eq!(seen.lock().unwrap().len(), if sparse { 3 } else { 2 });
        }
    }
}

#[test]
fn repeated_episode_ids_across_seasons_force_a_fresh_absolute_count() {
    let first =
        r#"{"Season":"1","Episodes":[{"Episode":"1","imdbID":"tt1000002"}],"Response":"True"}"#;
    let (endpoint, server) = serve_replies(vec![
        first,
        r#"{"Season":"2","Episodes":[{"Episode":"1","imdbID":"tt1000002"}],"Response":"True"}"#,
        first,
        r#"{"Season":"2","Episodes":[{"Episode":"1","imdbID":"tt1000003"}],"Response":"True"}"#,
    ]);
    let mut client = OmdbClient::with_endpoint("key".into(), None, endpoint, true);
    assert!(matches!(
        client.overall_episode("tt1000001", 2),
        Err(OmdbError::InvalidRecord(_))
    ));
    assert_eq!(
        client.overall_episode("tt1000001", 2).unwrap(),
        Some((2, 1))
    );
    assert_eq!(server.lock().unwrap().len(), 4);
}

#[test]
fn sparse_episode_details_cannot_borrow_the_previous_seasons_finale() {
    let (endpoint, _server) = serve_replies(vec![
        r#"{"Season":"1","Episodes":[{"Episode":"1","imdbID":"tt1000002"}],"Response":"True"}"#,
        r#"{"Season":"2","Episodes":[{"Episode":"1"}],"Response":"True"}"#,
        r#"{"Title":"Finale","Season":"2","Episode":"1","imdbID":"tt1000002","Response":"True"}"#,
    ]);
    let mut client = OmdbClient::with_endpoint("key".into(), None, endpoint, true);
    assert!(matches!(
        client.episode_by_number("tt1000001", None, 2),
        Err(OmdbError::InvalidRecord(_))
    ));
}

#[test]
fn duplicate_season_positions_are_rejected_even_without_imdb_ids() {
    let (endpoint, _server) = serve_replies(vec![
        r#"{"Season":"1","Episodes":[{"Episode":"1"},{"Episode":"1","imdbID":"tt1000002"}],"Response":"True"}"#,
        r#"{"Season":"1","Episodes":[{"Episode":"1"}],"Response":"True"}"#,
    ]);
    let mut client = OmdbClient::with_endpoint("key".into(), None, endpoint, true);
    assert!(matches!(
        client.season_length("tt1000001", 1),
        Err(OmdbError::InvalidRecord(_))
    ));
    assert_eq!(
        client.season_length("tt1000001", 1).unwrap(),
        Some((1, None))
    );
}

#[test]
fn fallback_titles_need_every_repeated_word() {
    let (endpoint, _server) = serve_replies(vec![
        r#"{"Title":"Moon Rising","Year":"2020","imdbID":"tt1000001","Type":"movie","Response":"True"}"#,
        NOT_FOUND,
    ]);
    let mut client = OmdbClient::with_endpoint("key".into(), None, endpoint, true);
    assert!(
        client
            .find_title("Moon Moon", None, "movie")
            .unwrap()
            .is_none()
    );
    assert!(has_every_word(Some("Moon Rising Moon"), "moon moon"));
}

#[test]
fn a_sparse_season_cannot_lend_another_episodes_id() {
    let list =
        r#"{"Season":"1","Episodes":[{"Episode":"2","imdbID":"tt1000002"}],"Response":"True"}"#;
    let (base, seen) = serve_replies(vec![
        list,
        r#"{"Season":"1","Episode":"1","imdbID":"tt1000002","Response":"True"}"#,
        list,
        r#"{"Season":"1","Episode":"1","imdbID":"tt1000003","Response":"True"}"#,
    ]);
    let mut client = OmdbClient::with_endpoint("key".into(), None, base, true);
    assert!(matches!(
        client.episode_by_number("tt1000001", None, 1),
        Err(OmdbError::InvalidRecord(_))
    ));
    let corrected = client
        .episode_by_number("tt1000001", None, 1)
        .unwrap()
        .unwrap();
    assert_eq!(corrected.imdb_id.as_deref(), Some("tt1000003"));
    assert_eq!(seen.lock().unwrap().len(), 4);
}

#[test]
fn absolute_episode_details_must_match_the_season_listing() {
    let list =
        r#"{"Season":"1","Episodes":[{"Episode":"2","imdbID":"tt1000002"}],"Response":"True"}"#;
    let (endpoint, _server) = serve_replies(vec![
        list,
        r#"{"Season":"1","Episode":"2","imdbID":"tt1000003","Response":"True"}"#,
        list,
        r#"{"Season":"1","Episode":"2","imdbID":"tt1000002","Response":"True"}"#,
    ]);
    let mut client = OmdbClient::with_endpoint("key".into(), None, endpoint, true);
    assert!(matches!(
        client.episode_by_number("tt1000001", None, 2),
        Err(OmdbError::InvalidRecord(_))
    ));
    let episode = client
        .episode_by_number("tt1000001", None, 2)
        .unwrap()
        .unwrap();
    assert_eq!(episode.imdb_id.as_deref(), Some("tt1000002"));
}

#[test]
fn an_episode_without_a_season_is_found_by_counting_through_the_seasons() {
    // "Episode 4" of a show whose first season has two episodes (OMDb's list misses one of
    // them) and whose second has three: the second season's second episode.
    let (endpoint, _server) = serve_replies(vec![
        r#"{"Title":"Show","Season":"1","totalSeasons":"2","Episodes":[{"Title":"A","Episode":"2","imdbID":"tt0000002"}],"Response":"True"}"#,
        r#"{"Title":"Show","Season":"2","totalSeasons":"2","Episodes":[{"Episode":"1"},{"Episode":"2"},{"Episode":"3"}],"Response":"True"}"#,
        r#"{"Title":"Fourth","Season":"2","Episode":"2","imdbID":"tt0000004","Response":"True"}"#,
    ]);
    let mut client = OmdbClient::with_endpoint("key".into(), None, endpoint, true);
    assert_eq!(
        client.overall_episode("tt0000001", 4).unwrap(),
        Some((2, 2))
    );
    let fourth = client
        .episode_by_number("tt0000001", None, 4)
        .unwrap()
        .expect("found");
    assert_eq!(fourth.imdb_id.as_deref(), Some("tt0000004"));
    // The season lists are asked for once: past the last season there is no such episode,
    // and no request is made.
    assert_eq!(client.overall_episode("tt0000001", 6).unwrap(), None);
    assert_eq!(
        client.overall_episode("tt0000001", 1).unwrap(),
        Some((1, 1))
    );
}

#[test]
fn imdbs_data_for_an_episode_never_carries_the_shows_rating() {
    const SERIES: &str = r#"{"Title":"Sweetpea","Year":"2024–","Type":"series","imdbID":"tt1000001","imdbRating":"7.2","Genre":"Crime, Drama, Thriller","Response":"True"}"#;
    let (endpoint, _server) = serve_replies(vec![
        SERIES,
        // Episode 1 is rated: its own rating.
        r#"{"Title":"Episode #1.1","Season":"1","Episode":"1","Type":"episode","imdbID":"tt1000002","imdbRating":"7.8","seriesID":"tt1000001","Response":"True"}"#,
        // Episode 2 is not rated yet.
        r#"{"Title":"Episode #1.2","Season":"1","Episode":"2","Type":"episode","imdbID":"tt1000003","imdbRating":"N/A","seriesID":"tt1000001","Response":"True"}"#,
        // Episode 3 is unknown.
        r#"{"Response":"False","Error":"Series or episode not found!"}"#,
        // Episode 4 is answered with the series itself.
        SERIES,
    ]);
    let mut client = OmdbClient::with_endpoint("key".into(), None, endpoint, true);
    let first = client
        .enrich_episode("tt1000001", EpisodeRef::Numbered(Some(1), 1))
        .unwrap();
    assert_eq!(first.details.imdb_rating, "7.8");
    assert_eq!(first.episode_imdb_id, "tt1000002");
    // The show's rating is the series', for its page.
    assert_eq!(first.series_imdb_rating, "7.2");
    for episode in 2..=4 {
        let enrichment = client
            .enrich_episode("tt1000001", EpisodeRef::Numbered(Some(1), episode))
            .unwrap();
        assert_eq!(
            enrichment.details.imdb_rating, "",
            "episode {episode} has no rating of its own"
        );
        assert_eq!(enrichment.series_imdb_rating, "7.2");
        assert_eq!(enrichment.series_details.genre, "Crime, Drama, Thriller");
        if episode > 2 {
            assert!(enrichment.episode_imdb_id.is_empty(), "no episode link");
            assert!(enrichment.episode_title.is_empty());
        }
    }
}

fn movie_reply(id: &str, title: &str, year: &str, genre: &str, runtime: &str) -> String {
    format!(
        r#"{{"Title":"{title}","Year":"{year}","Type":"movie","imdbID":"{id}","Genre":"{genre}","Runtime":"{runtime}","Response":"True"}}"#
    )
}

fn hits_reply(hits: &[(&str, &str, &str)]) -> String {
    let list: Vec<String> = hits
        .iter()
        .map(|(id, title, year)| {
            format!(r#"{{"Title":"{title}","Year":"{year}","imdbID":"{id}","Type":"movie"}}"#)
        })
        .collect();
    format!(
        r#"{{"Search":[{}],"totalResults":"{}","Response":"True"}}"#,
        list.join(","),
        hits.len()
    )
}

const NOT_FOUND: &str = r#"{"Response":"False","Error":"Movie not found!"}"#;

fn movie_parsed(title: &str, year: Option<&str>) -> ParsedMediaFilename {
    ParsedMediaFilename {
        title: title.into(),
        year: year.map(str::to_string),
        ..ParsedMediaFilename::default()
    }
}

fn imdb_id_of(record: &AxonCatalogRecord) -> &str {
    match record {
        AxonCatalogRecord::Movie { imdb_id, .. } => imdb_id,
        AxonCatalogRecord::TvSeriesEpisode { series_imdb_id, .. } => series_imdb_id,
    }
}

#[test]
fn a_title_compares_equal_in_every_letter_case_and_accent_spelling() {
    for title in [
        "Cutter's Way",
        "The Killer Robots! Crash and Burn",
        "Éclat de rire",
        "Die Straße",
        "Ὀδύσσεια",
    ] {
        let compared = comparable_title(title);
        for variant in crate::Core::shelf::case_variants(title) {
            assert_eq!(comparable_title(&variant), compared, "{title} as {variant}");
        }
    }
    // A composed accent and a letter followed by a combining accent are one spelling.
    assert_eq!(
        comparable_title("Éclat de rire"),
        comparable_title("E\u{301}clat de rire")
    );
    assert_ne!(
        comparable_title("Die Straße"),
        comparable_title("Die Strafe")
    );
}

#[test]
fn titles_compare_without_case_punctuation_or_a_leading_article() {
    assert_eq!(
        comparable_title("Cutter's Way"),
        comparable_title("Cutters Way")
    );
    assert_eq!(
        comparable_title("The Killer Robots! Crash and Burn"),
        "killer robots crash and burn"
    );
    assert_eq!(
        comparable_title("Marshals: A Yellowstone Story"),
        "marshals a yellowstone story"
    );
    assert_eq!(comparable_title("Fast & Furious"), "fast and furious");
    assert_eq!(comparable_title("The"), "the");
    assert_ne!(
        comparable_title("The Wicker Man (1973)"),
        comparable_title("The Wicker Man")
    );
    assert_eq!(first_year_in("2008–2013"), Some(2008));
    assert_eq!(first_year_in("N/A"), None);
    assert_eq!(
        possessive_first_word("Cutters Way").as_deref(),
        Some("Cutter's Way")
    );
    assert_eq!(possessive_first_word("The Wicker Tree"), None);
    assert_eq!(possessive_first_word("This Is It"), None);
    assert_eq!(
        split_trailing_number("Pines of the North 3"),
        Some(("Pines of the North", 3))
    );
    assert_eq!(split_trailing_number("Blade Runner 2049"), None);
    assert_eq!(sequel_number("episode iv summer sky"), Some(4));
    assert_eq!(sequel_number("5 winter sky"), Some(5));
    assert_eq!(sequel_number("a quiet morning"), None);
}

#[test]
fn rejected_movie_and_episode_details_can_be_corrected_within_a_scan() {
    let (base, seen) = serve(vec![
        (
            "GET",
            "i=tt0133093",
            200,
            movie_reply("tt0133093", "The Matrix", "2010", "Action", "136 min"),
        ),
        (
            "GET",
            "i=tt0133093",
            200,
            movie_reply("tt0133093", "The Matrix", "1999", "Action", "136 min"),
        ),
        (
            "GET",
            "i=tt0959621",
            200,
            r#"{"Response":"True","Title":"Pilot","Type":"episode",
                "imdbID":"tt0959621","seriesID":"tt1234567","imdbRating":"3.2"}"#
                .into(),
        ),
        (
            "GET",
            "i=tt0959621",
            200,
            r#"{"Response":"True","Title":"Pilot","Type":"episode",
                "imdbID":"tt0959621","seriesID":"tt0903747","imdbRating":"9.1"}"#
                .into(),
        ),
    ]);
    let mut client = OmdbClient::with_endpoint("key".into(), None, format!("{base}/"), true);
    assert!(matches!(
        client.searched_title("tt0133093", "movie", Some("1999"), "matrix"),
        Err(OmdbError::InvalidRecord(_))
    ));
    let corrected = client
        .searched_title("tt0133093", "movie", Some("1999"), "matrix")
        .unwrap();
    assert_eq!(corrected.year.as_deref(), Some("1999"));
    assert!(matches!(
        client.episode_rating_by_id("tt0959621", "tt0903747"),
        Err(OmdbError::InvalidRecord(_))
    ));
    for _ in 0..2 {
        assert_eq!(
            client
                .episode_rating_by_id("tt0959621", "tt0903747")
                .unwrap(),
            "9.1"
        );
    }
    assert_eq!(seen.lock().unwrap().len(), 4);
}

#[test]
fn a_title_lookup_that_names_another_title_gives_way_to_the_search() {
    // OMDb's title lookup answers "The Wicker Man" (1973) with a talk show of that name.
    let (base, _server) = serve(vec![
        (
            "GET",
            "t=The+Wicker+Man&type=movie&y=1973",
            200,
            movie_reply(
                "tt15450918",
                "The Wicker Man (1973)",
                "1973",
                "Talk-Show",
                "25 min",
            ),
        ),
        (
            "GET",
            "s=The+Wicker+Man&type=movie&page=1&y=1973",
            200,
            hits_reply(&[("tt0070917", "The Wicker Man", "1973")]),
        ),
        (
            "GET",
            "i=tt0070917",
            200,
            movie_reply(
                "tt0070917",
                "The Wicker Man",
                "1973",
                "Horror, Mystery",
                "88 min",
            ),
        ),
    ]);
    let mut client = OmdbClient::with_endpoint("key".into(), None, format!("{base}/"), true);
    let (record, _) = client
        .resolve_media_record(&movie_parsed("The Wicker Man", Some("1973")), facts(), 7)
        .unwrap();
    assert_eq!(imdb_id_of(&record), "tt0070917");
}

#[test]
fn a_search_finds_titles_a_year_or_punctuation_apart() {
    let (base, seen) = serve(vec![
        // OMDb has The Wicker Tree in 2011; the file says 2010.
        ("GET", "t=The+Wicker+Tree", 200, NOT_FOUND.to_string()),
        (
            "GET",
            "s=The+Wicker+Tree&type=movie&page=1&y=2010",
            200,
            NOT_FOUND.to_string(),
        ),
        (
            "GET",
            "s=The+Wicker+Tree&type=movie&page=1",
            200,
            hits_reply(&[
                ("tt1213827", "The Wicker Tree", "2011"),
                ("tt0000009", "The Wicker Tree", "1990"),
            ]),
        ),
        (
            "GET",
            "i=tt1213827",
            200,
            movie_reply("tt1213827", "The Wicker Tree", "2011", "Horror", "96 min"),
        ),
        // "!" in OMDb's title, none in the file's.
        (
            "GET",
            "t=The+Killer+Robots+Crash+And+Burn",
            200,
            NOT_FOUND.to_string(),
        ),
        (
            "GET",
            "s=The+Killer+Robots+Crash+And+Burn&type=movie&page=1&y=2016",
            200,
            hits_reply(&[("tt0000005", "The Killer Robots! Crash and Burn", "2016")]),
        ),
        (
            "GET",
            "i=tt0000005",
            200,
            movie_reply(
                "tt0000005",
                "The Killer Robots! Crash and Burn",
                "2016",
                "Comedy",
                "81 min",
            ),
        ),
        // The apostrophe release names drop.
        ("GET", "t=Cutters+Way", 200, NOT_FOUND.to_string()),
        (
            "GET",
            "s=Cutters+Way&type=movie&page=1&y=1981",
            200,
            NOT_FOUND.to_string(),
        ),
        (
            "GET",
            "s=Cutters+Way&type=movie&page=1",
            200,
            NOT_FOUND.to_string(),
        ),
        (
            "GET",
            "s=Cutter%27s+Way&type=movie&page=1&y=1981",
            200,
            hits_reply(&[("tt0082220", "Cutter's Way", "1981")]),
        ),
        (
            "GET",
            "i=tt0082220",
            200,
            movie_reply(
                "tt0082220",
                "Cutter's Way",
                "1981",
                "Crime, Drama",
                "109 min",
            ),
        ),
    ]);
    let mut client = OmdbClient::with_endpoint("key".into(), None, format!("{base}/"), true);
    for (title, year, id) in [
        ("The Wicker Tree", "2010", "tt1213827"),
        ("The Killer Robots Crash And Burn", "2016", "tt0000005"),
        ("Cutters Way", "1981", "tt0082220"),
    ] {
        let (record, _) = client
            .resolve_media_record(&movie_parsed(title, Some(year)), facts(), 7)
            .unwrap();
        assert_eq!(imdb_id_of(&record), id, "{title}");
        assert!(record.has_match());
    }
    assert!(
        seen.lock()
            .unwrap()
            .iter()
            .all(|r| r.target.contains("apikey=key")),
        "every request carries the key"
    );
}

#[test]
fn the_exact_film_year_beats_an_adjacent_direct_reply_and_an_undated_hit() {
    let (base, seen) = serve(vec![
        (
            "GET",
            "t=Ghost&type=movie",
            200,
            movie_reply("tt1000001", "Ghost", "1999", "Drama", "92 min"),
        ),
        (
            "GET",
            "s=Ghost&type=movie",
            200,
            hits_reply(&[
                ("tt1000001", "Ghost", "N/A"),
                ("tt1000002", "Ghost", "2000"),
            ]),
        ),
        (
            "GET",
            "i=tt1000002",
            200,
            movie_reply("tt1000002", "Ghost", "2000", "Drama", "91 min"),
        ),
    ]);
    let mut client = OmdbClient::with_endpoint("key".into(), None, base, true);
    let parsed = movie_parsed("Ghost", Some("2000"));
    let (record, _) = client.resolve_media_record(&parsed, facts(), 1).unwrap();
    assert_eq!(imdb_id_of(&record), "tt1000002");
    assert_eq!(seen.lock().unwrap().len(), 3);
}

#[test]
fn sequel_numbers_must_be_leading_labels() {
    for (suffix, number) in [
        ("2 winter", 2),
        ("iii the return", 3),
        ("part 04", 4),
        ("pt v", 5),
        ("chapter vi", 6),
        ("episode 7", 7),
        ("volume viii", 8),
        ("vol 9", 9),
    ] {
        assert_eq!(sequel_number(suffix), Some(number), "{suffix}");
    }
    for suffix in [
        "",
        "mile 2",
        "the ship iv",
        "before chapter 3",
        "part",
        "part iiia",
    ] {
        assert_eq!(sequel_number(suffix), None, "{suffix}");
    }
}

#[test]
fn a_number_in_the_first_films_subtitle_cannot_steal_the_second_position() {
    let (base, seen) = serve(vec![
        (
            "GET",
            "s=Harbour&type=movie",
            200,
            hits_reply(&[
                ("tt9000090101", "Harbour: At Mile 2", "2011"),
                ("tt9000090102", "Harbour: The Reach", "2013"),
            ]),
        ),
        (
            "GET",
            "i=tt9000090101",
            200,
            movie_reply(
                "tt9000090101",
                "Harbour: At Mile 2",
                "2011",
                "Drama",
                "90 min",
            ),
        ),
        (
            "GET",
            "i=tt9000090102",
            200,
            movie_reply(
                "tt9000090102",
                "Harbour: The Reach",
                "2013",
                "Drama",
                "97 min",
            ),
        ),
    ]);
    let mut client = OmdbClient::with_endpoint("key".into(), None, base, true);
    assert_eq!(
        client.numbered_title("Harbour 2").unwrap().as_deref(),
        Some("tt9000090102")
    );
    assert_eq!(
        client.numbered_title("Harbour 1").unwrap().as_deref(),
        Some("tt9000090101")
    );
    assert_eq!(seen.lock().unwrap().len(), 3);
}

#[test]
fn conflicting_sequel_labels_cannot_be_resolved_by_order_or_a_loose_reply() {
    let (base, seen) = serve(vec![
        (
            "GET",
            "t=Harbour+2",
            200,
            movie_reply(
                "tt9000090203",
                "Harbour: At Mile 2",
                "2011",
                "Drama",
                "91 min",
            ),
        ),
        ("GET", "s=Harbour+2", 200, NOT_FOUND.into()),
        (
            "GET",
            "s=Harbour&type=movie",
            200,
            hits_reply(&[
                ("tt9000090201", "Harbour: Part 2", "2000"),
                ("tt9000090202", "Harbour II", "2010"),
            ]),
        ),
        (
            "GET",
            "i=tt9000090201",
            200,
            movie_reply("tt9000090201", "Harbour: Part 2", "2000", "Drama", "90 min"),
        ),
        (
            "GET",
            "i=tt9000090202",
            200,
            movie_reply("tt9000090202", "Harbour II", "2010", "Drama", "92 min"),
        ),
    ]);
    let mut client = OmdbClient::with_endpoint("key".into(), None, base, true);
    let (record, _) = client
        .resolve_media_record(&movie_parsed("Harbour 2", None), facts(), 1)
        .unwrap();
    assert!(!record.has_match());
    assert_eq!(seen.lock().unwrap().len(), 5);
}

#[test]
fn a_dated_numbered_filename_requires_a_feature_with_the_right_label() {
    for (title, genre, runtime, matched) in [
        ("Harbour: Episode II - Dawn", "Drama", "92 min", true),
        ("Harbour: At Mile 2", "Drama", "92 min", false),
        ("Harbour: Episode II - Dawn", "Drama", "N/A", false),
        (
            "Harbour: Episode II - Dawn",
            "Drama, SHORT",
            "92 min",
            false,
        ),
    ] {
        let (base, seen) = serve(vec![
            (
                "GET",
                "t=Harbour+2",
                200,
                movie_reply("tt9000090401", title, "2011", genre, runtime),
            ),
            ("GET", "s=Harbour+2", 200, NOT_FOUND.into()),
            ("GET", "s=Harbour+2", 200, NOT_FOUND.into()),
        ]);
        let mut client = OmdbClient::with_endpoint("key".into(), None, base, true);
        let parsed = movie_parsed("Harbour 2", Some("2011"));
        let (record, _) = client.resolve_media_record(&parsed, facts(), 5).unwrap();
        assert_eq!(record.has_match(), matched, "{title}, {genre}, {runtime}");
        assert_eq!(seen.lock().unwrap().len(), 3);
    }
}

#[test]
fn a_conflicting_search_detail_is_retried_before_caching_the_series() {
    let hit = hits_reply(&[("tt9000090301", "Harbour: Part III", "2014")]);
    let (base, seen) = serve(vec![
        ("GET", "s=Harbour&type=movie", 200, hit.clone()),
        (
            "GET",
            "i=tt9000090301",
            200,
            movie_reply(
                "tt9000090301",
                "Different Series III",
                "2014",
                "Drama",
                "92 min",
            ),
        ),
        ("GET", "s=Harbour&type=movie", 200, hit.clone()),
        (
            "GET",
            "i=tt9000090301",
            200,
            movie_reply(
                "tt9000090301",
                "Harbour: Part II",
                "2014",
                "Drama",
                "92 min",
            ),
        ),
        ("GET", "s=Harbour&type=movie", 200, hit),
        (
            "GET",
            "i=tt9000090301",
            200,
            movie_reply(
                "tt9000090301",
                "Harbour - Part III",
                "2014",
                "Drama",
                "93 min",
            ),
        ),
    ]);
    let mut client = OmdbClient::with_endpoint("key".into(), None, base, true);
    for _ in 0..2 {
        assert!(matches!(
            client.numbered_title("Harbour 3"),
            Err(OmdbError::InvalidRecord(_))
        ));
    }
    assert_eq!(
        client.numbered_title("Harbour 3").unwrap().as_deref(),
        Some("tt9000090301")
    );
    assert_eq!(seen.lock().unwrap().len(), 6);
}

#[test]
fn full_release_details_restore_a_franchise_films_missing_search_year() {
    let (base, seen) = serve(vec![
        (
            "GET",
            "s=Saga&type=movie",
            200,
            hits_reply(&[
                ("tt1000002", "Saga Again", "2001"),
                ("tt1000001", "Saga Origins", "N/A"),
            ]),
        ),
        (
            "GET",
            "i=tt1000002",
            200,
            movie_reply("tt1000002", "Saga Again", "2001", "Drama", "91 min"),
        ),
        (
            "GET",
            "i=tt1000001",
            200,
            movie_reply("tt1000001", "Saga Origins", "2000", "Drama", "90 min"),
        ),
    ]);
    let mut client = OmdbClient::with_endpoint("key".into(), None, base, true);
    assert_eq!(
        client.numbered_title("Saga 1").unwrap().as_deref(),
        Some("tt1000001")
    );
    assert_eq!(
        client.numbered_title("Saga 2").unwrap().as_deref(),
        Some("tt1000002")
    );
    assert_eq!(seen.lock().unwrap().len(), 3);
}

#[test]
fn same_year_franchise_films_use_release_dates_instead_of_their_subtitles() {
    let movie = |id: &str, title: &str, released: &str| {
        movie_reply(id, title, "2000", "Drama", "91 min").replace(
            r#""Response""#,
            &format!(r#""Released":"{released}","Response""#),
        )
    };
    let (base, seen) = serve(vec![
        (
            "GET",
            "s=Saga&type=movie",
            200,
            hits_reply(&[
                ("tt1000002", "Saga Again", "2000"),
                ("tt1000001", "Saga Origins", "2000"),
            ]),
        ),
        (
            "GET",
            "i=tt1000002",
            200,
            movie("tt1000002", "Saga Again", "12 Nov 2000"),
        ),
        (
            "GET",
            "i=tt1000001",
            200,
            movie("tt1000001", "Saga Origins", "02 Mar 2000"),
        ),
    ]);
    let mut client = OmdbClient::with_endpoint("key".into(), None, base, true);
    assert_eq!(
        client.numbered_title("Saga 1").unwrap().as_deref(),
        Some("tt1000001")
    );
    assert_eq!(
        client.numbered_title("Saga 2").unwrap().as_deref(),
        Some("tt1000002")
    );
    assert_eq!(seen.lock().unwrap().len(), 3);
}

#[test]
fn a_numbered_sequel_cannot_be_promoted_when_an_earlier_film_is_missing() {
    let (base, seen) = serve(vec![
        (
            "GET",
            "s=Saga&type=movie",
            200,
            hits_reply(&[
                ("tt1000001", "Saga", "2000"),
                ("tt1000003", "Saga Part III", "2005"),
            ]),
        ),
        (
            "GET",
            "i=tt1000001",
            200,
            movie_reply("tt1000001", "Saga", "2000", "Drama", "103 min"),
        ),
        (
            "GET",
            "i=tt1000003",
            200,
            movie_reply("tt1000003", "Saga Part III", "2005", "Drama", "97 min"),
        ),
    ]);
    let mut client = OmdbClient::with_endpoint("key".into(), None, base, true);
    assert_eq!(client.numbered_title("Saga 2").unwrap(), None);
    assert_eq!(
        client.numbered_title("Saga 3").unwrap().as_deref(),
        Some("tt1000003")
    );
    assert_eq!(seen.lock().unwrap().len(), 3);
}

#[test]
fn an_unknown_runtime_cannot_shift_franchise_positions() {
    let (base, seen) = serve(vec![
        (
            "GET",
            "s=Saga&type=movie",
            200,
            hits_reply(&[
                ("tt1000001", "Saga Origins", "2000"),
                ("tt1000002", "Saga II", "2001"),
            ]),
        ),
        (
            "GET",
            "i=tt1000001",
            200,
            movie_reply("tt1000001", "Saga Origins", "2000", "Drama", "N/A"),
        ),
        (
            "GET",
            "i=tt1000002",
            200,
            movie_reply("tt1000002", "Saga II", "2001", "Drama", "91 min"),
        ),
    ]);
    let mut client = OmdbClient::with_endpoint("key".into(), None, base, true);
    assert_eq!(client.numbered_title("Saga 1").unwrap(), None);
    assert_eq!(
        client.numbered_title("Saga 2").unwrap().as_deref(),
        Some("tt1000002")
    );
    assert_eq!(seen.lock().unwrap().len(), 3);
}

#[test]
fn a_missing_franchise_entry_cannot_promote_a_later_film() {
    let hits = hits_reply(&[
        ("tt1000001", "Saga Origins", "2000"),
        ("tt1000002", "Saga Again", "2001"),
    ]);
    let (base, seen) = serve(vec![
        ("GET", "t=Saga+1", 200, NOT_FOUND.into()),
        ("GET", "s=Saga+1", 200, NOT_FOUND.into()),
        ("GET", "s=Saga&type=movie", 200, hits.clone()),
        ("GET", "i=tt1000001", 200, NOT_FOUND.into()),
        ("GET", "t=Saga+1", 200, NOT_FOUND.into()),
        ("GET", "s=Saga+1", 200, NOT_FOUND.into()),
        ("GET", "s=Saga&type=movie", 200, hits),
        (
            "GET",
            "i=tt1000001",
            200,
            movie_reply("tt1000001", "Saga Origins", "2000", "Drama", "95 min"),
        ),
        (
            "GET",
            "i=tt1000002",
            200,
            movie_reply("tt1000002", "Saga Again", "2001", "Drama", "92 min"),
        ),
    ]);
    let mut client = OmdbClient::with_endpoint("key".into(), None, base, true);
    let parsed = movie_parsed("Saga 1", None);
    assert!(matches!(
        client.resolve_media_record(&parsed, facts(), 7),
        Err(OmdbError::InvalidRecord(_))
    ));
    let (film, _) = client.resolve_media_record(&parsed, facts(), 8).unwrap();
    assert_eq!(imdb_id_of(&film), "tt1000001");
    assert_eq!(seen.lock().unwrap().len(), 9);
}

#[test]
fn a_numbered_title_is_that_film_of_its_franchise() {
    let franchise = hits_reply(&[
        (
            "tt9000010101",
            "Pines of the North: The Winter Crossing",
            "2003",
        ),
        ("tt9000010102", "Pines of the North: Dawn's Hill", "2006"),
        ("tt9000010103", "Pines of the North: At Day's End", "2007"),
        (
            "tt9000010106",
            "Pines of the North: Notes from the Lake",
            "2011",
        ),
        (
            "tt9000010104",
            "Pines of the North: On Distant Shores",
            "2011",
        ),
        ("tt9000010105", "Pines of the North: Deep Forest", "2017"),
        (
            "tt9000010107",
            "Pines of the North 5: Deep Forest. Mini Version",
            "2017",
        ),
    ]);
    let mini = movie_reply(
        "tt9000010107",
        "Pines of the North 5: Deep Forest. Mini Version",
        "2017",
        "Short, Action, Adventure",
        "12 min",
    );
    let (base, seen) = serve(vec![
        ("GET", "t=Pines+of+the+North+3", 200, NOT_FOUND.to_string()),
        ("GET", "s=Pines+of+the+North+3", 200, NOT_FOUND.to_string()),
        (
            "GET",
            "s=Pines+of+the+North&type=movie&page=1",
            200,
            franchise,
        ),
        (
            "GET",
            "i=tt9000010101",
            200,
            movie_reply(
                "tt9000010101",
                "Pines of the North: The Winter Crossing",
                "2003",
                "Action, Adventure",
                "143 min",
            ),
        ),
        (
            "GET",
            "i=tt9000010102",
            200,
            movie_reply(
                "tt9000010102",
                "Pines of the North: Dawn's Hill",
                "2006",
                "Action, Adventure",
                "151 min",
            ),
        ),
        (
            "GET",
            "i=tt9000010103",
            200,
            movie_reply(
                "tt9000010103",
                "Pines of the North: At Day's End",
                "2007",
                "Action, Adventure",
                "169 min",
            ),
        ),
        (
            "GET",
            "i=tt9000010106",
            200,
            movie_reply(
                "tt9000010106",
                "Pines of the North: Notes from the Lake",
                "2011",
                "Short, Adventure",
                "9 min",
            ),
        ),
        (
            "GET",
            "i=tt9000010104",
            200,
            movie_reply(
                "tt9000010104",
                "Pines of the North: On Distant Shores",
                "2011",
                "Action, Adventure",
                "137 min",
            ),
        ),
        (
            "GET",
            "i=tt9000010105",
            200,
            movie_reply(
                "tt9000010105",
                "Pines of the North: Deep Forest",
                "2017",
                "Action, Adventure",
                "129 min",
            ),
        ),
        ("GET", "i=tt9000010107", 200, mini.clone()),
        // OMDb's title lookup answers "… 5" with an edited short of the fifth film.
        ("GET", "t=Pines+of+the+North+5", 200, mini),
        ("GET", "s=Pines+of+the+North+5", 200, NOT_FOUND.to_string()),
    ]);
    let mut client = OmdbClient::with_endpoint("key".into(), None, format!("{base}/"), true);
    let (third, _) = client
        .resolve_media_record(&movie_parsed("Pines of the North 3", None), facts(), 7)
        .unwrap();
    assert_eq!(
        imdb_id_of(&third),
        "tt9000010103",
        "the third feature film, shorts aside"
    );
    let requests = seen.lock().unwrap().len();
    let (fifth, _) = client
        .resolve_media_record(&movie_parsed("Pines of the North 5", None), facts(), 7)
        .unwrap();
    assert_eq!(
        imdb_id_of(&fifth),
        "tt9000010105",
        "not the short OMDb's lookup offered"
    );
    assert_eq!(
        seen.lock().unwrap().len(),
        requests + 2,
        "the franchise and its films are looked up once: only the title lookup and a search follow"
    );
}

#[test]
fn direct_series_reply_for_an_older_run_does_not_hide_a_remake() {
    let (endpoint, _server) = serve_replies(vec![
        r#"{"Title":"Story","Year":"1990–1992","imdbID":"tt1000001","Type":"series","Response":"True"}"#,
        r#"{"Search":[{"Title":"Story","Year":"2020–","imdbID":"tt1000002","Type":"series"}],"totalResults":"1","Response":"True"}"#,
        r#"{"Title":"Story","Year":"2020–","imdbID":"tt1000002","Type":"series","Response":"True"}"#,
    ]);
    let mut client = OmdbClient::with_endpoint("key".into(), None, endpoint, true);
    let show = client
        .lookup_series("Story", Some("2020"))
        .unwrap()
        .unwrap();
    assert_eq!(show.imdb_id.as_deref(), Some("tt1000002"));
}

#[test]
fn a_series_is_found_by_search_when_its_title_lookup_misses() {
    let (base, _server) = serve(vec![
        ("GET", "t=marshals+a+yellowstone+story&type=series", 200,
         r#"{"Response":"False","Error":"Series not found!"}"#.to_string()),
        ("GET", "s=marshals+a+yellowstone+story&type=series&page=1", 200,
         r#"{"Search":[{"Title":"Marshals: A Yellowstone Story","Year":"2026–","imdbID":"tt0000031","Type":"series"}],"totalResults":"1","Response":"True"}"#.to_string()),
        ("GET", "i=tt0000031", 200,
         r#"{"Title":"Marshals: A Yellowstone Story","Year":"2026–","Type":"series","imdbID":"tt0000031","totalSeasons":"2","Response":"True"}"#.to_string()),
    ]);
    let mut client = OmdbClient::with_endpoint("key".into(), None, format!("{base}/"), true);
    let found = client
        .find_title("marshals a yellowstone story", None, "series")
        .unwrap()
        .expect("found");
    assert_eq!(found.imdb_id.as_deref(), Some("tt0000031"));
}

#[test]
fn a_movie_lookup_never_settles_for_a_short_of_another_name() {
    let (base, _server) = serve(vec![
        (
            "GET",
            "t=Obscure+Film",
            200,
            movie_reply(
                "tt0000001",
                "Obscure Film: The Making Of",
                "2001",
                "Short, Documentary",
                "14 min",
            ),
        ),
        (
            "GET",
            "s=Obscure+Film&type=movie&page=1&y=2001",
            200,
            NOT_FOUND.to_string(),
        ),
        (
            "GET",
            "s=Obscure+Film&type=movie&page=1",
            200,
            NOT_FOUND.to_string(),
        ),
        (
            "GET",
            "t=Other+Film",
            200,
            movie_reply("tt0000002", "Other Film Returns", "2002", "Drama", "95 min"),
        ),
        (
            "GET",
            "s=Other+Film&type=movie&page=1&y=2002",
            200,
            NOT_FOUND.to_string(),
        ),
        (
            "GET",
            "s=Other+Film&type=movie&page=1",
            200,
            NOT_FOUND.to_string(),
        ),
    ]);
    let mut client = OmdbClient::with_endpoint("key".into(), None, format!("{base}/"), true);
    let (short, _) = client
        .resolve_media_record(&movie_parsed("Obscure Film", Some("2001")), facts(), 7)
        .unwrap();
    assert!(!short.has_match(), "{short:?}");
    assert_eq!(
        short.last_lookup_unix_secs(),
        7,
        "a definitive answer is stamped"
    );
    // A feature film of another name is still taken, as OMDb's lookup gave it.
    let (other, _) = client
        .resolve_media_record(&movie_parsed("Other Film", Some("2002")), facts(), 7)
        .unwrap();
    assert_eq!(imdb_id_of(&other), "tt0000002");
}

#[test]
fn poster_urls_are_looked_up_by_imdb_id() {
    let (endpoint, _server) = serve_replies(vec![
        r#"{"Title":"The Matrix","Poster":"https://m.media-amazon.com/images/M/x.jpg","Response":"True"}"#,
        r#"{"Title":"Obscure","Poster":"N/A","Response":"True"}"#,
        r#"{"Response":"False","Error":"Incorrect IMDb ID."}"#,
    ]);
    let client = OmdbClient::with_endpoint("key".into(), None, endpoint, true);
    assert_eq!(
        client.fetch_poster_url("tt0133093").unwrap().as_deref(),
        Some("https://m.media-amazon.com/images/M/x.jpg")
    );
    assert_eq!(client.fetch_poster_url("tt0000002").unwrap(), None);
    assert_eq!(client.fetch_poster_url("tt0000003").unwrap(), None);
    // Not an IMDb ID: no request at all.
    assert_eq!(client.fetch_poster_url("matrix").unwrap(), None);
    let keyless = OmdbClient::new(String::new(), None);
    assert!(matches!(
        keyless.fetch_poster_url("tt0133093"),
        Err(OmdbError::Fatal(_))
    ));
}

#[test]
fn cancelled_client_never_waits_on_the_network() {
    let flag = Arc::new(AtomicBool::new(true));
    let mut client = OmdbClient::new("key".into(), Some(flag));
    let started = Instant::now();
    let err = client
        .resolve_media_record(&parsed_episode(), facts(), 0)
        .expect_err("cancelled");
    assert_eq!(err, OmdbError::Cancelled);
    assert!(started.elapsed() < Duration::from_secs(1));
}

fn site_score(source: &str, value: &str) -> OmdbRating {
    OmdbRating {
        source: source.into(),
        value: value.into(),
    }
}

#[test]
fn imdb_rating_falls_back_to_a_valid_entry_out_of_ten() {
    let mut title = OmdbTitleResponse {
        imdb_rating: Some("N/A".into()),
        ratings: vec![
            site_score("Internet Movie Database", "82/100"),
            site_score("Internet Movie Database", "8.2/10"),
        ],
        ..Default::default()
    };
    assert_eq!(details_from(&title).imdb_rating, "8.2");
    title.imdb_rating = Some("8.3".into());
    assert_eq!(title.imdb_score(), "8.3");
    title.imdb_rating = Some("10.1".into());
    title.ratings.clear();
    assert!(title.imdb_score().is_empty());
}

#[test]
fn invalid_metacritic_values_fall_back_to_metascore() {
    let mut title = OmdbTitleResponse {
        ratings: vec![
            site_score("Metacritic", "4/5"),
            site_score("Metacritic", "101/100"),
        ],
        metascore: Some("80".into()),
        ..Default::default()
    };
    assert_eq!(title.metacritic(), "80");
    title.metascore = Some("109".into());
    assert!(title.metacritic().is_empty());
    title.ratings.push(site_score("Metacritic", "0/100"));
    assert_eq!(title.metacritic(), "0");
}

#[test]
fn rotten_tomatoes_requires_a_percentage_in_range() {
    let mut title = OmdbTitleResponse {
        ratings: vec![
            site_score("Rotten Tomatoes", "N/A"),
            site_score("Rotten Tomatoes", "7/10"),
            site_score("Rotten Tomatoes", "101%"),
        ],
        ..Default::default()
    };
    assert!(title.rotten_tomatoes().is_empty());
    title.ratings.push(site_score("Rotten Tomatoes", "100%"));
    assert_eq!(title.rotten_tomatoes(), "100%");
}

#[test]
fn rotten_tomatoes_and_metacritic_scores_come_with_a_titles_details() {
    let (base, _server) = serve(vec![
        // Both in Ratings.
        ("GET", "i=tt0133093", 200,
         r#"{"Title":"The Matrix","Year":"1999","Type":"movie","imdbID":"tt0133093","imdbRating":"8.7","Ratings":[{"Source":"Internet Movie Database","Value":"8.7/10"},{"Source":"Rotten Tomatoes","Value":"83%"},{"Source":"Metacritic","Value":"73/100"}],"Metascore":"73","Response":"True"}"#.to_string()),
        // Metacritic's only as Metascore; no Rotten Tomatoes.
        ("GET", "i=tt0000002", 200,
         r#"{"Title":"Two","Year":"2001","Type":"movie","imdbID":"tt0000002","Ratings":[{"Source":"Internet Movie Database","Value":"6.1/10"}],"Metascore":"58","Response":"True"}"#.to_string()),
        // Neither: "N/A", and no Ratings at all.
        ("GET", "i=tt0000003", 200,
         r#"{"Title":"Three","Year":"2002","Type":"movie","imdbID":"tt0000003","Metascore":"N/A","Response":"True"}"#.to_string()),
    ]);
    let mut client = OmdbClient::with_endpoint("key".into(), None, format!("{base}/"), true);
    let scores = |client: &mut OmdbClient, id: &str| {
        let details = client.title_details(id).unwrap().expect("known");
        (details.rotten_tomatoes, details.metacritic)
    };
    assert_eq!(
        scores(&mut client, "tt0133093"),
        ("83%".to_string(), "73".to_string())
    );
    assert_eq!(
        scores(&mut client, "tt0000002"),
        (String::new(), "58".to_string())
    );
    assert_eq!(
        scores(&mut client, "tt0000003"),
        (String::new(), String::new())
    );
}
