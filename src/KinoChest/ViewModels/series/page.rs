//! A show's page, filled from the catalogue: its details, a tab for each season and the episodes
//! of the season chosen.
use crate::Core::{
    imdb_data::RatingNotes,
    models::{
        AxonCatalogRecord, AxonDirectoryCatalog, series_imdb_rating_of, series_info_link,
        series_plot_of,
    },
    parallel,
    shelf::{self, landing::season_tab},
};
use crate::MainWindow::bindings::{CatalogRow, SeriesPanelState};
use crate::ViewModels::{
    browse::rows::{EpisodeGroup, append_episode_rows, format_series_counts, visible_recoveries},
    details::page::{info_genre, string_model},
    tooltips::title_tooltip,
};
use slint::Image;
use std::collections::{BTreeMap, HashMap};

pub(crate) struct SeriesPage<'a> {
    /// Sorted once for all seasons, including episodes outside the active tab.
    /// The caller may need their provider IDs to fill missing show details.
    pub(crate) episodes: Vec<(&'a String, &'a AxonCatalogRecord)>,
    pub(crate) panel: SeriesPanelView,
}

/// A series opened from its shelf cover or its row in the list: the panel's details, a tab for
/// each season it has in the library, and the episodes of the season whose tab is chosen.
pub(crate) struct SeriesPanelView {
    pub(crate) state: SeriesPanelState,
    pub(crate) rows: Vec<CatalogRow>,
    /// Row of every episode listed, by record key, for in-place updates.
    pub(crate) index: HashMap<String, usize>,
}

/// "2008 - 2013 · 62 episodes · 12 watched" for a series' episodes.
#[cfg(test)]
pub(crate) fn series_subtitle(episodes: &[(&String, &AxonCatalogRecord)]) -> String {
    let playback = shelf::SeriesPlayback::in_order(episodes);
    let (_, _, years) = playback.heading(episodes);
    series_subtitle_with_years(episodes, playback.progress, years)
}

pub(crate) fn series_subtitle_with_years(
    episodes: &[(&String, &AxonCatalogRecord)],
    progress: shelf::SeriesProgress,
    years: &str,
) -> String {
    let (counts, _) = format_series_counts(episodes, progress, false);
    if years.is_empty() {
        counts
    } else {
        format!("{years} · {counts}")
    }
}

/// Builds the series panel for a series (by group key), or `None` when none of its episodes is
/// left in the catalog. `poster_for` gets the series' poster source (URL, IMDb ID) and returns
/// the poster if it is already in memory.
/// Builds the series panel with the episodes of the season whose tab is `tab` (as
/// [`season_tab`] names it), or of the first season when `tab` is empty or that season is gone.
#[cfg(test)]
pub(crate) fn build_series_panel(
    catalog: &AxonDirectoryCatalog,
    group_key: &str,
    tab: &str,
    poster_for: impl FnOnce(&(String, String)) -> Option<Image>,
) -> Option<SeriesPanelView> {
    build_series_panel_with_hidden(
        catalog,
        &BTreeMap::new(),
        &RatingNotes::default(),
        group_key,
        tab,
        poster_for,
    )
}

#[cfg(test)]
pub(crate) fn build_series_panel_with_hidden(
    catalog: &AxonDirectoryCatalog,
    hidden: &BTreeMap<String, AxonCatalogRecord>,
    notes: &RatingNotes,
    group_key: &str,
    tab: &str,
    poster_for: impl FnOnce(&(String, String)) -> Option<Image>,
) -> Option<SeriesPanelView> {
    build_series_page(catalog, hidden, notes, group_key, tab, poster_for).map(|page| page.panel)
}

pub(crate) fn build_series_page<'a>(
    catalog: &'a AxonDirectoryCatalog,
    hidden: &BTreeMap<String, AxonCatalogRecord>,
    notes: &RatingNotes,
    group_key: &str,
    tab: &str,
    poster_for: impl FnOnce(&(String, String)) -> Option<Image>,
) -> Option<SeriesPage<'a>> {
    let episodes = shelf::series_episodes(catalog, group_key);
    episodes.first()?;
    let (playback, genres) = shelf::SeriesPlayback::with_genres(&episodes, true);
    let (choices, first_genre) = genres.info_choices();
    let progress = playback.progress;
    let (show_name, from_file, years) = playback.heading(&episodes);
    let year = shelf::year_number(years);
    let tooltip = title_tooltip(show_name, year, from_file);
    let (imdb_url, link_label) = series_info_link(episodes.iter().map(|(_, e)| *e));
    let plot = series_plot_of(episodes.iter().map(|(_, e)| *e));
    let rating = series_imdb_rating_of(episodes.iter().map(|(_, e)| *e));
    let genre = info_genre(&choices, first_genre);
    let poster_source = shelf::group_poster_source(group_key, episodes.iter().map(|(_, e)| *e));
    let poster = poster_for(&poster_source);

    // Keep just one range per season. A long season can cross any number
    // of worker windows without splitting the tab or losing a missing score.
    struct Season {
        number: Option<u32>,
        rows: std::ops::Range<usize>,
        missing: usize,
    }
    let mut seasons = Vec::<Season>::new();
    parallel::project(
        episodes.iter().enumerate(),
        256,
        |(i, (_, row))| (i, season_of(row), row.missing_episode_rating()),
        |(i, number, missing)| {
            if let Some(last) = seasons.last_mut()
                && last.number == number
            {
                last.rows.end = i + 1;
                last.missing += usize::from(missing);
            } else {
                seasons.push(Season {
                    number,
                    rows: i..i + 1,
                    missing: usize::from(missing),
                });
            }
        },
    );
    // Keep the selected tab independent of its changing missing count.
    let tabs: Vec<String> = seasons.iter().map(|s| season_tab(s.number)).collect();
    let tab_labels = seasons
        .iter()
        .zip(&tabs)
        .map(|(season, label)| match season.missing {
            0 => label.clone(),
            count => format!("{label} · {count} missing"),
        })
        .collect();
    // A tab containing only trailers must not become the default just
    // because the trailers have earlier numbers.
    let markable = playback.primary(&episodes);
    let selected = tabs
        .iter()
        .position(|label| label == tab)
        .or_else(|| {
            let first = season_of(markable.first()?.1);
            seasons.iter().position(|season| season.number == first)
        })
        .unwrap_or(0);
    let shown = seasons.get(selected)?;
    let listed = &episodes[shown.rows.clone()];
    let mut rows = Vec::with_capacity(listed.len());
    let mut index = HashMap::with_capacity(listed.len());
    let recoverable = visible_recoveries(catalog, hidden);
    let group = EpisodeGroup::new(listed.into(), tooltip.clone(), year, None);
    let gaps = append_episode_rows(&[group], &recoverable, notes, &mut rows, &mut index);

    let panel = SeriesPanelView {
        state: SeriesPanelState {
            visible: true,
            cover_key: shelf::series_cover_key(group_key).into(),
            title: show_name.into(),
            tooltip,
            subtitle: series_subtitle_with_years(&episodes, progress, years).into(),
            genre: genre.into(),
            plot: plot.into(),
            imdb_rating: rating.trim().into(),
            missing_episode_ratings: shown.missing != 0,
            ratings_searchable: gaps.check > 0,
            ratings_matchable: gaps.unmatched > 0,
            tab_labels: string_model(tab_labels),
            imdb_url: imdb_url.into(),
            link_label: link_label.into(),
            has_poster: poster.is_some(),
            poster: poster.unwrap_or_default(),
            shelf_options: string_model(choices.labels),
            shelf_index: choices.selected as i32,
            tabs: string_model(tabs),
            tab_index: selected as i32,
            season_watched: season_complete(season_slice(markable, shown.number), &index),
        },
        rows,
        index,
    };
    Some(SeriesPage { panel, episodes })
}

/// The button has no work left when only excluded clips are unwatched.
/// Individual controls remain available on every listed file.
pub(crate) fn season_complete(
    markable: &[(&String, &AxonCatalogRecord)],
    listed: &HashMap<String, usize>,
) -> bool {
    !parallel::any(markable.iter(), 256, |(key, row)| {
        !row.is_watched() && listed.contains_key(*key)
    })
}

/// The primary rows keep the order of the full show. Skipping clips can
/// change both boundaries, so the display range cannot be reused here.
fn season_slice<'s, 'a>(
    sorted: &'s [(&'a String, &'a AxonCatalogRecord)],
    number: Option<u32>,
) -> &'s [(&'a String, &'a AxonCatalogRecord)] {
    let first = shelf::episode_order(number, 0);
    let start = sorted.partition_point(|(_, row)| shelf::episode_order(season_of(row), 0) < first);
    let rest = &sorted[start..];
    &rest[..rest.partition_point(|(_, row)| season_of(row) == number)]
}

// Only the TV rows returned by series_episodes reach the season controls.
fn season_of(record: &AxonCatalogRecord) -> Option<u32> {
    record.episode_numbers().and_then(|(season, _)| season)
}

/// Recheck the current show and season before a batch mark. A rescan can
/// have reassigned a listed file or moved it to another season.
pub(crate) fn season_mark_keys(
    catalog: &AxonDirectoryCatalog,
    group: &str,
    tab: &str,
    listed: &HashMap<String, usize>,
) -> Vec<String> {
    let episodes = shelf::series_episodes(catalog, group);
    let playback = shelf::SeriesPlayback::in_order(&episodes);
    let Some(season) = playback
        .primary(&episodes)
        .chunk_by(|left, right| season_of(left.1) == season_of(right.1))
        .find(|rows| season_tab(season_of(rows[0].1)) == tab)
    else {
        return Vec::new();
    };
    let mut keys = Vec::new();
    parallel::select(
        season.iter().copied(),
        256,
        |(key, _)| listed.contains_key(key).then(|| key.clone()),
        |key| keys.push(key),
    );
    keys
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Core::{
        fixtures::{catalog, episode, with_entry},
        shelf::{Scope, totals::compute_library_stats},
    };
    use slint::Model;

    #[test]
    fn season_boundaries_follow_specials_and_unnumbered_seasons_after_regular_tabs() {
        let mut catalog = AxonDirectoryCatalog::default();
        for (n, season) in [
            None,
            Some(0),
            Some(1),
            Some(u32::MAX),
            Some(0),
            Some(3),
            None,
        ]
        .into_iter()
        .enumerate()
        {
            let mut row = episode("tt1000001", "2024", 1, n as u32 + 1);
            if let AxonCatalogRecord::TvSeriesEpisode { season_number, .. } = &mut row {
                *season_number = season;
            }
            catalog.entries.insert(format!("{n}.mkv"), row);
        }
        let episodes = shelf::series_episodes(&catalog, "id:tt1000001");
        assert_eq!(episodes.len(), 7);
        for season in [Some(1), Some(2), Some(3), Some(u32::MAX), Some(0), None] {
            let range = season_slice(&episodes, season);
            let expected = episodes.iter().filter(|(_, row)| season_of(row) == season);
            assert!(range.iter().map(|(k, _)| *k).eq(expected.map(|(k, _)| *k)));
        }
    }

    #[test]
    fn series_info_ignores_trailer_genres_while_regular_episodes_are_present() {
        let mut catalog = catalog();
        let group = catalog.entries["s1e1.mkv"].series_group_key().unwrap();
        let mut trailer = catalog.entries.remove("s1e1.mkv").unwrap();
        let AxonCatalogRecord::TvSeriesEpisode { details, .. } = &mut trailer else {
            unreachable!()
        };
        details.genre = "Animation".into();
        catalog.entries.insert("Extras/Show.mkv".into(), trailer);
        catalog.reindex_series();
        let check = |catalog: &AxonDirectoryCatalog, expected: &str, automatic: &str| {
            let panel = build_series_panel(catalog, &group, "", |_| None).unwrap();
            assert_eq!(panel.state.genre.as_str(), expected);
            assert_eq!(
                panel.state.shelf_options.row_data(0).unwrap().as_str(),
                format!("Automatic ({automatic})")
            );
        };
        check(&catalog, "", "Unsorted");
        let AxonCatalogRecord::TvSeriesEpisode { details, .. } =
            catalog.entries.get_mut("s1e2.mkv").unwrap()
        else {
            unreachable!()
        };
        details.genre = "Drama, Sci-Fi".into();
        check(&catalog, "Drama", "Sci-Fi");
        let target = shelf::CoverTarget::Series(&group);
        assert!(shelf::choose_shelf(&mut catalog, target, "Comedy"));
        check(&catalog, "Comedy", "Sci-Fi");
        assert!(shelf::choose_shelf(&mut catalog, target, ""));
        check(&catalog, "Drama", "Sci-Fi");
        catalog.entries.remove("s1e2.mkv");
        catalog.reindex_series();
        check(&catalog, "Animation", "Animation");
    }

    #[test]
    fn season_ranges_merge_late_missing_scores_and_recheck_stale_marks() {
        let mut library = AxonDirectoryCatalog::default();
        let group = "id:tt1000001";
        let count = parallel::ROW_BATCH as u32 + 3;
        library.entries.insert(
            "Show/Samples/clip.mkv".into(),
            episode("tt1000001", "2018", 1, 1),
        );
        for i in 1..=count {
            let mut row = episode("tt1000001", "2024", 2, i);
            if i != 1 && i != count {
                row.set_title_imdb_rating("8.2");
            }
            row.set_watched(i != count);
            library
                .entries
                .insert(format!("Show/{}.mkv", count - i), row);
        }
        let mut special = episode("tt1000001", "2024", 0, 1);
        special.set_title_imdb_rating("7.3");
        library.entries.insert("Show/extra.mkv".into(), special);
        let panel = build_series_panel(&library, group, "Season 9", |_| None).unwrap();
        assert_eq!(panel.state.tab_index, 1);
        assert!(!panel.state.season_watched);
        assert_eq!(panel.rows.len(), count as usize);
        assert_eq!(panel.index["Show/0.mkv"], count as usize - 1);
        assert!(
            panel
                .state
                .tab_labels
                .iter()
                .map(|label| label.to_string())
                .eq(["Season 1 · 1 missing", "Season 2 · 2 missing", "Specials"])
        );
        // Keep the original list open while a scan moves one file to a
        // different tab, replaces another and introduces a new episode.
        library
            .entries
            .insert("Show/0.mkv".into(), episode("tt1000001", "2024", 3, 1));
        library
            .entries
            .insert("Show/1.mkv".into(), episode("tt1000002", "2024", 2, 1));
        library.entries.insert(
            "Show/new.mkv".into(),
            episode("tt1000001", "2024", 2, count + 1),
        );
        let keys = season_mark_keys(&library, group, "Season 2", &panel.index);
        assert!(
            keys.iter()
                .map(String::as_str)
                .eq(panel.rows[..count as usize - 2]
                    .iter()
                    .map(|r| r.record_key.as_str()))
        );
        assert!(season_mark_keys(&library, group, "Season 1", &panel.index).is_empty());
    }

    #[test]
    fn a_filename_uses_the_saved_special_or_absolute_episode_for_series_actions() {
        let mut cat = catalog();
        for (key, name, season, label) in [
            ("s1e1.mkv", "Odd.S03E01.mkv", Some(0), "Specials"),
            ("s1e2.mkv", "Part-Two.mkv", None, "Episodes"),
        ] {
            if let Some(AxonCatalogRecord::TvSeriesEpisode {
                season_number,
                raw_filename,
                ..
            }) = cat.entries.get_mut(key)
            {
                *season_number = season;
                *raw_filename = name.into();
            }
            let group = "id:tt1000001";
            assert_eq!(
                shelf::landing::series_action_target(&cat, group, &Scope::Everything, name),
                Ok(Some(key))
            );
            let (tab, pick) = shelf::landing::series_landing(&cat, group, &Scope::Everything, name);
            assert_eq!(tab, label);
            assert_eq!(pick.as_deref(), Some(key));
            let panel = build_series_panel(&cat, group, &tab, |_| None).unwrap();
            assert!(panel.index.contains_key(key));
        }
    }

    #[test]
    fn a_previous_gap_explanation_cannot_follow_a_new_match_or_a_score() {
        let mut item = episode("tt1000001", "2019", 1, 4);
        assert!(item.set_episode_imdb_id("tt1000004"));
        let notes = RatingNotes::for_test("a", &item, "No score in IMDb data");
        let panel_row = |record| {
            let c = with_entry("a", record);
            build_series_panel_with_hidden(
                &c,
                &BTreeMap::new(),
                &notes,
                "id:tt1000001",
                "Season 1",
                |_| None,
            )
            .unwrap()
            .rows
            .remove(0)
        };
        item.set_watched(true);
        item.set_shelf_genre("Mystery".into());
        assert_eq!(
            panel_row(item.clone()).rating_note.as_str(),
            "No score in IMDb data"
        );
        let mut replacement = episode("tt1000001", "2019", 1, 4);
        assert!(replacement.set_episode_imdb_id("tt1000066"));
        let replaced = panel_row(replacement);
        assert!(replaced.imdb_rating.is_empty() && replaced.rating_note.is_empty());
        item.set_title_imdb_rating("7.2");
        let rated = panel_row(item);
        assert_eq!(rated.imdb_rating.as_str(), "7.2");
        assert!(rated.rating_note.is_empty());
    }

    #[test]
    fn episode_badges_follow_the_selected_tab_and_its_fallback() {
        let mut catalog = catalog();
        let mut special = episode("tt1000001", "2019", 0, 1);
        special.set_title_imdb_rating("8.3");
        catalog.entries.insert("sp.mkv".into(), special);
        let mut unnumbered = episode("tt1000001", "2019", 2, 1);
        if let AxonCatalogRecord::TvSeriesEpisode { season_number, .. } = &mut unnumbered {
            *season_number = None;
        }
        catalog.entries.insert("ep.mkv".into(), unnumbered);
        catalog
            .entries
            .get_mut("s1e1.mkv")
            .unwrap()
            .set_title_imdb_rating("7.0");
        for (tab, expected) in [
            ("Season 1", &["7.0", ""][..]),
            ("Specials", &["8.3"][..]),
            ("Episodes", &[""][..]),
            ("Season 9", &["7.0", ""][..]),
        ] {
            let panel = build_series_panel(&catalog, "id:tt1000001", tab, |_| None).unwrap();
            let badges: Vec<_> = panel
                .rows
                .iter()
                .map(|row| row.imdb_rating.as_str())
                .collect();
            assert_eq!(badges, expected, "{tab}");
            assert_eq!(panel.state.missing_episode_ratings, expected.contains(&""));
        }
    }

    #[test]
    fn tab_labels_count_only_missing_files_without_changing_the_selected_season() {
        let mut catalog = catalog();
        let mut rated = episode("tt1000001", "2019", 2, 1);
        rated.set_title_imdb_rating("8.1");
        catalog.entries.insert("s2e1.mkv".into(), rated);
        catalog
            .entries
            .insert("s2e2.mkv".into(), episode("tt1000001", "2019", 2, 2));
        catalog
            .entries
            .insert("sp.mkv".into(), episode("tt1000001", "2019", 0, 1));
        let panel = build_series_panel(&catalog, "id:tt1000001", "Season 2", |_| None).unwrap();
        let labels = |panel: &SeriesPanelView| {
            panel
                .state
                .tab_labels
                .iter()
                .map(|s| s.to_string())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            labels(&panel),
            [
                "Season 1 · 2 missing",
                "Season 2 · 1 missing",
                "Specials · 1 missing"
            ]
        );
        let tab = panel
            .state
            .tabs
            .row_data(panel.state.tab_index as usize)
            .unwrap();
        assert_eq!(tab.as_str(), "Season 2");
        catalog
            .entries
            .get_mut("s2e2.mkv")
            .unwrap()
            .set_title_imdb_rating("7.9");
        let updated = build_series_panel(&catalog, "id:tt1000001", tab.as_str(), |_| None).unwrap();
        assert_eq!(
            labels(&updated),
            ["Season 1 · 2 missing", "Season 2", "Specials · 1 missing"]
        );
        assert_eq!(updated.state.tab_index, 1);
        assert!(!updated.state.missing_episode_ratings);
        assert_eq!(compute_library_stats(&catalog).missing_rating_count, 3);
    }

    #[test]
    fn series_lookup_keeps_all_seasons_in_order_when_only_one_is_visible() {
        let mut library = with_entry("a.mkv", episode("tt1000001", "2019", 2, 1));
        library
            .entries
            .insert("z.mkv".into(), episode("tt1000001", "2019", 1, 1));
        library
            .entries
            .insert("other.mkv".into(), episode("tt2000002", "2020", 1, 1));
        let page = build_series_page(
            &library,
            &BTreeMap::new(),
            &RatingNotes::default(),
            "id:tt1000001",
            "Season 2",
            |_| None,
        )
        .unwrap();
        assert_eq!(page.panel.rows.len(), 1);
        assert!(page.panel.index.contains_key("a.mkv"));
        assert_eq!(
            page.episodes
                .iter()
                .map(|(key, _)| key.as_str())
                .collect::<Vec<_>>(),
            ["z.mkv", "a.mkv"]
        );
        assert!(std::ptr::eq(page.episodes[0].1, &library.entries["z.mkv"]));
    }

    #[test]
    fn marking_a_season_leaves_samples_alone_and_uses_only_current_rows() {
        let mut library = AxonDirectoryCatalog::default();
        let group = "id:tt1000001";
        let real = "Show/Show.S02E02.mkv";
        let trailer = "Show/Show.S01E01.trailer.mkv";
        let sample = "Show/Samples/Show.S02E01.mkv";
        let special = "Show/Extras/Show.S00E01.mkv";
        for (key, season, n) in [
            (real, 2, 2),
            (trailer, 1, 1),
            (sample, 2, 1),
            (special, 0, 1),
            ("Show/Extras/Show.S00E02.sample.mkv", 0, 2),
        ] {
            library
                .entries
                .insert(key.into(), episode("tt1000001", "2019", season, n));
        }
        library.reindex_series();
        let panel = |catalog: &AxonDirectoryCatalog, tab: &str| {
            build_series_panel(catalog, group, tab, |_| None).unwrap()
        };
        let second = panel(&library, "");
        assert_eq!(second.state.tab_index, 1);
        assert_eq!(panel(&library, "Season 7").state.tab_index, 1);
        assert_eq!(second.rows.len(), 2);
        assert!(!second.state.season_watched);
        assert_eq!(
            season_mark_keys(&library, group, "Season 2", &second.index),
            [real]
        );
        let first = panel(&library, "Season 1");
        assert!(first.state.season_watched);
        assert_eq!(first.rows[0].record_key.as_str(), trailer);
        assert!(season_mark_keys(&library, group, "Season 1", &first.index).is_empty());
        let specials = panel(&library, "Specials");
        assert_eq!(
            season_mark_keys(&library, group, "Specials", &specials.index),
            [special]
        );
        library.entries.get_mut(real).unwrap().set_watched(true);
        assert!(panel(&library, "Season 2").state.season_watched);
        assert!(!library.entries[sample].is_watched());
        assert!(!panel(&library, "Specials").state.season_watched);
        // The saved tab is now out of date. Neither its old occupants nor
        // a new episode the user has not seen can be marked through it.
        library
            .entries
            .insert(real.into(), episode("tt1000001", "2019", 3, 1));
        library.entries.insert(
            "Show/Show.S02E07.mkv".into(),
            episode("tt1000001", "2019", 2, 7),
        );
        library.reindex_series();
        assert!(season_mark_keys(&library, group, "Season 2", &second.index).is_empty());
    }

    #[test]
    fn a_clips_only_group_keeps_season_commands_and_individual_buttons() {
        let mut library = AxonDirectoryCatalog::default();
        let group = "id:tt1000001";
        let clip = "Show/Trailers/Show.S01E01.mkv";
        library
            .entries
            .insert(clip.into(), episode("tt1000001", "2019", 1, 1));
        library.reindex_series();
        let view = build_series_panel(&library, group, "", |_| None).unwrap();
        assert!(!view.state.season_watched);
        assert_eq!(
            season_mark_keys(&library, group, "Season 1", &view.index),
            [clip]
        );
        library.entries.get_mut(clip).unwrap().set_watched(true);
        assert!(
            build_series_panel(&library, group, "", |_| None)
                .unwrap()
                .state
                .season_watched
        );
    }

    #[test]
    fn an_unnamed_extras_series_requires_its_name_or_a_matching_top_level_season_folder() {
        for (key, name, regular) in [
            ("Extras/Season 2/Extras.S02E04.mkv", "", true),
            ("extras/S02/04.mkv", "N/A", true),
            ("Extras/Season 2/Pilot.mkv", "", true),
            ("Extras/Season 1/Extras.S02E04.mkv", "", true),
            ("Extras/Extras.S02E04.mkv", "", true),
            ("Extras/Season 2/Extras.S02E04.mkv", "Other", true),
            ("Extras/Season 2/Pilot.mkv", "Other", false),
            ("Extras/Season 2/Extras.S02E04.sample.mkv", "", false),
            ("Extras/Season 1/S02E04.mkv", "", false),
            ("Extras/S02E04.mkv", "", false),
            ("Other/Extras/Season 2/Extras.S02E04.mkv", "", false),
        ] {
            let mut library = AxonDirectoryCatalog::default();
            let group = "id:tt1000001";
            let special = "Extras/Specials/Extras.S00E01.mkv";
            let mut row = episode("tt1000001", "2001", 2, 4);
            if let AxonCatalogRecord::TvSeriesEpisode { show_name, .. } = &mut row {
                *show_name = name.into();
            }
            library.entries.insert(key.into(), row);
            let mut bonus = episode("tt1000001", "2001", 0, 1);
            bonus.set_watched(true);
            library.entries.insert(special.into(), bonus);
            library.reindex_series();
            assert_eq!(
                shelf::partly_watched_count(&library),
                usize::from(regular),
                "{key}"
            );
            assert_eq!(
                shelf::next_episode(&library, group).map(String::as_str),
                Some(if regular { key } else { special }),
                "{key}"
            );
            let view = build_series_panel(&library, group, "", |_| None).unwrap();
            assert_eq!(view.state.season_watched, !regular, "{key}");
            let current =
                shelf::landing::series_action_target(&library, group, &Scope::ContinueWatching, "");
            if regular {
                assert_eq!(current, Ok(Some(key)));
            } else {
                assert!(current.is_err());
            }
        }
    }
}
