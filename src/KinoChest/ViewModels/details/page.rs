//! The info page of a movie or an episode, filled from the catalogue.
use crate::Core::{
    models::{AxonCatalogRecord, AxonDirectoryCatalog, MediaSize, PosterKind, movie_display_title},
    scores, shelf,
};
use crate::MainWindow::bindings::DetailsState;
use crate::ViewModels::tooltips::{episode_tooltip, title_tooltip};
use slint::{Image, ModelRc, SharedString, VecModel};

pub(crate) fn string_model(items: Vec<String>) -> ModelRc<SharedString> {
    ModelRc::new(VecModel::from(
        items
            .into_iter()
            .map(SharedString::from)
            .collect::<Vec<_>>(),
    ))
}

#[cfg(test)]
pub(crate) fn entry_poster_source(
    catalog: &AxonDirectoryCatalog,
    record_key: &str,
) -> Option<(PosterKind, String, String)> {
    let mut source = None;
    details_with_poster(catalog, record_key, false, |kind, url, id| {
        source = Some((kind, url, id));
        None
    })?;
    source
}

/// A title's line on its info page: `movieName (year)` for a movie (its title), and
/// `tvShowName (S02E05, year)` for an episode (under its name, or its title
/// when it has none), with the show's (first) year; `tvShowName (Episode episodeNumber, year)` for
/// an episode with no season, so its number is never taken for a season. A year that is not known
/// is left out rather than shown as empty brackets or "Unknown".
pub(crate) fn details_headline(
    record: &AxonCatalogRecord,
    fallback_name: &str,
    years: &str,
) -> String {
    match record {
        AxonCatalogRecord::Movie {
            title,
            year,
            raw_filename,
            ..
        } => movie_display_title(shelf::movie_name(title, raw_filename), year),
        AxonCatalogRecord::TvSeriesEpisode {
            show_name,
            year_display,
            season_number,
            episode_number,
            ..
        } => {
            let show_name = if scores::missing(show_name) {
                fallback_name
            } else {
                show_name.trim()
            };
            let numbers = crate::Core::models::episode_position(*season_number, *episode_number);
            match shelf::first_year(years).or_else(|| shelf::first_year(year_display)) {
                Some(year) => format!("{show_name} ({numbers}, {year})"),
                None => format!("{show_name} ({numbers})"),
            }
        }
    }
}

/// Use the chooser's saved value, including the shared choice for a whole series.
/// Automatic stores an empty value and leaves the provider's genre order intact.
pub(crate) fn info_genre<'a>(
    choices: &'a shelf::ShelfChoices,
    first_genre: Option<&'a str>,
) -> &'a str {
    choices
        .values
        .get(choices.selected)
        .map(String::as_str)
        .filter(|genre| !genre.is_empty())
        .or(first_genre)
        .unwrap_or_default()
}

#[cfg(test)]
pub(crate) fn build_details_state(
    catalog: &AxonDirectoryCatalog,
    record_key: &str,
    file_missing: bool,
    poster: Option<Image>,
) -> Option<DetailsState> {
    details_with_poster(catalog, record_key, file_missing, |_, _, _| poster)
}

/// Builds the info page for one entry, or `None` when it is no longer in the catalog. No
/// disk access: `file_missing` comes from a check the caller runs in the background (checking a
/// file can stall on a sleeping network drive), and the poster from the caller's memory cache.
/// Resolve an episode's poster from the same sorted show as its title and genre.
pub(crate) fn details_with_poster(
    catalog: &AxonDirectoryCatalog,
    record_key: &str,
    file_missing: bool,
    poster_for: impl FnOnce(PosterKind, String, String) -> Option<Image>,
) -> Option<DetailsState> {
    let record = catalog.entries.get(record_key)?;
    let details = record.details();
    // The title's own page: a movie's, or an episode's (Series Info, on its series' page, opens
    // the series').
    let link = record.info_link();
    // Reuse the shelf chooser's episodes for the show name and most recent series years.
    let group = catalog.series_links.key(record);
    let is_episode = group.is_some();
    let (title, tooltip, show_tooltip, choices, source) = match (group, record) {
        (Some(group), AxonCatalogRecord::TvSeriesEpisode { episode_name, .. }) => {
            let episodes = shelf::series_episodes(catalog, &group);
            episodes.first()?;
            let (playback, genres) = shelf::SeriesPlayback::with_genres(&episodes, true);
            let (name, from_file, years) = playback.heading(&episodes);
            let year = shelf::year_number(years);
            let show = title_tooltip(name, year, from_file);
            (
                details_headline(record, name, years),
                episode_tooltip(episode_name, (&show, year)),
                show,
                genres.info_choices().0,
                shelf::group_poster_source(&group, episodes.iter().map(|(_, episode)| *episode)),
            )
        }
        (
            _,
            AxonCatalogRecord::Movie {
                title,
                raw_filename,
                ..
            },
        ) => (
            details_headline(record, "", ""),
            title_tooltip(
                shelf::movie_name(title, raw_filename),
                record.start_year_num(),
                scores::missing(title) || title == raw_filename,
            ),
            SharedString::default(),
            shelf::choices_for_record(catalog, record_key)?,
            (
                crate::Core::posters::poster_address(record.poster_url()).to_owned(),
                shelf::poster_lookup_id(record).to_owned(),
            ),
        ),
        (None, AxonCatalogRecord::TvSeriesEpisode { .. }) => return None,
    };
    let poster = poster_for(record.poster_kind(), source.0, source.1);
    // An episode's page is the episode's: its own name, with its show, numbers and year under it.
    let (headline, show_line) = if let AxonCatalogRecord::TvSeriesEpisode { episode_name, .. } =
        record
        && let Some(name) = crate::Core::models::episode_title(episode_name)
    {
        (name.to_string(), title)
    } else {
        (title, String::new())
    };
    Some(DetailsState {
        visible: true,
        record_key: record_key.into(),
        manual_match: record.is_manual_match(),
        headline: headline.into(),
        tooltip,
        show_tooltip,
        show_line: show_line.into(),
        imdb_rating: scores::imdb_label(&details.imdb_rating).into(),
        rotten_tomatoes: if is_episode {
            Default::default()
        } else {
            crate::Core::omdb::tomatoes_score(&details.rotten_tomatoes)
                .map(|score| format!("{score}%").into())
                .unwrap_or_default()
        },
        metacritic: if is_episode {
            Default::default()
        } else {
            crate::Core::omdb::score_out_of_100(&details.metacritic)
                .map(|score| score.to_string().into())
                .unwrap_or_default()
        },
        runtime: details.runtime.clone().into(),
        genre: info_genre(&choices, scores::genre_names(&details.genre).next()).into(),
        plot: details.plot.clone().into(),
        imdb_url: link.0.into(),
        link_label: link.1.into(),
        file_missing,
        raw_filename: record.raw_filename().into(),
        file_size: MediaSize::from(record.fingerprint()).label().into(),
        watched: record.is_watched(),
        is_episode,
        has_poster: poster.is_some(),
        poster: poster.unwrap_or_default(),
        // An episode's chooser says it moves the whole series; a movie's needs no heading.
        shelf_label: if is_episode {
            "Series genre section"
        } else {
            ""
        }
        .into(),
        shelf_options: string_model(choices.labels),
        shelf_index: choices.selected as i32,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Core::{
        fixtures::{catalog, episode, movie, with_entry},
        models::{FileFingerprint, SortMode},
        shelf::Scope,
    };
    use slint::Model;

    #[test]
    fn info_genre_follows_the_manual_movie_choice_until_automatic_is_selected() {
        let mut catalog = catalog();
        let key = "a.mkv";
        let target = shelf::CoverTarget::Movie(key);
        let check = |catalog: &AxonDirectoryCatalog, expected: &str| {
            let info = build_details_state(catalog, key, false, None).unwrap();
            assert_eq!(info.genre.as_str(), expected);
            if info.shelf_index != 0 {
                assert_eq!(
                    info.shelf_options
                        .row_data(info.shelf_index as usize)
                        .unwrap()
                        .as_str(),
                    expected
                );
            }
        };
        check(&catalog, "Drama");
        assert!(shelf::choose_shelf(&mut catalog, target, "Mystery"));
        check(&catalog, "Mystery");
        assert_eq!(catalog.entries[key].genres(), ["Drama"]);
        // Refresh the provider's genres while the override is active.
        let AxonCatalogRecord::Movie { details, .. } = catalog.entries.get_mut(key).unwrap() else {
            unreachable!()
        };
        details.genre = "Comedy, Adventure".into();
        check(&catalog, "Mystery");
        assert!(shelf::choose_shelf(&mut catalog, target, "Adventure"));
        check(&catalog, "Adventure");
        assert!(shelf::choose_shelf(&mut catalog, target, ""));
        check(&catalog, "Comedy");
        assert_eq!(catalog.entries[key].genres(), ["Comedy", "Adventure"]);
    }

    #[test]
    fn critic_badges_hide_impossible_values_and_keep_valid_boundary_scores() {
        let mut catalog = catalog();
        for (tomatoes, metacritic, expected) in [
            ("125%", "-10", ("", "")),
            ("N/A", "N/A", ("", "")),
            (" 0% ", " 100 ", ("0%", "100")),
        ] {
            let Some(AxonCatalogRecord::Movie { details, .. }) = catalog.entries.get_mut("a.mkv")
            else {
                unreachable!()
            };
            details.rotten_tomatoes = tomatoes.into();
            details.metacritic = metacritic.into();
            let info = build_details_state(&catalog, "a.mkv", false, None).unwrap();
            assert_eq!(
                (info.rotten_tomatoes.as_str(), info.metacritic.as_str()),
                expected
            );
        }
    }

    #[test]
    fn episode_info_uses_the_series_year_when_this_episode_has_none() {
        let mut catalog = catalog();
        catalog
            .entries
            .insert("s1e1.mkv".into(), episode("tt1000001", "Unknown", 1, 1));
        let state = build_details_state(&catalog, "s1e1.mkv", false, None).unwrap();
        assert_eq!(state.show_line.as_str(), "Show (S01E01, 2019)");
    }

    #[test]
    fn info_distinguishes_an_unknown_file_size_from_a_measured_zero() {
        let mut library = catalog();
        for key in ["a.mkv", "s1e1.mkv"] {
            for (seconds, size, label) in [(0, 0, "—"), (1, 0, "0 B"), (1, 1024, "1 KB")] {
                let record = library.entries.get_mut(key).unwrap();
                record.set_fingerprint(FileFingerprint {
                    object: Some([3, 11]),
                    modified_unix_secs: seconds,
                    size_bytes: size,
                    ..Default::default()
                });
                let info = build_details_state(&library, key, false, None).unwrap();
                assert_eq!(info.file_size.as_str(), label);
            }
        }
    }

    #[test]
    fn details_pass_the_file_check_through() {
        let catalog = with_entry("Sub/a.mkv", movie("Alpha", "1999", "8.5", false));
        let state = build_details_state(&catalog, "Sub/a.mkv", true, None).unwrap();
        assert!(
            state.file_missing,
            "the caller's file check is passed through"
        );
        assert!(!state.is_episode && !state.manual_match);
        assert_eq!(state.headline.as_str(), "Alpha (1999)");
        assert_eq!(state.show_line.as_str(), "");
        assert_eq!(
            (state.imdb_url.as_str(), state.link_label.as_str()),
            ("https://www.imdb.com/title/tt0000001/", "Open on IMDb")
        );
        assert!(
            !build_details_state(&catalog, "Sub/a.mkv", false, None)
                .unwrap()
                .file_missing
        );
        assert!(build_details_state(&catalog, "gone.mkv", false, None).is_none());
        // No scores yet: none shown; OMDb's, once kept, beside IMDb's rating.
        assert_eq!(
            (state.rotten_tomatoes.as_str(), state.metacritic.as_str()),
            ("", "")
        );
        let mut scored = movie("Alpha", "1999", "8.5", false);
        if let AxonCatalogRecord::Movie { details, .. } = &mut scored {
            details.rotten_tomatoes = "83%".into();
            details.metacritic = "73".into();
        }
        let catalog = with_entry("Sub/a.mkv", scored);
        let state = build_details_state(&catalog, "Sub/a.mkv", false, None).unwrap();
        assert_eq!(
            (state.rotten_tomatoes.as_str(), state.metacritic.as_str()),
            ("83%", "73")
        );
    }

    #[test]
    fn manual_matching_preserves_the_title_and_adds_a_separate_indicator() {
        for mut record in [
            movie("Alpha", "1999", "8.5", false),
            episode("tt1", "2019", 2, 4),
        ] {
            let title = |record| {
                build_details_state(&with_entry("a.mkv", record), "a.mkv", false, None).unwrap()
            };
            let before = title(record.clone());
            record.set_manual_match(true);
            let after = title(record);
            assert!(after.manual_match);
            assert_eq!(before.headline, after.headline);
            assert_eq!(before.show_line, after.show_line);
        }
    }

    #[test]
    fn details_carry_the_poster_and_the_shelf_chooser() {
        let catalog = catalog();
        let movie = build_details_state(&catalog, "a.mkv", false, None).unwrap();
        assert!(!movie.is_episode);
        assert!(!movie.has_poster);
        // A movie's chooser has no heading.
        assert_eq!(movie.shelf_label.as_str(), "");
        assert_eq!(
            movie.shelf_options.row_data(0).unwrap().as_str(),
            "Automatic (Drama)"
        );
        assert_eq!(movie.shelf_index, 0);

        let poster = Image::from_rgba8(slint::SharedPixelBuffer::new(2, 3));
        let episode = build_details_state(&catalog, "s1e1.mkv", false, Some(poster)).unwrap();
        assert!(episode.is_episode);
        assert!(episode.has_poster);
        assert_eq!(episode.poster.size().width, 2);
        assert_eq!(episode.shelf_label.as_str(), "Series genre section");
    }

    #[test]
    fn poster_lookups_skip_placeholder_ids_and_keep_a_later_verified_id() {
        let mut catalog = with_entry("first.mkv", episode("N/A", "2020", 1, 1));
        catalog
            .entries
            .insert("second.mkv".into(), episode("tt1000001", "2020", 1, 2));
        for record in catalog.entries.values_mut() {
            if let AxonCatalogRecord::TvSeriesEpisode { series_tvdb_id, .. } = record {
                *series_tvdb_id = "12".into();
            }
        }
        catalog.reindex_series();
        let (_, _, id) = entry_poster_source(&catalog, "first.mkv").unwrap();
        assert_eq!(id, "tt1000001");
        let mut film = movie("Alpha", "2019", "", false);
        if let AxonCatalogRecord::Movie { imdb_id, .. } = &mut film {
            *imdb_id = "N/A".into();
        }
        catalog.entries.insert("alpha.mkv".into(), film);
        assert_eq!(entry_poster_source(&catalog, "alpha.mkv").unwrap().2, "");
        let view = shelf::build_shelf_view(&catalog, "", &Scope::Everything, SortMode::TitleAsc);
        assert_eq!(view.sections[0].shelves[0].covers[0].poster_imdb_id, "");
        assert_eq!(
            view.sections[1].shelves[0].covers[0].poster_imdb_id,
            "tt1000001"
        );
    }

    #[test]
    fn details_and_poster_use_the_same_episode_order_on_the_caller() {
        let mut first = episode("tt1000001", "2019", 1, 1);
        first.set_poster_url("https://example.invalid/one.jpg".into());
        let mut second = episode("tt1000001", "2019", 1, 2);
        second.set_poster_url("https://example.invalid/two.jpg".into());
        let mut library = with_entry("a.mkv", second);
        library.entries.insert("z.mkv".into(), first);
        // Equal lookup times choose the first episode in story order.
        let caller = std::thread::current().id();
        let image = Image::from_rgba8(slint::SharedPixelBuffer::new(3, 2));
        let state = details_with_poster(&library, "a.mkv", true, |kind, url, id| {
            assert_eq!(std::thread::current().id(), caller);
            assert_eq!(kind, PosterKind::Show);
            assert_eq!(url, "https://example.invalid/one.jpg");
            assert_eq!(id, "tt1000001");
            Some(image)
        })
        .unwrap();
        assert!(state.file_missing && state.has_poster);
        assert_eq!(state.poster.size().width, 3);
        assert_eq!(state.record_key, "a.mkv");
        assert!(
            details_with_poster(&library, "gone.mkv", false, |_, _, _| unreachable!()).is_none()
        );
    }

    #[test]
    fn an_episodes_poster_is_its_series_poster() {
        let mut catalog = catalog();
        catalog
            .entries
            .get_mut("s1e2.mkv")
            .unwrap()
            .set_poster_url("https://x/show.jpg".into());
        assert_eq!(
            entry_poster_source(&catalog, "s1e1.mkv"),
            Some((
                PosterKind::Show,
                "https://x/show.jpg".to_string(),
                "tt1000001".to_string()
            )),
            "another episode's poster URL serves the whole series"
        );
        assert_eq!(
            entry_poster_source(&catalog, "a.mkv"),
            Some((PosterKind::Movie, String::new(), "tt0000001".to_string()))
        );
        assert_eq!(entry_poster_source(&catalog, "gone.mkv"), None);
    }
}
