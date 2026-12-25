//! Rows of the list: movies, shows, and the episodes of a season or of the missing-ratings list.
use crate::Core::{
    imdb_data::RatingNotes,
    models,
    models::{
        AxonCatalogRecord, AxonDirectoryCatalog, SortMode, episode_display_line,
        movie_display_title, series_open_link,
    },
    parallel,
    shelf::{self, Scope, SortItem, SortPlace},
};
use crate::MainWindow::bindings::CatalogRow;
use crate::ViewModels::{
    imdb_search::{RatingAction, RatingGaps, rating_action},
    tooltips::{episode_tooltip, title_tooltip},
};
use slint::SharedString;
use std::collections::{BTreeMap, HashMap, HashSet};

/// `CatalogRow::kind` values (see `rows.slint`).
pub(crate) const ROW_SECTION: i32 = 0;
const ROW_MOVIE: i32 = 1;
pub(crate) const ROW_SERIES: i32 = 2;
pub(crate) const ROW_EPISODE: i32 = 3;

/// The sorted list shown in the virtualised ListView: a "MOVIES" section of movie rows, then a
/// "TELEVISION" section with one row for each series. A series' episodes are on its page (the
/// one its shelf cover opens), not in the list.
pub(crate) struct CatalogView {
    pub(crate) rows: Vec<CatalogRow>,
    /// Row index of every movie, and of every episode its series' row, by record key, for
    /// in-place row updates.
    pub(crate) index: HashMap<String, usize>,
    /// Number of videos shown, counted as the shelf counts them: the movies, and the episodes of
    /// the series listed that are in the scope and match the search.
    pub(crate) shown: usize,
}

fn section_row(label: &str) -> CatalogRow {
    CatalogRow {
        kind: ROW_SECTION,
        record_key: Default::default(),
        title: label.into(),
        detail: Default::default(),
        imdb_url: Default::default(),
        link_label: Default::default(),
        menu_link: Default::default(),
        imdb_rating: Default::default(),
        watched: false,
        group_end: false,
        ..Default::default()
    }
}

/// "62 episodes · 12 watched" ("1 episode"; nothing about watching until an episode is watched).
fn episode_counts(total: usize, watched: usize) -> String {
    let mut facts = vec![if total == 1 {
        "1 episode".to_string()
    } else {
        format!("{total} episodes")
    }];
    if watched > 0 {
        facts.push(format!("{watched} watched"));
    }
    facts.join(" · ")
}

/// Put the position first so it remains readable when the list is narrow.
/// Watched changes only replace the counts, keeping the search caption.
pub(crate) fn series_detail(counts: &str, matched: &str) -> String {
    if matched.is_empty() {
        counts.to_owned()
    } else {
        format!("{matched}  ·  {counts}")
    }
}

/// What a series' row in the list says under its title, "62 episodes · 12 watched", and whether
/// every episode is watched, from all of the series' episodes in the library.
#[cfg(test)]
pub(crate) fn series_row_counts(
    episodes: &[(&String, &AxonCatalogRecord)],
    show_unmatched: bool,
) -> (String, bool) {
    format_series_counts(episodes, shelf::series_progress(episodes), show_unmatched)
}

pub(crate) fn format_series_counts(
    episodes: &[(&String, &AxonCatalogRecord)],
    progress: shelf::SeriesProgress,
    show_unmatched: bool,
) -> (String, bool) {
    let mut counts = if progress.clips_only() {
        let label = if progress.total == 1 {
            "extra"
        } else {
            "extras"
        };
        format!("{} {label}", progress.total)
    } else {
        let mut counts = episode_counts(progress.total, progress.watched);
        let extras = episodes.len() - progress.total;
        if extras > 0 {
            let label = if extras == 1 { "extra" } else { "extras" };
            counts.push_str(&format!(" · {extras} {label}"));
        }
        counts
    };
    if show_unmatched {
        let unmatched = episodes.iter().filter(|(_, row)| !row.has_match()).count();
        if unmatched > 0 {
            counts.push_str(&format!(" · {unmatched} unmatched"));
        }
    }
    (counts, progress.complete())
}

/// Count only the files visible together. A copy hidden by a filter or a
/// different season should not lengthen the surviving row's filename.
fn repeated_filenames<'a>(
    records: impl Iterator<Item = &'a AxonCatalogRecord>,
) -> HashSet<&'a str> {
    let mut seen = HashSet::new();
    records
        .map(AxonCatalogRecord::raw_filename)
        .filter(|name| !seen.insert(*name))
        .collect()
}

fn row_filename<'a>(
    record: &'a AxonCatalogRecord,
    key: &str,
    repeated: &HashSet<&str>,
) -> std::borrow::Cow<'a, str> {
    let filename = record.raw_filename();
    if key.contains('/') && repeated.contains(filename) {
        crate::Core::scanner::shown_key(key).into()
    } else {
        filename.into()
    }
}

fn file_description(record: &AxonCatalogRecord, filename: &str) -> SharedString {
    if crate::ViewModels::imdb_search::needs_fix(record) {
        format!("Use Fix Match · {filename}").into()
    } else if !record.has_match() && record.episode_numbers().is_some() {
        format!("Unmatched · {filename}").into()
    } else {
        filename.into()
    }
}

/// Converts the flat `.axn2` catalog into the sorted rows for Slint, for a scope (see [`Scope`]):
/// one genre of Movies or of Television, a search across the library, Unwatched, or Unmatched;
/// nothing until one is chosen. A series is listed, as the shelf shows its cover, when any of its
/// episodes is in the scope and matches the search, and its row describes the whole series
/// (every episode of it in the library), as its page does.
#[cfg(test)]
pub(crate) fn build_catalog_view(
    catalog: &AxonDirectoryCatalog,
    query: &str,
    scope: &Scope,
    sort_mode: SortMode,
) -> CatalogView {
    build_catalog_view_with_hidden(
        catalog,
        &BTreeMap::new(),
        &RatingNotes::default(),
        query,
        scope,
        sort_mode,
    )
}

pub(crate) fn build_catalog_view_with_hidden(
    catalog: &AxonDirectoryCatalog,
    hidden: &BTreeMap<String, AxonCatalogRecord>,
    notes: &RatingNotes,
    query: &str,
    scope: &Scope,
    sort_mode: SortMode,
) -> CatalogView {
    if *scope == Scope::Nothing {
        return CatalogView {
            rows: Vec::new(),
            index: HashMap::new(),
            shown: 0,
        };
    }
    let shelf::ProjectedTitles {
        films,
        series,
        order,
    } = shelf::project_titles(
        catalog,
        query,
        scope,
        shelf::TitleView::List,
        matches!(sort_mode, SortMode::TitleAsc | SortMode::TitleDesc),
    );
    let visible: Vec<_> = series
        .iter()
        .filter(|show| show.matches.count != 0)
        .collect();
    let shown = films.len() + visible.iter().map(|show| show.matches.count).sum::<usize>();
    let expanded = *scope == Scope::MissingRatings;
    // The ordinary list indexes all episodes under a show's heading.
    // Only the displayed files need entries in the missing-ratings list.
    let index_count = if expanded {
        shown
    } else {
        films.len()
            + visible
                .iter()
                .map(|show| show.episodes.len())
                .sum::<usize>()
    };
    let row_count = if expanded {
        visible.len() + shown
    } else {
        films.len() + visible.len() + 2
    };
    let mut rows = Vec::with_capacity(row_count);
    let mut index = HashMap::with_capacity(index_count);

    if !films.is_empty() {
        rows.push(section_row("MOVIES"));
        // Hidden films still affect how numbered files are grouped. Only the
        // visible ones can change the first title and disambiguate filenames.
        let mut items = Vec::with_capacity(films.len());
        parallel::project(
            films.iter(),
            128,
            |film| {
                let (series, part) = order
                    .get(film.key.as_str())
                    .map(|(name, part, _)| (name.as_str(), *part))
                    .unwrap_or_default();
                SortItem {
                    series,
                    title: &film.title_lower,
                    year: film.record.start_year_num(),
                    part,
                    rating: if sort_mode == SortMode::RatingHigh {
                        film.record.parsed_rating()
                    } else {
                        0.0
                    },
                }
            },
            |item| items.push(item),
        );

        // Resolve each collection's place once. Sorting moves references
        // and sort keys, never the finished rows or the model.
        let places = shelf::series_places(items.iter().copied());
        let mut movies: Vec<_> = films
            .iter()
            .zip(items)
            .map(|(film, item)| (film, SortPlace::of(&places, item)))
            .collect();
        parallel::sort_by(&mut movies, |(a, left), (b, right)| {
            shelf::compare_places(sort_mode, left, right).then_with(|| a.key.cmp(b.key))
        });
        let repeated = repeated_filenames(films.iter().map(|film| film.record));
        // CatalogRow contains only strings, integers and flags. Workers
        // prepare those values. The caller alone builds the row index.
        parallel::project(
            movies.into_iter(),
            64,
            |(film, place)| {
                let record = film.record;
                let (link, link_label) = record.primary_link();
                let filename = row_filename(record, film.key, &repeated);
                let row = CatalogRow {
                    kind: ROW_MOVIE,
                    record_key: film.key.as_str().into(),
                    title: film.label.as_str().into(),
                    tooltip: title_tooltip(
                        film.title,
                        place.year,
                        film.title == record.raw_filename(),
                    ),
                    detail: file_description(record, &filename),
                    imdb_url: link.into(),
                    link_label: link_label.into(),
                    menu_link: record.info_link().1.into(),
                    imdb_rating: crate::Core::scores::imdb_label(&record.details().imdb_rating)
                        .into(),
                    watched: record.is_watched(),
                    ..Default::default()
                };
                (film.key.clone(), row)
            },
            |(key, row)| {
                index.insert(key, rows.len());
                rows.push(row);
            },
        );
    }

    drop(films);
    drop(order);

    // A whole series contributes one sortable heading even when the
    // selected view will expand it into individual missing ratings.
    let mut shows = parallel::map_owned(visible, |show| {
        let (name, _, years) = show.heading;
        let rating = if sort_mode == SortMode::RatingHigh {
            shelf::series_sort_rating(show.episodes.iter().map(|(_, episode)| *episode))
        } else {
            0.0
        };
        (
            show,
            shelf::search_key(name),
            shelf::year_number(years),
            rating,
        )
    });
    let no_series = HashMap::new();
    parallel::sort_by(&mut shows, |(a, left, ay, ar), (b, right, by, br)| {
        let place = |title, year, rating| {
            SortPlace::of(
                &no_series,
                SortItem {
                    series: "",
                    title,
                    year,
                    part: None,
                    rating,
                },
            )
        };
        shelf::compare_places(sort_mode, &place(left, *ay, *ar), &place(right, *by, *br))
            .then_with(|| a.group.cmp(&b.group))
    });

    if expanded && !shows.is_empty() {
        let recoverable = visible_recoveries(catalog, hidden);
        // Never build a normal series row just to discard its counts and
        // links. Keep the missing-file selection local to each show.
        for batch in shows.chunks(256) {
            let groups = parallel::map(batch, |(show, _, year, _)| {
                let (name, from_file, years) = show.heading;
                let missing: Vec<_> = show
                    .episodes
                    .iter()
                    .copied()
                    .filter(|(_, row)| row.missing_episode_rating())
                    .collect();
                let header = format!(
                    "{}  ·  {} missing",
                    movie_display_title(name, years),
                    missing.len()
                );
                EpisodeGroup::new(
                    missing.into(),
                    title_tooltip(name, *year, from_file),
                    *year,
                    Some(header),
                )
            });
            append_episode_rows(&groups, &recoverable, notes, &mut rows, &mut index);
        }
    } else if !shows.is_empty() {
        rows.push(section_row("TELEVISION"));
        parallel::project(
            shows.iter(),
            64,
            |(show, _, year, _)| {
                let episodes = show.episodes.as_slice();
                let (show_name, from_file, years) = show.heading;
                let matched = shelf::episode_result_line(show.matches.target, episodes);
                let (mut counts, all_watched) = format_series_counts(
                    episodes,
                    show.progress,
                    matches!(scope, Scope::Unmatched),
                );
                if scope.names_next_episode() {
                    let next = shelf::episode_result_line(show.next, episodes);
                    if !next.is_empty() {
                        counts = format!("Next: {next}  ·  {counts}");
                    }
                }
                // Both links use the same verified page. Resolve it only once.
                let (page, open) = series_open_link(episodes.iter().map(|(_, record)| *record));
                let row = CatalogRow {
                    kind: ROW_SERIES,
                    record_key: shelf::series_cover_key(&show.group).into(),
                    title: movie_display_title(show_name, years).into(),
                    tooltip: title_tooltip(show_name, *year, from_file),
                    detail: series_detail(&counts, &matched).into(),
                    episode_label: matched.into(),
                    next_episode: scope.names_next_episode(),
                    imdb_url: page.into(),
                    link_label: models::SERIES_INFO.into(),
                    menu_link: open.into(),
                    watched: all_watched,
                    ..Default::default()
                };
                (episodes, row)
            },
            |(episodes, row)| {
                // Every episode points at its series' row for in-place updates.
                for (key, _) in episodes {
                    index.insert((*key).clone(), rows.len());
                }
                rows.push(row);
            },
        );
    }

    CatalogView { rows, index, shown }
}

/// A season tab or one show's missing files. Each group has its own
/// duplicate filenames, last row and fallback tooltip.
pub(crate) struct EpisodeGroup<'a> {
    // A season is already a contiguous slice of the open show's rows.
    // Only the missing-ratings list needs to own a filtered selection.
    listed: std::borrow::Cow<'a, [(&'a String, &'a AxonCatalogRecord)]>,
    repeated: HashSet<&'a str>,
    tooltip: SharedString,
    year: u32,
    header: Option<String>,
}

impl<'a> EpisodeGroup<'a> {
    pub(crate) fn new(
        listed: std::borrow::Cow<'a, [(&'a String, &'a AxonCatalogRecord)]>,
        tooltip: SharedString,
        year: u32,
        header: Option<String>,
    ) -> Self {
        let repeated = repeated_filenames(listed.iter().map(|(_, record)| *record));
        Self {
            listed,
            repeated,
            tooltip,
            year,
            header,
        }
    }
}

// Only a matched gap that cannot already be checked needs evidence from
// other seasons. Resolve it on the caller, after the projection has released
// its helpers. All groups in one view share the same complete conflict check.
pub(crate) fn visible_recoveries<'a>(
    catalog: &'a AxonDirectoryCatalog,
    hidden: &'a BTreeMap<String, AxonCatalogRecord>,
) -> impl Fn(&str) -> bool + 'a {
    let recovered =
        std::cell::LazyCell::new(move || crate::Core::merge::rating_recoveries(catalog, hidden));
    move |key| recovered.contains_key(key)
}

pub(crate) fn append_episode_rows(
    groups: &[EpisodeGroup<'_>],
    recoverable: &impl Fn(&str) -> bool,
    notes: &RatingNotes,
    rows: &mut Vec<CatalogRow>,
    index: &mut HashMap<String, usize>,
) -> RatingGaps {
    let mut gaps = RatingGaps::default();
    // Flatten before scheduling so both many short shows and a single
    // long season can use helpers. Publish each heading at its first row.
    let entries = groups.iter().flat_map(|group| {
        group
            .listed
            .iter()
            .copied()
            .enumerate()
            .map(move |(position, (key, record))| (group, position, key, record))
    });
    parallel::project(
        entries,
        64,
        |(group, position, key, record)| {
            let action = rating_action(record, false);
            let pending = (matches!(
                action,
                Some(RatingAction::FixMatch | RatingAction::FindMatch)
            ) && record.has_match())
            .then_some((record, &group.repeated));
            let row = episode_row(
                key,
                record,
                &group.repeated,
                position + 1 == group.listed.len(),
                (&group.tooltip, group.year),
                action,
                notes,
            );
            let header = if position == 0 {
                group.header.as_deref()
            } else {
                None
            };
            (header, key.clone(), action, pending, row)
        },
        |(header, key, mut action, pending, mut row)| {
            if let Some((record, repeated)) = pending
                && recoverable(&key)
            {
                action = Some(RatingAction::Check);
                row.detail = row_filename(record, &key, repeated).as_ref().into();
                row.rating_note = notes.reason(&key, record).unwrap_or_default().into();
            }
            if let Some(label) = header {
                rows.push(section_row(label));
            }
            gaps.observe(action);
            index.insert(key, rows.len());
            rows.push(row);
        },
    );
    gaps
}

fn episode_row(
    key: &str,
    record: &AxonCatalogRecord,
    repeated: &HashSet<&str>,
    group_end: bool,
    show: (&SharedString, u32),
    action: Option<RatingAction>,
    notes: &RatingNotes,
) -> CatalogRow {
    let AxonCatalogRecord::TvSeriesEpisode {
        episode_name,
        season_number,
        episode_number,
        watched,
        details,
        ..
    } = record
    else {
        unreachable!("episode rows require episode records");
    };
    // The episode's own page, for its context menu's link, named as its info page names it
    // ("Open on TVDb"); its row's Episode Info opens its info page, so it has no link button.
    let (page, page_label) = record.info_link();
    let filename = row_filename(record, key, repeated);
    // Reserve the local position separately. The title and filename may
    // be elided, particularly when the panel shares room with a poster.
    let position = models::episode_position(*season_number, *episode_number);
    let label = models::episode_title(episode_name)
        .filter(|name| !name.eq_ignore_ascii_case(&position))
        .unwrap_or("");
    CatalogRow {
        kind: ROW_EPISODE,
        record_key: key.into(),
        title: episode_display_line(episode_name, *season_number, *episode_number).into(),
        tooltip: episode_tooltip(episode_name, show),
        episode_position: position.into(),
        episode_label: label.into(),
        next_episode: false,
        rating_note: if action == Some(RatingAction::Check) {
            notes.reason(key, record).unwrap_or_default().into()
        } else {
            SharedString::default()
        },
        detail: match action {
            Some(RatingAction::FixMatch) => format!("Use Fix Match · {filename}").into(),
            Some(RatingAction::FindMatch) => format!("Unmatched · {filename}").into(),
            Some(RatingAction::Check) => filename.as_ref().into(),
            None => file_description(record, &filename),
        },
        imdb_url: page.into(),
        link_label: SharedString::default(),
        menu_link: page_label.into(),
        imdb_rating: crate::Core::scores::imdb_label(&details.imdb_rating).into(),
        watched: *watched,
        group_end,
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::Core::{
        fixtures::{catalog, episode, movie, movie_genre, tv_genre, with_entry},
        shelf::totals::compute_library_stats,
    };

    pub(crate) fn kinds(view: &CatalogView) -> Vec<i32> {
        view.rows.iter().map(|r| r.kind).collect()
    }

    pub(crate) fn check_tv_search(catalog: &AxonDirectoryCatalog, query: &str, expected: usize) {
        let scope = Scope::Everything;
        let list = build_catalog_view(catalog, query, &scope, SortMode::TitleAsc);
        let shelf = shelf::build_shelf_view(catalog, query, &scope, SortMode::TitleAsc);
        assert_eq!((list.shown, shelf.shown), (expected, expected), "{query}");
        if expected == 0 {
            assert!(list.rows.is_empty(), "{query}");
            assert!(
                shelf::next_to_watch(catalog, query, &scope).is_empty(),
                "{query}"
            );
        }
    }

    #[test]
    fn decomposed_accents_find_the_same_titles_and_genre_without_rewriting_them() {
        let mut catalog = AxonDirectoryCatalog::default();
        let decomposed = "Cafe\u{301}";
        for (key, title, genre) in [
            ("a.mkv", decomposed, "E\u{301}pope\u{301}e"),
            ("b.mkv", "Café", "Épopée"),
        ] {
            let mut film = movie(title, "2020", "", false);
            film.set_shelf_genre(genre.into());
            catalog.entries.insert(key.into(), film);
        }
        let sidebar = shelf::sidebar_genres(&catalog, 0);
        assert_eq!(sidebar.all.movies.len(), 1);
        assert_eq!(sidebar.all.movies[0].1, 2);
        for query in ["CAFÉ", decomposed, "épopée"] {
            let scope = movie_genre("Épopée");
            let rows = build_catalog_view(&catalog, query, &scope, SortMode::TitleAsc);
            let covers = shelf::build_shelf_view(&catalog, query, &scope, SortMode::TitleAsc);
            assert_eq!((rows.shown, covers.shown), (2, 2));
            assert_eq!(covers.sections[0].shelves[0].covers[0].title, decomposed);
            assert_eq!(rows.rows[2].title.as_str(), "Café (2020)");
        }
        assert!(!shelf::same_genre("Épopée", "Epopee"));
    }

    #[test]
    fn full_case_folding_keeps_numbered_movies_together_across_search_and_surprise_me() {
        let mut catalog = AxonDirectoryCatalog::default();
        for (key, title, year) in [
            ("Straße.1.mkv", "Straße", "2020"),
            ("STRASSE.2.mkv", "STRASSE", "1990"),
        ] {
            let mut film = movie(title, year, "", false);
            film.set_raw_filename(key.into());
            catalog.entries.insert(key.into(), film);
        }
        let scope = Scope::Everything;
        for query in ["Straße", "STRASSE"] {
            let list = build_catalog_view(&catalog, query, &scope, SortMode::TitleAsc);
            let covers = shelf::build_shelf_view(&catalog, query, &scope, SortMode::TitleDesc);
            assert_eq!((list.shown, covers.shown), (2, 2));
            assert_eq!(list.rows[1].title.as_str(), "Straße (2020)");
            assert_eq!(covers.sections[0].shelves[0].covers[0].title, "Straße");
            assert_eq!(
                shelf::next_to_watch(&catalog, query, &scope),
                [shelf::NextUp::Movie("Straße.1.mkv".into())]
            );
        }
    }

    #[test]
    fn hidden_movies_keep_their_influence_on_collection_membership_and_order() {
        let scope = Scope::AllMovies {
            filter: shelf::BrowseFilter::Unwatched,
        };
        for (first, second, hidden, expected) in [
            // The unnumbered film keeps the collection in release order.
            ("a/Saga.1.mkv", "b/Saga.2.mkv", "extra.mkv", "b/Saga.2.mkv"),
            // The hidden sibling keeps part two in the file series, separate from the extra.
            ("a/Saga.2.mkv", "extra.mkv", "a/Saga.1.mkv", "a/Saga.2.mkv"),
        ] {
            let mut catalog = AxonDirectoryCatalog::default();
            for (key, title, year, watched) in [
                (first, "Alpha", "2020", false),
                (second, "Zulu", "1990", false),
                (hidden, "Hidden", "2010", true),
            ] {
                let mut record = movie(title, year, "7.0", watched);
                record.set_collection("42", "Saga", 1);
                record.set_raw_filename(key.rsplit('/').next().unwrap().to_string());
                catalog.entries.insert(key.into(), record);
            }
            let list = build_catalog_view(&catalog, "", &scope, SortMode::TitleAsc);
            let shelves = shelf::build_shelf_view(&catalog, "", &scope, SortMode::TitleAsc);
            let covers = &shelves.sections[0].shelves[0].covers;
            assert_eq!(list.shown, 2);
            assert_eq!(covers.len(), 2);
            assert_eq!(list.rows[1].record_key.as_str(), expected);
            assert_eq!(covers[0].key, shelf::movie_cover_key(expected));
            let lineups = shelf::movie_series_lineups(&catalog);
            if hidden == "extra.mkv" {
                assert_eq!(lineups["42"], [second, hidden, first]);
            } else {
                assert_eq!(lineups["42"], [second]);
                assert!(lineups.values().any(|keys| *keys == [hidden, first]));
            }
        }
    }

    #[test]
    fn year_sort_ignores_padding_in_movie_metadata() {
        let mut catalog = AxonDirectoryCatalog::default();
        catalog
            .entries
            .insert("a".into(), movie("Alpha", " 2021 ", "", false));
        catalog
            .entries
            .insert("b".into(), movie("Beta", "1990", "", false));
        let list = build_catalog_view(&catalog, "", &Scope::Everything, SortMode::YearOldest);
        let shelves =
            shelf::build_shelf_view(&catalog, "", &Scope::Everything, SortMode::YearOldest);
        assert_eq!(list.rows[1].record_key.as_str(), "b");
        assert_eq!(shelves.sections[0].shelves[0].covers[0].title, "Beta");
    }

    #[test]
    fn watch_filters_use_visible_genre_labels_and_count_titles_and_videos_separately() {
        use crate::Core::shelf::BrowseFilter;
        let mut catalog = catalog();
        catalog
            .entries
            .insert("other.mkv".into(), episode("tt1000002", "2023", 1, 1));
        catalog
            .entries
            .get_mut("s1e1.mkv")
            .unwrap()
            .set_watched(true);
        for (key, record) in &mut catalog.entries {
            let genre = match key.as_str() {
                "b.mkv" | "other.mkv" => "Épopée",
                _ => "épopée",
            };
            record.set_shelf_genre(genre.into());
        }

        let sidebar = shelf::sidebar_genres(&catalog, 0);
        // Each tuple gives the visible spelling, title count and matching video count.
        // Only the partly watched series is represented under both TV filters.
        for (filter, movies, shows) in [
            (BrowseFilter::Any, ("Épopée", 2, 2), ("Épopée", 2, 3)),
            (BrowseFilter::Unwatched, ("épopée", 1, 1), ("Épopée", 2, 2)),
            (BrowseFilter::Watched, ("Épopée", 1, 1), ("épopée", 1, 1)),
        ] {
            let counts = sidebar.of(filter);
            for (scope, labels, (name, titles, videos)) in [
                (Scope::AllMovies { filter }, &counts.movies, movies),
                (Scope::AllTv { filter }, &counts.television, shows),
            ] {
                let list = build_catalog_view(&catalog, "", &scope, SortMode::TitleAsc);
                let covers = shelf::build_shelf_view(&catalog, "", &scope, SortMode::TitleAsc);
                assert_eq!(labels, &[(name.to_owned(), titles)], "{scope:?}");
                assert_eq!(covers.sections[0].shelves[0].genre, name);
                assert_eq!(covers.sections[0].cover_count(), titles);
                assert_eq!(list.rows.len(), titles + 1); // One section heading.
                assert_eq!((list.shown, covers.shown), (videos, videos));
            }
        }
    }

    #[test]
    fn recently_added_keeps_movies_and_shows_with_the_same_genre_separate() {
        let mut cat = catalog();
        let now = 1_800_000_000;
        for (key, record) in &mut cat.entries {
            record.set_added_unix_secs(now);
            record.set_shelf_genre(if key == "b.mkv" { "Comedy" } else { "Drama" }.into());
        }
        let groups = shelf::sidebar_genres(&cat, now);
        assert_eq!(
            groups.recent.movies,
            [("Comedy".into(), 1), ("Drama".into(), 1)]
        );
        assert_eq!(groups.recent.television, [("Drama".into(), 1)]);
        for sort in (0..=4).map(SortMode::from_index) {
            for (tab, genre, films, shows, videos) in [
                (5, "", 2, 0, 2),
                (6, "", 0, 1, 2),
                (1, "Drama", 1, 0, 1),
                (2, "Drama", 0, 1, 2),
                (1, "Comedy", 1, 0, 1),
                (2, "Comedy", 0, 0, 0),
            ] {
                let scope = Scope::from_ui(tab, genre, 3, "", now);
                let list = build_catalog_view(&cat, "", &scope, sort);
                let covers = shelf::build_shelf_view(&cat, "", &scope, sort);
                assert_eq!(
                    list.rows.iter().filter(|r| r.kind == ROW_SERIES).count(),
                    shows
                );
                assert_eq!(
                    list.rows.iter().filter(|r| r.kind == ROW_MOVIE).count(),
                    films
                );
                assert_eq!((list.shown, covers.shown), (videos, videos));
                let visible: Vec<_> = covers
                    .sections
                    .iter()
                    .flat_map(|group| &group.shelves)
                    .flat_map(|item| &item.covers)
                    .collect();
                assert_eq!(visible.len(), films + shows);
                assert_eq!(visible.iter().filter(|c| c.is_series).count(), shows);
            }
        }
    }

    #[test]
    fn recently_added_uses_the_full_series_genre_and_the_visible_spelling() {
        let mut cat = catalog();
        let now = 1_800_000_000;
        for (key, item) in &mut cat.entries {
            let old = matches!(key.as_str(), "s1e1.mkv" | "b.mkv");
            item.set_added_unix_secs(if old {
                now - shelf::RECENTLY_ADDED_SECS - 1
            } else {
                now
            });
            match key.as_str() {
                "s1e1.mkv" => item.set_shelf_genre("Mystery".into()),
                "a.mkv" => item.set_shelf_genre("épopée".into()),
                "b.mkv" => item.set_shelf_genre("Épopée".into()),
                _ => {}
            }
        }
        let groups = shelf::sidebar_genres(&cat, now);
        assert_eq!(groups.recent.movies, [("épopée".into(), 1)]);
        assert_eq!(groups.recent.television, [("Mystery".into(), 1)]);
        let scope = Scope::from_ui(2, "Mystery", 3, "", now);
        let list = build_catalog_view(&cat, "", &scope, SortMode::TitleAsc);
        let covers = shelf::build_shelf_view(&cat, "", &scope, SortMode::TitleAsc);
        assert_eq!((list.shown, covers.shown), (1, 1));
        // Only episode two is recent. Its caption identifies the result,
        // while the count and manual genre still describe the whole show.
        assert_eq!(
            list.rows[1].detail.as_str(),
            "S01E02 · Episode 2  ·  2 episodes"
        );
        assert_eq!(
            covers.sections[0].shelves[0].covers[0].next,
            "S01E02 · Episode 2"
        );
        assert_eq!(covers.sections[0].shelves[0].genre, "Mystery");
        assert_eq!(covers.sections[0].cover_count(), 1);
        let search = Scope::from_ui(2, "Mystery", 3, "Beta", now);
        let results = build_catalog_view(&cat, "Beta", &search, SortMode::TitleAsc);
        assert!(results.index.contains_key("b.mkv"));
    }

    #[test]
    fn recently_added_refreshes_lists_and_shelves_even_when_the_title_count_is_unchanged() {
        let mut catalog = catalog();
        let now = 1_800_000_000;
        let span = shelf::RECENTLY_ADDED_SECS;
        for (key, added) in [
            ("a.mkv", now + 2),
            ("s1e1.mkv", now - span),
            ("s1e2.mkv", now),
        ] {
            catalog
                .entries
                .get_mut(key)
                .unwrap()
                .set_added_unix_secs(added);
        }
        let mut window = shelf::sidebar_genres(&catalog, now).window;
        for (time, movies, episodes) in [
            (now, 0, 2),
            // One episode expires, but the other still keeps the series visible.
            (now + 1, 0, 1),
            (now + 2, 1, 1),
            (now + span + 1, 1, 0),
            (now + span + 3, 0, 0),
            // A clock correction brings the series back and hides the future movie.
            (now + 1, 0, 1),
        ] {
            assert_eq!(window.needs_refresh(time), time != now);
            let sidebar = shelf::sidebar_genres(&catalog, time);
            window = sidebar.window;
            assert!(!window.needs_refresh(time));
            let shows = usize::from(episodes > 0);
            assert_eq!(shelf::GenreCounts::total(&sidebar.recent.movies), movies);
            assert_eq!(shelf::GenreCounts::total(&sidebar.recent.television), shows);
            for (tab, videos, titles) in [(5, movies, movies), (6, episodes, shows)] {
                let scope = Scope::from_ui(tab, "", 3, "", time);
                let list = build_catalog_view(&catalog, "", &scope, SortMode::TitleAsc);
                let covers = shelf::build_shelf_view(&catalog, "", &scope, SortMode::TitleAsc);
                assert_eq!((list.shown, covers.shown), (videos, videos));
                assert_eq!(list.rows.len(), titles * 2);
                assert_eq!(covers.sections.len(), titles);
                let movie_visible = tab == 5 && movies != 0;
                assert_eq!(list.index.contains_key("a.mkv"), movie_visible);
                assert!(!list.index.contains_key("b.mkv"));
                assert_eq!(
                    shelf::next_to_watch(&catalog, "", &scope)
                        .contains(&shelf::NextUp::Movie("a.mkv".into())),
                    movie_visible
                );
            }
        }
    }

    #[test]
    fn large_lists_keep_rating_ties_copy_labels_and_indexes_across_windows() {
        crate::Core::resources::worker_limit();
        let mut library = AxonDirectoryCatalog::default();
        let count = parallel::ROW_BATCH + 7;
        for n in 0..count {
            let rating = if n % 2 == 0 { "7.5" } else { "9.1" };
            library.entries.insert(
                format!("Copy {n:05}/Example.mkv"),
                movie("Example", "2012", rating, n % 3 == 0),
            );
        }
        let view = build_catalog_view(&library, "", &Scope::Everything, SortMode::RatingHigh);
        assert_eq!(
            (view.shown, view.index.len(), view.rows.len()),
            (count, count, count + 1)
        );
        let expected = (1..count).step_by(2).chain((0..count).step_by(2));
        for (i, n) in expected.enumerate() {
            let key = format!("Copy {n:05}/Example.mkv");
            let row = &view.rows[i + 1];
            assert_eq!(view.index[&key], i + 1);
            assert_eq!(row.record_key.as_str(), key);
            assert_eq!(row.detail.as_str(), crate::Core::scanner::shown_key(&key));
            assert_eq!(row.tooltip.as_str(), "Example (2012)");
            assert_eq!(row.watched, n % 3 == 0);
        }
    }

    #[test]
    fn rows_are_sections_then_movies_then_one_row_per_series() {
        let view = build_catalog_view(&catalog(), "", &Scope::Everything, SortMode::TitleAsc);
        assert_eq!(
            kinds(&view),
            vec![ROW_SECTION, ROW_MOVIE, ROW_MOVIE, ROW_SECTION, ROW_SERIES]
        );
        assert_eq!(view.rows[0].title.as_str(), "MOVIES");
        assert_eq!(view.rows[1].title.as_str(), "Alpha (1999)");
        assert_eq!(view.rows[3].title.as_str(), "TELEVISION");
        // The series alone, not its seasons or episodes: its name and years, its episodes and
        // how many are watched, the page its Episodes button opens, and its link.
        let show = &view.rows[4];
        assert_eq!(show.title.as_str(), "Show (2019 - Present)");
        assert_eq!(show.detail.as_str(), "2 episodes");
        assert_eq!(show.record_key.as_str(), "/@series:id:tt1000001");
        assert_eq!(
            show.imdb_url.as_str(),
            "https://www.imdb.com/title/tt1000001/"
        );
        assert_eq!(show.link_label.as_str(), "Series Info");
        assert!(!show.watched);
        // Both movies and both episodes are on show.
        assert_eq!(view.shown, 4);
    }

    #[test]
    fn a_series_row_describes_the_whole_series() {
        let mut catalog = catalog();
        catalog
            .entries
            .get_mut("s1e1.mkv")
            .unwrap()
            .set_watched(true);
        let unwatched = Scope::TvGenre {
            genre: "Unsorted".into(),
            filter: shelf::BrowseFilter::Unwatched,
        };
        // Under Unwatched, the series is listed for its episode still to watch, and its row
        // counts every episode, as its cover and page do.
        let view = build_catalog_view(&catalog, "", &unwatched, SortMode::TitleAsc);
        assert_eq!(kinds(&view), vec![ROW_SECTION, ROW_SERIES]);
        assert_eq!(
            view.rows[1].detail.as_str(),
            "S01E02 · Episode 2  ·  2 episodes · 1 watched"
        );
        assert!(!view.rows[1].watched);
        assert_eq!(view.shown, 1);
        // Under Watched, it is listed for its episode watched, its row counting every episode.
        let watched = Scope::TvGenre {
            genre: "Unsorted".into(),
            filter: shelf::BrowseFilter::Watched,
        };
        let seen = build_catalog_view(&catalog, "", &watched, SortMode::TitleAsc);
        assert_eq!(kinds(&seen), vec![ROW_SECTION, ROW_SERIES]);
        assert_eq!(
            seen.rows[1].detail.as_str(),
            "S01E01 · Episode 1  ·  2 episodes · 1 watched"
        );
        assert_eq!(seen.shown, 1);
        // Every episode watched: the row says so, and Unwatched no longer lists the series.
        catalog
            .entries
            .get_mut("s1e2.mkv")
            .unwrap()
            .set_watched(true);
        let all = build_catalog_view(&catalog, "", &tv_genre("Unsorted"), SortMode::TitleAsc);
        assert_eq!(all.rows[1].detail.as_str(), "2 episodes · 2 watched");
        assert!(all.rows[1].watched);
        assert!(
            build_catalog_view(&catalog, "", &unwatched, SortMode::TitleAsc)
                .rows
                .is_empty()
        );
        // A search that finds one episode lists its series, counting that episode.
        let found = build_catalog_view(
            &catalog,
            "Show.S01E02.mkv",
            &Scope::Everything,
            SortMode::TitleAsc,
        );
        assert_eq!(kinds(&found), vec![ROW_SECTION, ROW_SERIES]);
        assert_eq!(
            found.rows[1].detail.as_str(),
            "S01E02 · Episode 2  ·  2 episodes · 2 watched"
        );
        assert_eq!(found.shown, 1);
        // One episode, with its year: "1 episode".
        let mut single = AxonDirectoryCatalog::default();
        single
            .entries
            .insert("x.mkv".into(), episode("tt2000002", "2020", 1, 1));
        let view = build_catalog_view(&single, "", &tv_genre("Unsorted"), SortMode::TitleAsc);
        assert_eq!(view.rows[1].title.as_str(), "Show (2020)");
        assert_eq!(view.rows[1].detail.as_str(), "1 episode");
        // No episode knows its years (an unidentified show): its name alone, as on its page.
        let mut unknown = AxonDirectoryCatalog::default();
        for (key, years) in [("u1.mkv", "Unknown"), ("u2.mkv", "")] {
            unknown
                .entries
                .insert(key.into(), episode("tt3000003", years, 1, 1));
        }
        let view = build_catalog_view(&unknown, "", &tv_genre("Unsorted"), SortMode::TitleAsc);
        assert_eq!(view.rows[1].title.as_str(), "Show");
    }

    #[test]
    fn search_finds_chosen_genres_and_preserves_provider_genres_in_both_views() {
        let mut catalog = catalog();
        catalog
            .entries
            .get_mut("a.mkv")
            .unwrap()
            .set_shelf_genre("Mystery".into());
        // Only one of these two episodes has a shelf choice.
        let second = catalog.entries.get_mut("s1e2.mkv").unwrap();
        second.set_shelf_genre("Mystery".into());
        second.set_watched(true);
        let seen = Scope::AllTv {
            filter: shelf::BrowseFilter::Watched,
        };
        let left = Scope::AllTv {
            filter: shelf::BrowseFilter::Unwatched,
        };
        for (query, scope, expected) in [
            (" MYSTery ", Scope::Everything, 3),
            ("Drama", Scope::Everything, 2),
            ("myst", seen, 1),
            ("myst", left, 1),
        ] {
            let list = build_catalog_view(&catalog, query, &scope, SortMode::TitleAsc);
            let covers = shelf::build_shelf_view(&catalog, query, &scope, SortMode::TitleAsc);
            assert_eq!(list.shown, expected, "{query} {scope:?}");
            assert_eq!(covers.shown, expected, "{query} {scope:?}");
        }
        let next = shelf::next_to_watch(&catalog, "mystery", &Scope::Everything);
        assert_eq!(
            next,
            [
                shelf::NextUp::Movie("a.mkv".into()),
                shelf::NextUp::Episode {
                    series: "id:tt1000001".into(),
                    episode: "s1e1.mkv".into(),
                },
            ]
        );
    }

    #[test]
    fn search_matches_greek_sigma_at_word_and_query_boundaries_in_both_views() {
        let mut catalog = catalog();
        let mut film = movie("ΟΣΚΑΡ", "2022", "", false);
        film.set_raw_filename("a.mkv".into());
        catalog.entries.insert("a.mkv".into(), film);
        for record in catalog.entries.values_mut() {
            if let AxonCatalogRecord::TvSeriesEpisode {
                show_name,
                episode_name,
                episode_number,
                ..
            } = record
            {
                *show_name = "ΚΑΣΤΡΟ".into();
                if *episode_number == 1 {
                    *episode_name = "ΤΕΛΟΣ".into();
                }
            }
        }
        for (query, expected) in [
            ("ΟΣ", 2),
            ("οσ", 2),
            ("ος", 2),
            ("ΚΑΣ", 2),
            ("οςκ", 1),
            ("τελοσ", 1),
            ("ΟΣΧ", 0),
        ] {
            let list = build_catalog_view(&catalog, query, &Scope::Everything, SortMode::TitleAsc);
            let shelf =
                shelf::build_shelf_view(&catalog, query, &Scope::Everything, SortMode::TitleAsc);
            assert_eq!((list.shown, shelf.shown), (expected, expected), "{query}");
        }
    }

    #[test]
    fn a_search_finds_the_same_videos_whatever_the_case_of_its_letters() {
        let mut catalog = catalog();
        // Titles whose capitals spell their letters differently: accents, ß as SS, final sigma.
        for (key, title) in [
            ("c.mkv", "Éclat de rire"),
            ("d.mkv", "Die Straße"),
            ("e.mkv", "Ὀδύσσεια"),
        ] {
            catalog
                .entries
                .insert(key.into(), movie(title, "2010", "", false));
        }
        for record in catalog.entries.values_mut() {
            if let AxonCatalogRecord::TvSeriesEpisode {
                show_name,
                episode_name,
                episode_number,
                ..
            } = record
            {
                *show_name = "Northern Lights".into();
                *episode_name = if *episode_number == 1 {
                    "Ἰθάκη".into()
                } else {
                    "The Long Night".into()
                };
            }
        }
        // Every title, show and episode name is found, and so is every file by its name.
        let mut texts = std::collections::BTreeSet::new();
        for record in catalog.entries.values() {
            texts.insert(record.raw_filename().to_owned());
            match record {
                AxonCatalogRecord::Movie { title, .. } => {
                    texts.insert(title.clone());
                }
                AxonCatalogRecord::TvSeriesEpisode {
                    show_name,
                    episode_name,
                    ..
                } => {
                    texts.insert(show_name.clone());
                    texts.insert(episode_name.clone());
                }
            }
        }
        let found = |query: &str| {
            let list = build_catalog_view(&catalog, query, &Scope::Everything, SortMode::TitleAsc);
            let shelf =
                shelf::build_shelf_view(&catalog, query, &Scope::Everything, SortMode::TitleAsc);
            let keys: Vec<String> = list
                .rows
                .iter()
                .map(|row| row.record_key.to_string())
                .collect();
            (keys, shelf.shown)
        };
        for text in texts {
            let spelt = found(&text);
            assert!(spelt.1 > 0, "{text}");
            for variant in shelf::case_variants(&text) {
                assert_eq!(found(&variant), spelt, "{text} searched as {variant}");
            }
        }
    }

    #[test]
    fn greek_title_variants_follow_release_order_and_share_a_numbered_lineup() {
        let mut catalog = with_entry("old", movie("χοροσ", "1980", "", false));
        catalog
            .entries
            .insert("new".into(), movie("ΧΟΡΟΣ", "2020", "", false));
        for sort in [SortMode::TitleAsc, SortMode::TitleDesc] {
            let list = build_catalog_view(&catalog, "χορος", &Scope::Everything, sort);
            let shelf = shelf::build_shelf_view(&catalog, "χορος", &Scope::Everything, sort);
            assert_eq!(list.rows[1].record_key.as_str(), "old");
            assert_eq!(shelf.sections[0].shelves[0].covers[0].caption, "1980");
        }

        let first = "ΧΟΡΟΣ.1.mkv";
        let second = "χοροσ.2.mkv";
        let mut numbered = AxonDirectoryCatalog::default();
        for (key, title, year) in [(first, "Zulu", "2020"), (second, "Alpha", "1980")] {
            let mut film = movie(title, year, "", false);
            film.set_raw_filename(key.into());
            numbered.entries.insert(key.into(), film);
        }
        assert_eq!(
            shelf::next_to_watch(&numbered, "χορος", &Scope::Everything),
            [shelf::NextUp::Movie(first.into())],
        );
    }

    #[test]
    fn title_apostrophes_keep_episode_actions_and_filenames_distinct() {
        let mut cat = AxonDirectoryCatalog::default();
        let series = "id:tt1000001";
        let first = "Schitt's.Creek.S01E01.mkv";
        let second = "Schitt's.Creek.S01E02.mkv";
        for (file, n, title) in [
            (first, 1, "It's a Party Again"),
            (second, 2, "It’s a Party"),
        ] {
            let mut record = episode("tt1000001", "2015 - 2020", 1, n);
            if let AxonCatalogRecord::TvSeriesEpisode {
                show_name,
                episode_name,
                ..
            } = &mut record
            {
                *show_name = "Schitt's Creek".into();
                *episode_name = title.into();
            }
            record.set_raw_filename(file.into());
            cat.entries.insert(file.into(), record);
        }
        let scope = Scope::Everything;
        for term in [
            "Schitt’s Creek",
            "SCHITT’S CREEK (2015)",
            "Schitt’s Creek (2015 - 2020)",
        ] {
            check_tv_search(&cat, term, 2);
            assert_eq!(
                shelf::landing::series_action_target(&cat, series, &scope, term),
                Ok(None)
            );
        }
        for term in ["It's a Party", "It’s a Party"] {
            check_tv_search(&cat, term, 2);
            assert_eq!(
                shelf::landing::series_action_target(&cat, series, &scope, term),
                Ok(Some(second))
            );
            assert_eq!(
                shelf::next_to_watch(&cat, term, &scope)[0].video_key(),
                second
            );
        }
        check_tv_search(&cat, first, 1);
        check_tv_search(&cat, "Schitt’s.Creek.S01E01.mkv", 0);
        check_tv_search(&cat, "S01E01", 0);
        let film = with_entry("Film.mkv", movie("Ocean’s Eleven", "2001", "", false));
        check_tv_search(&film, "Ocean's Eleven (2001)", 1);
    }

    #[test]
    fn shelf_and_list_ignore_episode_numbers_in_labels_and_filenames() {
        let mut catalog = AxonDirectoryCatalog::default();
        for (key, show, name, season, id) in [
            (
                "Signal.Ridge.S02E05.mkv",
                "Signal Ridge",
                "North Shore",
                Some(2),
                "tt1000001",
            ),
            (
                "The.Valley.02x05.mkv",
                "The Valley",
                "The Crossing",
                Some(2),
                "tt1000002",
            ),
            (
                "Signal.Ridge.S00E05.mkv",
                "Signal Ridge",
                "Retrospective",
                Some(0),
                "tt1000001",
            ),
            (
                "The.Valley.Finale.mkv",
                "The Valley",
                "Finale",
                None,
                "tt1000002",
            ),
            // The first filename supplies the display name for this untitled series.
            ("S2E5.mkv", "", "Under the Ice", Some(2), "tt1000003"),
        ] {
            let mut record = episode(id, "2020", 2, 5);
            if let AxonCatalogRecord::TvSeriesEpisode {
                show_name,
                episode_name,
                season_number,
                raw_filename,
                ..
            } = &mut record
            {
                *show_name = show.into();
                *episode_name = name.into();
                *season_number = season;
                *raw_filename = key.into();
            }
            catalog.entries.insert(key.into(), record);
        }
        for query in [
            "5",
            "05",
            "Episode 5",
            "S2E5",
            "S02E05",
            "s02e5",
            "2x5",
            "2x05",
            "02X05",
            "S2 E5",
            "Season 2 Episode 5",
            "S00E05",
            "Signal Ridge - S2E5",
            "02x05 The Valley",
            "Signal Ridge S2E5 North Shore",
            "North Shore · S02E05",
        ] {
            check_tv_search(&catalog, query, 0);
        }
        for (query, count) in [
            ("Signal Ridge", 2),
            ("The Valley", 2),
            ("north sho", 1),
            ("Finale", 1),
            ("Signal.Ridge.S02E05.mkv", 1),
            ("The.Valley.02x05.mkv", 1),
            ("S2E5.mkv", 1),
        ] {
            check_tv_search(&catalog, query, count);
        }
        let group = "id:tt1000001";
        for query in ["S02E05", "5", "North Shore · S02E05"] {
            assert!(
                shelf::landing::series_action_target(&catalog, group, &Scope::Everything, query)
                    .is_err()
            );
            assert_eq!(
                shelf::landing::series_landing(&catalog, group, &Scope::Everything, query),
                (String::new(), None)
            );
        }
    }

    #[test]
    fn shelf_and_list_ignore_episode_ranges_and_release_markers_inside_filenames() {
        for marker in [
            "S01E05-S01E06",
            "Ep02v2",
            "S2 x E05",
            "3 of 11",
            "Episodes 5-6",
            "Season S02",
        ] {
            let mut cat = AxonDirectoryCatalog::default();
            for (show, id) in [("Ridge", "tt1000001"), ("Valley", "tt1000002")] {
                let key = format!("{show}.{marker}.mkv");
                let mut row = episode(id, "", 2, 5);
                if let AxonCatalogRecord::TvSeriesEpisode { show_name, .. } = &mut row {
                    *show_name = show.into();
                }
                row.set_raw_filename(key.clone());
                cat.entries.insert(key, row);
            }
            check_tv_search(&cat, marker, 0);
            let filename = format!("Ridge.{marker}.mkv");
            check_tv_search(&cat, &filename, 1);
            assert_eq!(
                shelf::landing::series_action_target(
                    &cat,
                    "id:tt1000001",
                    &Scope::Everything,
                    &filename
                ),
                Ok(Some(filename.as_str()))
            );
        }
    }

    #[test]
    fn a_numbered_filename_must_match_the_whole_tv_filename_in_both_views() {
        let mut cat = AxonDirectoryCatalog::default();
        let name = "S02E05.mkv";
        let mut longer = episode("tt1000001", "", 2, 5);
        longer.set_raw_filename("Show.S02E05.mkv".into());
        cat.entries.insert("Show.S02E05.mkv".into(), longer);
        check_tv_search(&cat, name, 0);

        let mut exact = episode("tt1000002", "", 2, 5);
        if let AxonCatalogRecord::TvSeriesEpisode { show_name, .. } = &mut exact {
            *show_name = "The Valley".into();
        }
        exact.set_raw_filename(name.into());
        cat.entries.insert(name.into(), exact);
        check_tv_search(&cat, "S02E05", 0);
        check_tv_search(&cat, "s02e05.MKV", 1);
        assert_eq!(
            shelf::landing::series_action_target(&cat, "id:tt1000002", &Scope::Everything, name),
            Ok(Some(name))
        );
        assert!(
            shelf::landing::series_action_target(&cat, "id:tt1000001", &Scope::Everything, name)
                .is_err()
        );
    }

    #[test]
    fn numeric_titles_remain_searchable_without_matching_other_shows_episode_numbers() {
        let mut cat = AxonDirectoryCatalog::default();
        for (key, show, name, number, id) in [
            ("24.Pilot.mkv", "24", "Pilot", 1, "tt1000001"),
            ("Room.5.S01E24.mkv", "Room 5", "Chapter 24", 24, "tt1000002"),
            ("Archive.S01E05.mkv", "Archive", "1984", 5, "tt1000003"),
            ("Dispatch.mkv", "9-1-1", "Pilot", 1, "tt1000004"),
            ("Patrol.mkv", "19-2", "The Call", 1, "tt1000005"),
            ("Time.mkv", "11.22.63", "The Rabbit Hole", 1, "tt1000006"),
            ("Radio.mkv", "Radio", "10-4", 4, "tt1000007"),
            (
                "Extras.9-1-1.19-2.11.22.63.10-4.mkv",
                "Extras",
                "A Different Story",
                2,
                "tt1000008",
            ),
        ] {
            let mut row = episode(id, "2024", 1, number);
            if let AxonCatalogRecord::TvSeriesEpisode {
                show_name,
                episode_name,
                raw_filename,
                ..
            } = &mut row
            {
                *show_name = show.into();
                *episode_name = name.into();
                *raw_filename = key.into();
            }
            cat.entries.insert(key.into(), row);
        }
        for query in [
            "24",
            "24 (2024)",
            "Room 5",
            "Chapter 24",
            "1984",
            "Room.5.S01E24.mkv",
            "9-1-1",
            "19-2",
            "11.22.63",
            "10-4",
        ] {
            check_tv_search(&cat, query, 1);
        }
        assert_eq!(
            shelf::landing::series_action_target(&cat, "id:tt1000003", &Scope::Everything, "1984"),
            Ok(Some("Archive.S01E05.mkv"))
        );
        assert_eq!(
            shelf::landing::series_action_target(&cat, "id:tt1000007", &Scope::Everything, "10-4"),
            Ok(Some("Radio.mkv"))
        );
        for query in ["9-1-1", "19-2", "11.22.63", "10-4"] {
            assert!(
                shelf::landing::series_action_target(
                    &cat,
                    "id:tt1000008",
                    &Scope::Everything,
                    query
                )
                .is_err(),
                "{query}"
            );
        }
    }

    #[test]
    fn shelf_list_and_actions_prioritise_the_exact_episode_title_over_an_earlier_partial_hit() {
        let mut cat = catalog();
        for (key, name) in [
            ("s1e1.mkv", "North Shore Revisited"),
            ("s1e2.mkv", "North Shore"),
        ] {
            let record = cat.entries.get_mut(key).unwrap();
            if let AxonCatalogRecord::TvSeriesEpisode { episode_name, .. } = record {
                *episode_name = name.into();
            }
        }
        cat.entries.get_mut("s1e2.mkv").unwrap().set_watched(true);
        let query = "north shore";
        let scope = Scope::Everything;
        let list = build_catalog_view(&cat, query, &scope, SortMode::TitleAsc);
        let shelf = shelf::build_shelf_view(&cat, query, &scope, SortMode::TitleAsc);
        assert_eq!((list.shown, shelf.shown), (2, 2));
        let label = list.rows[1].episode_label.as_str();
        assert_eq!(label, "S01E02 · North Shore");
        assert_eq!(shelf.sections[0].shelves[0].covers[0].next, label);
        assert_eq!(
            shelf::landing::series_action_target(&cat, "id:tt1000001", &scope, query),
            Ok(Some("s1e2.mkv"))
        );
        assert!(shelf::next_to_watch(&cat, query, &scope).is_empty());
    }

    #[test]
    fn movie_search_keeps_episode_like_text_literal() {
        let catalog = with_entry("movie.mkv", movie("Canvas 2x5", "2021", "", false));
        for (query, count) in [("Canvas 2x5", 1), ("2x5", 1), ("S02E05", 0)] {
            let scope = Scope::Everything;
            let list = build_catalog_view(&catalog, query, &scope, SortMode::TitleAsc);
            let shelf = shelf::build_shelf_view(&catalog, query, &scope, SortMode::TitleAsc);
            assert_eq!((list.shown, shelf.shown), (count, count), "{query}");
        }
    }

    #[test]
    fn searching_an_automatic_shelf_finds_all_its_videos_after_a_partial_lookup() {
        let mut catalog = catalog();
        if let Some(AxonCatalogRecord::Movie { details, .. }) = catalog.entries.get_mut("a.mkv") {
            details.genre.clear();
        }
        catalog
            .entries
            .get_mut("s1e1.mkv")
            .unwrap()
            .set_watched(true);
        let check = |catalog: &AxonDirectoryCatalog, query: &str, scope: Scope, expected: usize| {
            let list = build_catalog_view(catalog, query, &scope, SortMode::TitleAsc);
            let covers = shelf::build_shelf_view(catalog, query, &scope, SortMode::TitleAsc);
            assert_eq!((list.shown, covers.shown), (expected, expected), "{query}");
        };
        check(&catalog, " UnSorTed ", Scope::Everything, 3);
        // A lookup supplies a genre for one episode. The whole show moves to its shelf.
        if let Some(AxonCatalogRecord::TvSeriesEpisode { details, .. }) =
            catalog.entries.get_mut("s1e2.mkv")
        {
            details.genre = "Mystery".into();
        }
        check(&catalog, "unsorted", Scope::Everything, 1);
        check(&catalog, "mystery", Scope::Everything, 2);
        check(
            &catalog,
            "mystery",
            Scope::AllTv {
                filter: shelf::BrowseFilter::Watched,
            },
            1,
        );
        check(
            &catalog,
            "mystery",
            Scope::AllTv {
                filter: shelf::BrowseFilter::Unwatched,
            },
            1,
        );
    }

    #[test]
    fn search_matches_the_displayed_series_title_across_lookups() {
        let mut catalog = catalog();
        catalog
            .entries
            .get_mut("s1e1.mkv")
            .unwrap()
            .set_watched(true);
        if let Some(AxonCatalogRecord::TvSeriesEpisode {
            show_name,
            episode_name,
            last_lookup_unix_secs,
            ..
        }) = catalog.entries.get_mut("s1e2.mkv")
        {
            *show_name = "Alternate".into();
            *episode_name = "Night Watch".into();
            *last_lookup_unix_secs = 1;
        }
        for (query, expected) in [
            ("SHOW (2019 - 2023)", 2),
            ("Alternate (2019 - 2023)", 1),
            ("Night Watch", 1),
        ] {
            let list = build_catalog_view(&catalog, query, &Scope::Everything, SortMode::TitleAsc);
            let shelf =
                shelf::build_shelf_view(&catalog, query, &Scope::Everything, SortMode::TitleAsc);
            assert_eq!(list.shown, expected, "{query}");
            assert_eq!(shelf.shown, expected, "{query}");
            assert_eq!(list.rows[1].title.as_str(), "Show (2019 - 2023)");
            assert_eq!(
                list.rows[1].detail.as_str(),
                if query == "Night Watch" {
                    "S01E02 · Night Watch  ·  2 episodes · 1 watched"
                } else {
                    "2 episodes · 1 watched"
                }
            );
            assert_eq!(shelf.sections[0].shelves[0].covers[0].progress, "1/2");
        }
        let watched = Scope::AllTv {
            filter: shelf::BrowseFilter::Watched,
        };
        let title = "Show (2019 - 2023)";
        assert_eq!(
            build_catalog_view(&catalog, title, &watched, SortMode::TitleAsc).shown,
            1
        );
        assert_eq!(
            shelf::build_shelf_view(&catalog, title, &watched, SortMode::TitleAsc).shown,
            1
        );
    }

    #[test]
    fn an_exact_alias_opens_the_show_even_when_its_episode_has_the_same_name() {
        let mut library = catalog();
        if let Some(AxonCatalogRecord::TvSeriesEpisode { show_name, .. }) =
            library.entries.get_mut("s1e1.mkv")
        {
            *show_name = "The Show".into();
        }
        let scope = Scope::Everything;
        for (alias, episode_hit) in [("Show", false), ("The Show", true)] {
            if let Some(AxonCatalogRecord::TvSeriesEpisode {
                show_name,
                episode_name,
                watched,
                ..
            }) = library.entries.get_mut("s1e2.mkv")
            {
                *show_name = alias.into();
                *episode_name = "Show".into();
                *watched = true;
            }
            library.reindex_series();
            let list = build_catalog_view(&library, "Show", &scope, SortMode::TitleAsc);
            let shelf = shelf::build_shelf_view(&library, "Show", &scope, SortMode::TitleAsc);
            assert_eq!((list.shown, shelf.shown), (2, 2));
            assert_eq!(
                shelf.sections[0].shelves[0].covers[0].matched_episode,
                episode_hit
            );
            assert_eq!(!list.rows[1].episode_label.is_empty(), episode_hit);
            assert_eq!(
                shelf::landing::series_action_target(&library, "id:tt1000001", &scope, "Show"),
                Ok(episode_hit.then_some("s1e2.mkv"))
            );
            let choices = shelf::next_to_watch(&library, "Show", &scope);
            if episode_hit {
                assert!(choices.is_empty());
            } else {
                assert_eq!(choices[0].video_key(), "s1e1.mkv");
            }
            assert_eq!(
                shelf::landing::series_action_target(
                    &library,
                    "id:tt1000001",
                    &scope,
                    "Show.S01E02.mkv"
                ),
                Ok(Some("s1e2.mkv"))
            );
        }
    }

    #[test]
    fn missing_series_years_do_not_create_search_results() {
        for (years, query) in [("Unknown", "unknown"), ("N/A", "n/a"), ("", "()")] {
            let catalog = with_entry("ep.mkv", episode("tt1000001", years, 1, 1));
            let list = build_catalog_view(&catalog, query, &Scope::Everything, SortMode::TitleAsc);
            let shelf =
                shelf::build_shelf_view(&catalog, query, &Scope::Everything, SortMode::TitleAsc);
            assert!(list.rows.is_empty(), "{query}");
            assert!(shelf.sections.is_empty(), "{query}");
        }
    }

    #[test]
    fn tied_series_keep_the_same_order_on_the_shelf_and_in_the_list() {
        let mut catalog = with_entry("one.mkv", episode("tt1000001", "2019 - Present", 1, 1));
        catalog
            .entries
            .insert("two.mkv".into(), episode("tt1000002", "2019 - 2023", 1, 1));
        for sort in [
            SortMode::TitleAsc,
            SortMode::TitleDesc,
            SortMode::YearNewest,
            SortMode::YearOldest,
            SortMode::RatingHigh,
        ] {
            let list = build_catalog_view(&catalog, "", &Scope::Everything, sort);
            let shelf = shelf::build_shelf_view(&catalog, "", &Scope::Everything, sort);
            let covers = &shelf.sections[0].shelves[0].covers;
            assert_eq!(covers.len(), 2);
            assert_eq!(list.rows.len(), 3);
            for (row, cover) in list.rows[1..].iter().zip(covers) {
                assert_eq!(row.record_key.as_str(), cover.key.as_str(), "{sort:?}");
            }
        }
    }

    #[test]
    fn index_points_at_each_entrys_row() {
        let catalog = catalog();
        let view = build_catalog_view(&catalog, "", &Scope::Everything, SortMode::TitleDesc);
        for (key, &row) in &view.index {
            let row = &view.rows[row];
            match catalog.entries[key].series_group_key() {
                // A movie's own row; an episode's series' row.
                None => assert_eq!(
                    (row.kind, row.record_key.as_str()),
                    (ROW_MOVIE, key.as_str())
                ),
                Some(group) => assert_eq!(
                    (row.kind, row.record_key.to_string()),
                    (ROW_SERIES, shelf::series_cover_key(&group))
                ),
            }
        }
        assert_eq!(view.index.len(), 4);
    }

    #[test]
    fn sorting_and_filters() {
        let view = build_catalog_view(&catalog(), "", &Scope::Everything, SortMode::TitleDesc);
        assert_eq!(view.rows[1].title.as_str(), "Beta (2001)");
        let view = build_catalog_view(&catalog(), "", &Scope::Everything, SortMode::RatingHigh);
        assert_eq!(view.rows[1].title.as_str(), "Alpha (1999)");
        let unwatched = build_catalog_view(
            &catalog(),
            "",
            &Scope::MovieGenre {
                genre: "Drama".into(),
                filter: shelf::BrowseFilter::Unwatched,
            },
            SortMode::TitleAsc,
        );
        assert_eq!(
            unwatched
                .rows
                .iter()
                .filter(|r| r.kind == ROW_MOVIE)
                .count(),
            1
        );
        let movies_only =
            build_catalog_view(&catalog(), "", &movie_genre("Drama"), SortMode::TitleAsc);
        assert!(movies_only.rows.iter().all(|r| r.kind != ROW_SERIES));
        let searched =
            build_catalog_view(&catalog(), "alph", &Scope::Everything, SortMode::TitleAsc);
        assert_eq!(searched.shown, 1);
        let nothing = build_catalog_view(&catalog(), "zzz", &Scope::Everything, SortMode::TitleAsc);
        assert!(nothing.rows.is_empty());
    }

    #[test]
    fn a_series_of_movies_is_listed_together_in_release_order() {
        let mut catalog = AxonDirectoryCatalog::default();
        for (key, title, year, series) in [
            ("p3.mkv", "Pines of the North: At Day's End", "2007", "295"),
            ("p2.mkv", "Pines of the North: Dawn's Hill", "2006", "295"),
            ("p5.mkv", "Pines of the North: Deep Forest", "2017", "295"),
            (
                "p4.mkv",
                "Pines of the North: On Distant Shores",
                "2011",
                "295",
            ),
            (
                "p1.mkv",
                "Pines of the North: The Winter Crossing",
                "2003",
                "295",
            ),
            ("pi.mkv", "Pi", "1998", ""),
            ("pitch.mkv", "Pitch Black", "2000", ""),
            ("dune.mkv", "Dune", "2021", "726871"),
            ("dune84.mkv", "Dune", "1984", ""),
        ] {
            let mut record = movie(title, year, "7.0", false);
            record.set_collection(series, "", 1);
            catalog.entries.insert(key.into(), record);
        }
        let years = |sort| {
            build_catalog_view(&catalog, "", &Scope::Everything, sort)
                .rows
                .iter()
                .filter(|row| row.kind == ROW_MOVIE)
                .map(|row| {
                    let title = row.title.as_str();
                    title[title.len() - 5..title.len() - 1].to_string()
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(
            years(SortMode::TitleAsc),
            [
                "1984", "2021", "1998", "2003", "2006", "2007", "2011", "2017", "2000"
            ]
        );
        assert_eq!(
            years(SortMode::TitleDesc),
            [
                "2000", "2003", "2006", "2007", "2011", "2017", "1998", "1984", "2021"
            ]
        );
        let view = build_catalog_view(&catalog, "", &Scope::Everything, SortMode::TitleAsc);
        assert_eq!(
            view.rows[4].title.as_str(),
            "Pines of the North: The Winter Crossing (2003)"
        );
    }

    #[test]
    fn a_series_whose_files_are_all_numbered_is_listed_in_their_order() {
        let mut catalog = AxonDirectoryCatalog::default();
        for (file, title, year) in [
            (
                "StarWars.Part4.mkv",
                "Star Wars: Episode IV - A New Hope",
                "1977",
            ),
            (
                "StarWars.7.mkv",
                "Star Wars: Episode VII - The Force Awakens",
                "2015",
            ),
            (
                "StarWars.1.mkv",
                "Star Wars: Episode I - The Phantom Menace",
                "1999",
            ),
            (
                "StarWars.5.mkv",
                "Star Wars: Episode V - The Empire Strikes Back",
                "1980",
            ),
        ] {
            let mut record = movie(title, year, "7.0", false);
            record.set_collection("10", "Star Wars Collection", 1);
            record.set_raw_filename(file.into());
            catalog.entries.insert(file.into(), record);
        }
        let years = |catalog: &AxonDirectoryCatalog, sort| {
            build_catalog_view(catalog, "", &Scope::Everything, sort)
                .rows
                .iter()
                .filter(|row| row.kind == ROW_MOVIE)
                .map(|row| {
                    let title = row.title.as_str();
                    title[title.len() - 5..title.len() - 1].to_string()
                })
                .collect::<Vec<_>>()
        };
        for sort in [SortMode::TitleAsc, SortMode::TitleDesc] {
            assert_eq!(years(&catalog, sort), ["1999", "1977", "1980", "2015"]);
        }
        // With one file not numbered, the other three (numbered in one folder) still go by their
        // numbers, and it goes by its own title.
        catalog
            .entries
            .get_mut("StarWars.7.mkv")
            .unwrap()
            .set_raw_filename("Star.Wars.The.Force.Awakens.2015.mkv".into());
        assert_eq!(
            years(&catalog, SortMode::TitleAsc),
            ["1999", "1977", "1980", "2015"]
        );
        // Files numbered under one name in one folder are a series with no TMDB series at all.
        let mut pines = AxonDirectoryCatalog::default();
        for (n, title, year) in [
            ("3", "Pines of the North: At Day's End", "2007"),
            ("2", "Pines of the North: Dawn's Hill", "2006"),
            ("5", "Pines of the North: Deep Forest", "2017"),
            ("4", "Pines of the North: On Distant Shores", "2011"),
            ("1", "Pines of the North: The Winter Crossing", "2003"),
        ] {
            let file = format!("Pines of the North {n}.mkv");
            let mut record = movie(title, year, "7.0", false);
            record.set_raw_filename(file.clone());
            pines.entries.insert(format!("Pines 1-5/{file}"), record);
        }
        assert_eq!(
            years(&pines, SortMode::TitleAsc),
            ["2003", "2006", "2007", "2011", "2017"]
        );
    }

    #[test]
    fn the_list_shows_one_genre_or_nothing() {
        let drama = build_catalog_view(&catalog(), "", &movie_genre("Drama"), SortMode::TitleAsc);
        assert_eq!(kinds(&drama), vec![ROW_SECTION, ROW_MOVIE, ROW_MOVIE]);
        assert_eq!(drama.shown, 2);
        // The series (no genres) is under Television › Unsorted, as one row.
        let unsorted =
            build_catalog_view(&catalog(), "", &tv_genre("Unsorted"), SortMode::TitleAsc);
        assert_eq!(kinds(&unsorted), vec![ROW_SECTION, ROW_SERIES]);
        assert_eq!(unsorted.rows[0].title.as_str(), "TELEVISION");
        assert_eq!(unsorted.shown, 2);
        assert!(
            build_catalog_view(&catalog(), "", &tv_genre("Drama"), SortMode::TitleAsc)
                .rows
                .is_empty()
        );
        let nothing = build_catalog_view(&catalog(), "", &Scope::Nothing, SortMode::TitleAsc);
        assert!(nothing.rows.is_empty() && nothing.index.is_empty());
    }

    #[test]
    fn directly_checkable_rated_and_unmatched_episodes_skip_recovery() {
        let mut direct = episode("tt1000001", "2019", 1, 1);
        assert!(direct.set_episode_imdb_id("tt1000050"));
        let mut scored = episode("tt1000001", "2019", 1, 2);
        scored.set_title_imdb_rating("8.3");
        let mut unmatched = episode("", "2019", 1, 3);
        if let AxonCatalogRecord::TvSeriesEpisode {
            series_imdb_url,
            episode_imdb_url,
            ..
        } = &mut unmatched
        {
            series_imdb_url.clear();
            episode_imdb_url.clear();
        }
        let catalog = BTreeMap::from([
            (String::from("a"), direct),
            (String::from("b"), scored),
            (String::from("c"), unmatched),
        ]);
        let listed: Vec<_> = catalog.iter().collect();
        let group = EpisodeGroup::new(listed.into(), "Show".into(), 2019, None);
        let mut rows = Vec::new();
        let mut index = HashMap::new();
        let gaps = append_episode_rows(
            &[group],
            &|_| panic!("a full catalogue check cannot change these actions"),
            &RatingNotes::default(),
            &mut rows,
            &mut index,
        );
        assert_eq!(rows.len(), 3);
        assert_eq!(gaps.check, 1);
        assert_eq!(gaps.unmatched + gaps.fix, 1);
        assert_eq!(rows[index["b"]].imdb_rating.as_str(), "8.3");
    }

    #[test]
    fn late_recovery_preserves_episode_labels_notes_and_row_positions() {
        crate::Core::resources::worker_limit();
        let gap = episode("tt1000001", "2019", 1, 1);
        let mut direct = gap.clone();
        assert!(direct.set_episode_imdb_id("tt1000050"));
        let n = parallel::ROW_BATCH;
        let keys: Vec<_> = (0..n + 2).map(|i| format!("{i}/Show.S01E01.mkv")).collect();
        let listed: Vec<_> = keys
            .iter()
            .enumerate()
            .map(|(i, key)| (key, if i < n { &direct } else { &gap }))
            .collect();
        let group = EpisodeGroup::new(listed.into(), "Show".into(), 2019, Some("Show".into()));
        let mut rows = Vec::new();
        let mut index = HashMap::new();
        let notes = RatingNotes::for_test(&keys[n], &gap, "Episode not listed");
        let caller = std::thread::current().id();
        let calls = std::cell::Cell::new(n);
        let gaps = append_episode_rows(
            &[group],
            &|key| {
                assert_eq!(std::thread::current().id(), caller);
                assert_eq!(key, keys[calls.get()]);
                calls.set(calls.get() + 1);
                key == keys[n]
            },
            &notes,
            &mut rows,
            &mut index,
        );
        assert_eq!(calls.get(), n + 2);
        assert_eq!(rows.len(), keys.len() + 1);
        assert_eq!(gaps.check, n + 1);
        assert_eq!(gaps.unmatched + gaps.fix, 1);
        for (i, key) in keys.iter().enumerate() {
            assert_eq!(index[key], i + 1);
        }
        let recovered = &rows[n + 1];
        assert_eq!(recovered.rating_note.as_str(), "Episode not listed");
        assert_eq!(
            recovered.detail.as_str(),
            crate::Core::scanner::shown_key(&keys[n])
        );
        assert!(!recovered.group_end);
        assert!(rows[n + 2].group_end);
        assert!(rows[n + 2].rating_note.is_empty());
    }

    #[test]
    fn missing_ratings_lists_individual_files_across_seasons_in_episode_order() {
        let mut catalog = AxonDirectoryCatalog::default();
        for (key, series, season, n, score) in [
            ("b", "tt1000001", 1, 4, "N/A"),
            ("d", "tt1000001", 1, 5, "8.0"),
            ("a", "tt1000001", 2, 1, ""),
            ("c", "tt1000001", 1, 6, "11.0"),
            ("e", "tt1000002", 1, 1, " "),
        ] {
            let mut item = episode(series, "2024", season, n);
            item.set_title_imdb_rating(score);
            item.set_series_imdb_rating("7.0");
            item.set_watched(key == "a");
            catalog.entries.insert(key.into(), item);
        }
        catalog
            .entries
            .insert("movie".into(), movie("Film", "2001", "", true));
        catalog.reindex_series();
        let scope = Scope::from_ui(9, "", 0, "", 0);
        assert_eq!(scope, Scope::MissingRatings);
        assert_eq!(Scope::from_ui(9, "", 0, "film", 0), Scope::Everything);
        assert_eq!(compute_library_stats(&catalog).missing_rating_count, 4);
        let view = build_catalog_view(&catalog, "", &scope, SortMode::TitleAsc);
        assert_eq!(view.shown, 4);
        assert_eq!(view.index.len(), 4);
        assert_eq!(
            view.rows
                .iter()
                .filter(|row| row.kind == ROW_SECTION)
                .count(),
            2
        );
        assert!(!view.index.contains_key("movie"));
        assert!(!view.index.contains_key("d"));
        assert!(view.index["b"] < view.index["c"] && view.index["c"] < view.index["a"]);
        for (key, position) in &view.index {
            let row = &view.rows[*position];
            assert_eq!(row.kind, ROW_EPISODE);
            assert_eq!(row.record_key.as_str(), key);
            assert_eq!(row.watched, key == "a");
            assert!(row.imdb_rating.is_empty());
            assert_eq!(row.group_end, key == "a" || key == "e");
            catalog
                .entries
                .get_mut(key)
                .unwrap()
                .set_title_imdb_rating("7.4");
        }
        assert_eq!(compute_library_stats(&catalog).missing_rating_count, 0);
        let updated = build_catalog_view(&catalog, "", &scope, SortMode::TitleAsc);
        assert_eq!(updated.shown, 0);
        assert!(updated.rows.is_empty() && updated.index.is_empty());
    }

    #[test]
    fn continue_watching_keeps_a_numbered_special_in_extras_but_skips_its_clips() {
        let mut library = AxonDirectoryCatalog::default();
        let special = "Show/Extras/Show.S00E03.mkv";
        for (key, season, n) in [
            ("Show/Show.S01E01.mkv", 1, 1),
            ("Show/Extras/Show.S00E01.trailer.mkv", 0, 1),
            ("Show/Extras/Samples/Show.S00E02.mkv", 0, 2),
            (special, 0, 3),
        ] {
            let mut row = episode("tt1000001", "2005", season, n);
            row.set_watched(season == 1);
            library.entries.insert(key.into(), row);
        }
        library.reindex_series();
        let scope = Scope::ContinueWatching;
        let group = "id:tt1000001";
        assert_eq!(shelf::partly_watched_count(&library), 1);
        assert_eq!(
            shelf::landing::series_action_target(&library, group, &scope, ""),
            Ok(Some(special))
        );
        assert_eq!(shelf::next_episode(&library, group).unwrap(), special);
        let shelf = shelf::build_shelf_view(&library, "", &scope, SortMode::TitleAsc);
        let list = build_catalog_view(&library, "", &scope, SortMode::TitleAsc);
        assert_eq!((shelf.shown, list.shown), (2, 2));
        assert_eq!(shelf.sections[0].shelves[0].covers[0].progress, "1/2");
        library.entries.get_mut(special).unwrap().set_watched(true);
        assert_eq!(shelf::partly_watched_count(&library), 0);
        assert!(shelf::landing::series_action_target(&library, group, &scope, "").is_err());
    }

    #[test]
    fn the_last_full_episode_leaving_cannot_put_clips_back_in_continue_watching() {
        let mut library = AxonDirectoryCatalog::default();
        let group = "id:tt1000001";
        let clip = "Show/Trailers/Show.S01E02.mkv";
        let real = "Show/Show.S01E03.mkv";
        for (n, key) in [(1, "Show/Show.S01E01.sample.mkv"), (2, clip), (3, real)] {
            let mut row = episode("tt1000001", "2015", 1, n);
            row.set_raw_filename(key.rsplit('/').next().unwrap().into());
            row.set_watched(n == 1);
            library.entries.insert(key.into(), row);
        }
        library.reindex_series();
        for removed in [false, true] {
            if removed {
                library.entries.remove(real);
                library.reindex_series();
            }
            let scope = Scope::ContinueWatching;
            assert_eq!(shelf::partly_watched_count(&library), 0);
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
            let next = shelf::next_to_watch(&library, "", &Scope::Everything);
            assert_eq!(
                next.first().map(shelf::NextUp::video_key),
                (!removed).then_some(real)
            );
            // Choosing that exact file still works, even in a clip-only series.
            assert_eq!(
                shelf::landing::series_action_target(
                    &library,
                    group,
                    &Scope::Everything,
                    "Show.S01E02.mkv"
                ),
                Ok(Some(clip))
            );
        }
    }

    #[test]
    fn filtered_surprise_and_unwatched_play_do_not_jump_to_an_earlier_trailer() {
        let mut library = AxonDirectoryCatalog::default();
        let now = 1_800_000_000;
        let next = "Show/Show.S01E03.mkv";
        let group = "id:tt1000001";
        for (n, key) in [
            (1, "Show/Show.S01E01.trailer.mkv"),
            (2, "Show/Extras/Show.S01E02.mkv"),
            (3, next),
        ] {
            let mut row = episode("tt1000001", "2005", 1, n);
            row.set_raw_filename(key.rsplit('/').next().unwrap().into());
            row.set_added_unix_secs(now);
            library.entries.insert(key.into(), row);
        }
        library.reindex_series();
        let scope = Scope::AllTv {
            filter: shelf::BrowseFilter::Unwatched,
        };
        let recent = Scope::AllTv {
            filter: shelf::BrowseFilter::RecentlyAdded { now },
        };
        assert_eq!(
            shelf::landing::series_action_target(&library, group, &scope, ""),
            Ok(Some(next))
        );
        let shelf = shelf::build_shelf_view(&library, "", &scope, SortMode::TitleAsc);
        let list = build_catalog_view(&library, "", &scope, SortMode::TitleAsc);
        assert!(
            shelf.sections[0].shelves[0].covers[0]
                .next
                .starts_with("S01E03")
        );
        assert!(list.rows[1].episode_label.starts_with("S01E03"));
        for filter in [&scope, &recent] {
            let picks = shelf::next_to_watch(&library, "", filter);
            assert_eq!(picks.len(), 1);
            assert_eq!(picks[0].video_key(), next);
        }
        library.entries.get_mut(next).unwrap().set_watched(true);
        for filter in [&scope, &recent] {
            assert!(shelf::next_to_watch(&library, "", filter).is_empty());
        }
    }
}

// Exercise the same movie and series queries in Shelf and List. Set
// KC_SEARCH_ROWS=40,2049,10000 to time the two views at larger sizes.
// The timed section excludes indexing, disk access and window rendering.
#[test]
fn title_search_counts_in_both_views() {
    use crate::Core::fixtures::{episode, movie};
    use std::hint::black_box;
    use std::time::{Duration, Instant};

    fn sample(rows: usize, titles_only: bool) -> AxonDirectoryCatalog {
        let mut cat = AxonDirectoryCatalog {
            library_root: "/lib".into(),
            ..Default::default()
        };
        for i in 0..rows {
            let n = i / 2;
            let mut record = if i % 2 == 0 {
                let mut film = movie(&format!("Glacier Feature {n:05}"), "1999", "7.1", false);
                if let AxonCatalogRecord::Movie {
                    imdb_id, imdb_url, ..
                } = &mut film
                {
                    *imdb_id = format!("tt{}", 1_000_000 + n);
                    *imdb_url = crate::Core::omdb::imdb_title_url(imdb_id);
                }
                film
            } else {
                let series = n / 12;
                let ep = (n % 12 + 1) as u32;
                let mut item = episode(&format!("tt{}", 2_000_000 + series), "2021", 1, ep);
                if let AxonCatalogRecord::TvSeriesEpisode {
                    show_name,
                    episode_imdb_id,
                    episode_imdb_url,
                    raw_filename,
                    file_path,
                    ..
                } = &mut item
                {
                    *show_name = format!("Glacier Trails {series:05}");
                    *episode_imdb_id = format!("tt{}", 3_000_000 + n);
                    *episode_imdb_url = crate::Core::omdb::imdb_title_url(episode_imdb_id);
                    *raw_filename = format!("Trails_{series:05}.S01E{ep:02}.mkv");
                    *file_path = format!("/lib/{raw_filename}");
                }
                item
            };
            if titles_only {
                // No filename or directory can contain a search term.
                let name = format!("asset_{i:05}.mkv");
                record.set_file_path(format!("/lib/{name}"));
                record.set_raw_filename(name);
                if let AxonCatalogRecord::TvSeriesEpisode { episode_name, .. } = &mut record {
                    *episode_name = format!("Amber Crossing {n:05}");
                }
            }
            assert!(
                cat.entries
                    .insert(record.raw_filename().into(), record)
                    .is_none()
            );
        }
        cat.reindex_series();
        cat
    }

    const RUNS: usize = 3;
    let requested = std::env::var("KC_SEARCH_ROWS").ok();
    let sizes = requested.as_deref().unwrap_or("40");
    if requested.is_some() {
        println!(
            "Synthetic catalogue, debug_assertions={}, median of {RUNS} runs",
            cfg!(debug_assertions)
        );
    }
    for size in sizes.split(',') {
        let rows: usize = size.trim().parse().expect("integer size in KC_SEARCH_ROWS");
        assert!((2..=100_000).contains(&rows));
        let titles_only =
            requested.is_none() || std::env::var("KC_SEARCH_TITLES_ONLY").as_deref() == Ok("1");
        let cat = sample(rows, titles_only);
        for (query, expected) in [
            ("Glacier Feature 00000", 1),
            ("Glacier Trails 00000", 12.min(rows / 2)),
            ("feature 0000", 10.min(rows.div_ceil(2))),
            ("trails 0000", 120.min(rows / 2)),
        ]
        .into_iter()
        .chain(titles_only.then_some(("Amber Crossing 00000", 1)))
        {
            let search = |view: usize| {
                let cat = black_box(&cat);
                let query = black_box(query);
                let scope = &Scope::Everything;
                let sort = SortMode::TitleAsc;
                if view == 0 {
                    black_box(shelf::build_shelf_view(cat, query, scope, sort)).shown
                } else {
                    black_box(build_catalog_view(cat, query, scope, sort)).shown
                }
            };
            let mut samples = [Vec::<Duration>::new(), Vec::new()];
            for view in 0..2 {
                assert_eq!(search(view), expected, "{query:?}, view {view}");
            }
            if requested.is_none() {
                continue;
            }
            for pass in 0..RUNS {
                for view in [pass % 2, 1 - pass % 2] {
                    let start = Instant::now();
                    let shown = search(view);
                    samples[view].push(start.elapsed());
                    assert_eq!(shown, expected, "{query:?}, view {view}");
                }
            }
            let [shelf_ms, list_ms] = samples.map(|mut times| {
                times.sort_unstable();
                times[times.len() / 2].as_secs_f64() * 1000.0
            });
            println!(
                "videos={rows} query={query:?} hits={expected} shelf_ms={shelf_ms:.3} list_ms={list_ms:.3}"
            );
        }
    }
}
