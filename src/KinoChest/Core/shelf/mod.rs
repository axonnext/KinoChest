//! The shelf view: small covers arranged like a video store.
//!
//! The sidebar lists Movies and Television, each opening to its genres; choosing a genre shows
//! that genre's covers, on as many lines as they need (see [`Scope`]). A search and
//! Unmatched reach across genres, and show them as an outline:
//!
//! ```text
//! Movies ›
//!   Action          (a genre's covers)
//!   Comedy
//! Television ›
//!   Comedy
//! ```
//!
//! In this module a [`Shelf`] is one genre under one of the two sections: every title is under
//! exactly one genre, and a TV series is one cover however many of its episodes are in the
//! library. A section of the outline can be folded away to its heading.

mod genres;
pub(crate) mod landing;
mod next_up;
mod order;
mod scope;
mod search;
mod series;
mod sidebar;
#[cfg(test)]
pub(crate) mod tests;
#[cfg(test)]
pub(crate) mod totals;

use crate::Core::{
    models::{
        self, AxonCatalogRecord, AxonDirectoryCatalog, LibraryStats, SeriesLinks, SortMode,
        movie_display_title, series_imdb_rating_of, series_open_link,
    },
    parallel,
    parser::{self, VideoKind},
    release_name, scores,
};
#[cfg(test)]
pub(crate) use genres::series_shelf;
#[cfg(test)]
use genres::{
    SPECIFICITY, choices_for_episodes, series_genres, shelf_choices, shelf_for_genres,
    standard_shelves,
};
use genres::{SeriesGenres, genre_bucket, genre_text};
pub(crate) use genres::{
    ShelfChoices, apply_series_shelf, choices_for_record, choices_for_series, choose_shelf,
    same_genre, shelf_of,
};
#[cfg(test)]
use next_up::lineups_for;
#[cfg(test)]
pub(crate) use next_up::movie_series_lineups;
pub(crate) use next_up::{NextUp, next_to_watch, surprise_pick};
#[cfg(test)]
pub(crate) use order::movie_order;
use order::{MovieMember, MovieOrder, compare_covers, resolve_order};
pub(crate) use order::{SortItem, SortPlace, compare_places, series_places};
#[cfg(test)]
pub(crate) use scope::RECENTLY_ADDED_SECS;
pub(crate) use scope::{BrowseFilter, RecentWindow, Scope};
use search::{CatalogQuery, EpisodeMatches, filtered_episodes, matching_episodes};
pub(crate) use search::{
    TvSearch, episode_search_matches, matches_search_key, names_series_start, search_key,
    title_search_key, title_without_year,
};
#[cfg(test)]
pub(crate) use search::{case_variants, episode_search_target};
use series::visit_playback;
pub(crate) use series::{
    SeriesPlayback, SeriesProgress, episode_file_caption, episode_order, episode_result_line,
    first_year, group_poster_source, next_episode, poster_lookup_id, series_episodes, series_extra,
    series_folder, series_mark_targets, series_member_keys, series_name, series_sort_rating,
    series_title_and_count, sort_series_episodes, year_number,
};
#[cfg(test)]
use series::{next_episode_in, series_poster_source, series_year_display, visit_episodes};
#[cfg(test)]
pub(crate) use series::{partly_watched_count, series_progress, series_title};
#[cfg(test)]
use sidebar::SeriesSummary;
pub(crate) use sidebar::{GenreCounts, SidebarGenres, browse_summary, sidebar_genres};
use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap, HashSet};

/// Shelf for titles without any genre (unmatched files, or OMDb had none).
pub const UNSORTED_SHELF: &str = "Unsorted";

/// The two sections' names.
pub const MOVIES_SECTION: &str = "Movies";

pub const TV_SECTION: &str = "Television";

/// The sidebar's entry for every genre of a section: "Movies › All".
pub const ALL_GENRES: &str = "All";

/// Which headings the shelf list shows (see [`layout_items`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Headings {
    /// Lines of covers only.
    None,
    /// A heading for each genre over its covers.
    Genres,
    /// A heading for each section (Movies, Television), and its genres' under it.
    SectionsAndGenres,
}

/// A partial catalogue entry still needs a title on its cover and info page.
pub(crate) fn movie_name<'a>(title: &'a str, filename: &'a str) -> &'a str {
    scores::present(title).unwrap_or(filename)
}

/// Stored media keys are strictly relative. A leading slash marks an internal
/// action target, including on Unix where a colon is legal in a filename.
const MOVIE_PREFIX: &str = "/@movie:";

const SERIES_PREFIX: &str = "/@series:";

/// What a cover key stands for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CoverTarget<'a> {
    /// A movie, by record key. ([`choose_shelf`] also takes an episode's record key here, and
    /// then moves its whole series.)
    Movie(&'a str),
    /// A series, by group key ([`AxonCatalogRecord::series_group_key`]).
    Series(&'a str),
}

pub fn movie_cover_key(record_key: &str) -> String {
    format!("{MOVIE_PREFIX}{record_key}")
}

pub fn series_cover_key(group_key: &str) -> String {
    format!("{SERIES_PREFIX}{group_key}")
}

pub fn cover_target(cover_key: &str) -> Option<CoverTarget<'_>> {
    if let Some(key) = cover_key.strip_prefix(MOVIE_PREFIX) {
        Some(CoverTarget::Movie(key))
    } else {
        cover_key
            .strip_prefix(SERIES_PREFIX)
            .map(CoverTarget::Series)
    }
}

/// One cover on a shelf.
#[derive(Debug, Clone, PartialEq)]
pub struct Cover {
    /// See [`cover_target`].
    pub key: String,
    pub is_series: bool,
    pub title: String,
    pub(crate) title_from_file: bool,
    /// Show the start year on the poster only when it distinguishes remakes.
    pub label_year: Option<u32>,
    /// A movie's year and rating ("1999 · ★ 8.7"); a series' years and episode count
    /// ("2008 - 2013 · 62 ep").
    pub caption: String,
    /// Where the poster comes from: its URL, or the IMDb ID to look the URL up by.
    pub poster_url: String,
    pub poster_imdb_id: String,
    /// The movie is watched, or every episode of the series is.
    pub watched: bool,
    /// A partly watched series: "3/10". Empty otherwise.
    pub progress: String,
    /// The next episode in Continue Watching, or the episode named by a filter or search.
    pub next: String,
    pub matched_episode: bool,
    /// Next episode available for Surprise Me, selected while its group is already in hand.
    pub(crate) next_unwatched_key: Option<String>,
    /// The link in its context menu, named for its site as a movie's info page names it: a
    /// movie's page ("Open on IMDb", "Open on TMDB"), or a series' ("Open on TVDb", else IMDb's,
    /// else TMDB's); and whether there is a page to open.
    pub link_label: &'static str,
    pub has_link: bool,
    title_lower: String,
    pub(crate) year: u32,
    rating: f32,
    /// Movie membership and numbering are resolved before the view is filtered.
    series: String,
    /// The place a movie's file name gives it in its series (see
    /// [`release_name::series_number`]); `None` for a series.
    pub(crate) part: Option<u32>,
}

/// A genre's covers, in the chosen sort order.
#[derive(Debug, Clone, PartialEq)]
pub struct Shelf {
    pub genre: String,
    pub covers: Vec<Cover>,
}

/// The Movies or the TV section.
#[derive(Debug, Clone, PartialEq)]
pub struct ShelfSection {
    /// "Movies" or "Television" (also what folds the section, see [`layout_items`]).
    pub title: &'static str,
    /// What a cover is called, singular and plural ("movie", "movies").
    pub noun: (&'static str, &'static str),
    /// Its genres, alphabetical, with [`UNSORTED_SHELF`] last.
    pub shelves: Vec<Shelf>,
}

impl ShelfSection {
    /// "31 movies", "1 show".
    pub fn count_label(&self, count: usize) -> String {
        let noun = if count == 1 { self.noun.0 } else { self.noun.1 };
        format!("{count} {noun}")
    }

    /// Every cover under every genre of the section.
    pub fn cover_count(&self) -> usize {
        self.shelves.iter().map(|shelf| shelf.covers.len()).sum()
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct ShelfView {
    pub sections: Vec<ShelfSection>,
    /// Videos (movies and episodes) that matched the view and search.
    pub shown: usize,
}

impl ShelfView {
    /// A cover, to update it in place (a watched toggle that does not change which covers show).
    pub fn cover_mut(&mut self, key: &str) -> Option<&mut Cover> {
        self.sections
            .iter_mut()
            .flat_map(|section| section.shelves.iter_mut())
            .flat_map(|shelf| shelf.covers.iter_mut())
            .find(|cover| cover.key == key)
    }
}

impl Cover {
    /// The cover as a sort reads it.
    fn sort_item(&self) -> SortItem<'_> {
        SortItem {
            series: &self.series,
            title: &self.title_lower,
            year: self.year,
            part: self.part,
            rating: self.rating,
        }
    }
}

/// Groups covers into shelves: alphabetical by genre, [`UNSORTED_SHELF`] last, each sorted (a
/// series of movies by where it sits on that shelf).
fn into_shelves(covers: Vec<(String, Cover)>, sort: SortMode) -> Vec<Shelf> {
    let mut by_genre: HashMap<String, (String, Vec<Cover>)> = HashMap::new();
    for (genre, cover) in covers {
        let entry = by_genre.entry(search_key(&genre)).or_default();
        genre_bucket(entry, &genre).push(cover);
    }
    // The grouping key already contains the exact folded spelling to sort by.
    // Sort the small list of genres before doing any work on their covers.
    let mut groups: Vec<_> = by_genre.into_iter().collect();
    parallel::sort_by(&mut groups, |(a, (left, _)), (b, (right, _))| {
        (left == UNSORTED_SHELF)
            .cmp(&(right == UNSORTED_SHELF))
            .then_with(|| a.cmp(b))
    });
    groups
        .into_iter()
        .map(|(_, (genre, mut covers))| {
            if covers.len() > 1 {
                let places = if matches!(sort, SortMode::TitleAsc | SortMode::TitleDesc) {
                    series_places(covers.iter().map(Cover::sort_item))
                } else {
                    HashMap::new()
                };
                parallel::sort_by(&mut covers, |a, b| compare_covers(sort, &places, a, b));
            }
            Shelf { genre, covers }
        })
        .collect()
}

fn movie_caption(year: &str, rating: &str) -> String {
    let rating = scores::imdb_label(rating);
    let year = year.trim();
    let year = if !models::known_year_display(year) {
        ""
    } else {
        year
    };
    match (year.is_empty(), rating.is_empty()) {
        (false, false) => format!("{year} · ★ {rating}"),
        (false, true) => year.to_string(),
        (true, false) => format!("★ {rating}"),
        (true, true) => String::new(),
    }
}

pub(crate) enum TitleView {
    Shelf,
    List,
    Surprise,
}

/// Shared search results contain only catalogue references and plain Rust
/// values. Both views construct their own screen objects on the caller.
pub(crate) struct MovieTitle<'a> {
    pub key: &'a String,
    pub record: &'a AxonCatalogRecord,
    pub title: &'a str,
    /// A cover caption on the shelf, or the full title and year in the list.
    pub label: String,
    pub genre: String,
    pub title_lower: String,
}

pub(crate) struct SeriesTitle<'a> {
    pub group: String,
    pub episodes: Vec<(&'a String, &'a AxonCatalogRecord)>,
    pub genre: String,
    pub progress: SeriesProgress,
    pub next: Option<(&'a String, &'a AxonCatalogRecord)>,
    pub heading: (&'a str, bool, &'a str),
    pub matches: EpisodeMatches<'a>,
}

pub(crate) struct ProjectedTitles<'a> {
    pub films: Vec<MovieTitle<'a>>,
    pub series: Vec<SeriesTitle<'a>>,
    pub order: MovieOrder<'a>,
}

/// Resolve a pasted path or filename once against the complete catalogue.
/// In one ordered pass, project visible films and collect whole TV shows.
/// Check the other movies only if a visible film could be in a collection.
pub(crate) fn project_titles<'a>(
    catalog: &'a AxonDirectoryCatalog,
    query: &str,
    scope: &Scope,
    view: TitleView,
    need_order: bool,
) -> ProjectedTitles<'a> {
    let search = CatalogQuery::new(catalog, query);
    let searching = !query.trim().is_empty();
    let need_genre = !matches!(view, TitleView::List) || scope.is_genre() || searching;
    let project_movie =
        |key: &'a String, record: &'a AxonCatalogRecord, title: &'a str, year: &str| {
            if !scope.admits(record) {
                return None;
            }
            let shelf = std::cell::OnceCell::new();
            let provider_title = scores::present(title);
            if searching && !search.matches_movie(key, provider_title, year, record, &shelf) {
                return None;
            }
            let title = provider_title.unwrap_or_else(|| record.raw_filename());
            let genre = if need_genre {
                shelf.into_inner().unwrap_or_else(|| shelf_of(record))
            } else {
                String::new()
            };
            if !scope.wants_genre(&genre) {
                return None;
            }
            let label = match view {
                TitleView::Shelf | TitleView::Surprise => {
                    movie_caption(year, &record.details().imdb_rating)
                }
                TitleView::List => movie_display_title(title, year),
            };
            Some(MovieTitle {
                key,
                record,
                title,
                label,
                genre,
                title_lower: search_key(title),
            })
        };

    enum Row<'a> {
        Movie(MovieTitle<'a>, Option<MovieMember<'a>>),
        Episode(String, &'a String, &'a AxonCatalogRecord),
    }
    let mut films = Vec::new();
    let mut members = Vec::new();
    let mut groups = HashMap::<String, Vec<_>>::new();
    let movies = scope.wants_movies();
    let series = scope.wants_series();
    let mut movie_count = 0;
    // Keep identified episodes out of the larger per-movie worker
    // buffers. Local series still use the parallel path for parsing.
    let mut identified = Vec::new();
    parallel::select(
        catalog
            .entries
            .iter()
            .filter(|&(key, record)| match record {
                AxonCatalogRecord::Movie { .. } => {
                    movie_count += 1;
                    movies
                }
                AxonCatalogRecord::TvSeriesEpisode { series_imdb_id, .. }
                    if searching && series && !series_imdb_id.is_empty() =>
                {
                    identified.push((key, record));
                    false
                }
                AxonCatalogRecord::TvSeriesEpisode { .. } => series,
            }),
        128,
        |(key, record)| match record {
            AxonCatalogRecord::Movie { title, year, .. } => {
                let film = project_movie(key, record, title, year)?;
                let member = if need_order {
                    MovieMember::of(key, record)
                } else {
                    None
                };
                Some(Row::Movie(film, member))
            }
            AxonCatalogRecord::TvSeriesEpisode { .. } => catalog
                .series_links
                .key(record)
                .map(|group| Row::Episode(group, key, record)),
        },
        |row| match row {
            Row::Movie(film, member) => {
                films.push(film);
                members.extend(member);
            }
            Row::Episode(group, key, row) => groups.entry(group).or_default().push((key, row)),
        },
    );
    // All runs, aliases and local records join by their final group key
    // before the existing season and episode sort establishes target order.
    catalog
        .series_links
        .visit_episode_runs(&identified, |group, rows| {
            groups.entry(group).or_default().extend_from_slice(rows);
        });
    drop(identified);
    let order = if members.is_empty() {
        HashMap::new()
    } else {
        let visible = members.len();
        if films.len() < movie_count {
            // The projection preserves catalogue order. Skip visible films
            // by advancing one iterator instead of building a set of keys.
            let mut shown = films.iter().peekable();
            let hidden = catalog.entries.iter().filter(|(key, row)| {
                matches!(row, AxonCatalogRecord::Movie { .. })
                    && shown.next_if(|film| film.key == *key).is_none()
            });
            parallel::select(
                hidden,
                128,
                |(key, row)| MovieMember::of(key, row),
                |member| members.push(member),
            );
            debug_assert!(shown.next().is_none());
        }
        let requested = if matches!(view, TitleView::Surprise) {
            members.len()
        } else {
            visible
        };
        resolve_order(members, requested)
    };
    let shows = parallel::map_owned(
        groups.into_iter().collect::<Vec<_>>(),
        |(group, mut episodes)| {
            sort_series_episodes(&mut episodes);
            // For a uniform series the heading and shelf cannot depend on
            // which files are trailers. Search first, then inspect individual
            // paths for playback and progress only on a visible show. Retain
            // the heading even on a miss so remakes still show their years.
            if searching
                && *scope == Scope::Everything
                && !matches!(view, TitleView::Surprise)
                && let Some((heading, genre)) = series::uniform_heading_and_shelf(&episodes)
            {
                let mut playback = SeriesPlayback::default();
                let matches = matching_episodes(
                    &episodes, &playback, scope, &search, heading.0, heading.2, &genre,
                );
                if matches.count != 0 {
                    playback = SeriesPlayback::in_order(&episodes);
                }
                return SeriesTitle {
                    group,
                    episodes,
                    genre,
                    progress: playback.progress,
                    next: playback.next,
                    heading,
                    matches,
                };
            }
            let (playback, genre) = SeriesPlayback::for_scope(&mut episodes, scope);
            let heading = playback.heading(&episodes);
            // Even filtered-out productions can make two years necessary
            // on the shelf. Preserve those headings until the final reduction.
            let matches = if !episodes.is_empty()
                && scope.wants_genre(&genre)
                && (!scope.names_next_episode() || playback.progress.partly_watched())
            {
                matching_episodes(
                    &episodes, &playback, scope, &search, heading.0, heading.2, &genre,
                )
            } else {
                EpisodeMatches::default()
            };
            SeriesTitle {
                group,
                episodes,
                genre,
                progress: playback.progress,
                next: playback.next,
                heading,
                matches,
            }
        },
    );
    ProjectedTitles {
        films,
        series: shows,
        order,
    }
}

/// Builds the shelves for a scope (see [`Scope`]), search and sort order.
///
/// A series is on show when any of its episodes passes the scope and search; its cover always
/// describes the whole series (every episode in the library), and the series panel lists them
/// all.
pub fn build_shelf_view(
    catalog: &AxonDirectoryCatalog,
    query: &str,
    scope: &Scope,
    sort: SortMode,
) -> ShelfView {
    if *scope == Scope::Nothing {
        return ShelfView::default();
    }
    let titles = project_titles(
        catalog,
        query,
        scope,
        TitleView::Shelf,
        matches!(sort, SortMode::TitleAsc | SortMode::TitleDesc),
    );
    shelves_with_order(scope, sort, titles.films, titles.series, &titles.order)
}

fn shelves_with_order(
    scope: &Scope,
    sort: SortMode,
    films: Vec<MovieTitle<'_>>,
    series: Vec<SeriesTitle<'_>>,
    order: &MovieOrder<'_>,
) -> ShelfView {
    let movies = parallel::map_owned(
        films,
        |MovieTitle {
             key: record_key,
             record,
             title,
             label,
             genre: shelf,
             title_lower,
         }| {
            let (link, link_label) = record.info_link();
            let (series, part) = order
                .get(record_key.as_str())
                .map(|(name, part, _)| (name.clone(), *part))
                .unwrap_or_default();
            (
                shelf,
                Cover {
                    key: movie_cover_key(record_key),
                    is_series: false,
                    title: title.to_owned(),
                    title_from_file: title == record.raw_filename(),
                    label_year: None,
                    caption: label,
                    poster_url: crate::Core::posters::poster_address(record.poster_url())
                        .to_owned(),
                    poster_imdb_id: poster_lookup_id(record).to_owned(),
                    watched: record.is_watched(),
                    progress: String::new(),
                    next: String::new(),
                    matched_episode: false,
                    next_unwatched_key: None,
                    link_label,
                    has_link: !link.is_empty(),
                    title_lower,
                    year: record.start_year_num(),
                    rating: record.parsed_rating(),
                    series,
                    part,
                },
            )
        },
    );

    let mut shown = movies.len();
    // A movie-only result has no TV cover that could need a remake year.
    // If even one show matched, keep all hidden productions for comparison.
    let series = if series.iter().any(|show| show.matches.count != 0) {
        series
    } else {
        Vec::new()
    };
    let projected = parallel::map_owned(
        series,
        |SeriesTitle {
             group,
             episodes,
             genre: shelf,
             progress: status,
             next,
             heading: (show_name, title_from_file, year_display),
             matches,
         }| {
            let year = year_number(year_display);
            let production = (year != 0).then(|| (title_search_key(show_name), year));
            if matches.count == 0 {
                return (production, 0, None);
            }
            let group = group.as_str();
            let episodes = episodes.as_slice();
            let records = || episodes.iter().map(|(_, record)| *record);
            let matched_episode = matches.target.is_some();
            let (all_watched, progress) = status.badge();
            let (poster_url, poster_imdb_id) = group_poster_source(group, records());
            let (link, link_label) = series_open_link(records());
            // "ep": "2016 - 2025 · 9 episodes" does not fit under a cover.
            let episodes_label = if status.clips_only() {
                format!(
                    "{} {}",
                    status.total,
                    if status.total == 1 { "extra" } else { "extras" }
                )
            } else {
                format!("{} ep", status.total)
            };
            let years = if year_display.is_empty() {
                String::new()
            } else {
                format!("{year_display} · ")
            };
            let cover = Cover {
                key: series_cover_key(group),
                is_series: true,
                title: show_name.to_owned(),
                title_from_file,
                label_year: None,
                caption: format!("{years}{episodes_label}"),
                poster_url,
                poster_imdb_id,
                watched: all_watched,
                progress,
                next: if matched_episode {
                    episode_result_line(matches.target, episodes)
                } else if scope.names_next_episode() {
                    episode_result_line(next, episodes)
                } else {
                    String::new()
                },
                matched_episode,
                next_unwatched_key: if matched_episode {
                    matches.unwatched.cloned()
                } else {
                    next.filter(|(_, e)| !e.is_watched() && !status.clips_only())
                        .map(|(key, _)| key.clone())
                },
                link_label,
                has_link: !link.is_empty(),
                title_lower: search_key(show_name),
                year,
                rating: series_sort_rating(records()),
                series: String::new(),
                part: None,
            };
            (production, matches.count, Some((shelf, cover)))
        },
    );
    // Include hidden productions so a filter never loses a distinguishing
    // year. Reuse the folded keys when labelling visible covers.
    let mut start_years: HashMap<String, Option<u32>> = HashMap::new();
    for (production, count, _) in &projected {
        shown += *count;
        if let Some((name, year)) = production {
            start_years
                .entry(name.clone())
                .and_modify(|unique| {
                    if *unique != Some(*year) {
                        *unique = None;
                    }
                })
                .or_insert(Some(*year));
        }
    }
    let mut shows = Vec::new();
    for (production, _, visible) in projected {
        if let Some((shelf, mut cover)) = visible {
            if let Some((name, year)) = production
                && start_years.get(&name) == Some(&None)
            {
                cover.label_year = Some(year);
            }
            shows.push((shelf, cover));
        }
    }
    let mut sections = Vec::new();
    if !movies.is_empty() {
        sections.push(ShelfSection {
            title: MOVIES_SECTION,
            noun: ("movie", "movies"),
            shelves: into_shelves(movies, sort),
        });
    }
    if !shows.is_empty() {
        sections.push(ShelfSection {
            title: TV_SECTION,
            noun: ("show", "shows"),
            shelves: into_shelves(shows, sort),
        });
    }
    ShelfView { sections, shown }
}

/// One entry of the shelf list, in order: each section's heading, then (unless the section is
/// folded) each of its genres' headings, each followed by that genre's lines of covers.
#[derive(Debug, Clone, PartialEq)]
pub enum ShelfItem<'a> {
    /// "Movies ›" or "TV ›"; `expanded` is false when the section is folded to its heading.
    Section {
        section: &'a ShelfSection,
        expanded: bool,
    },
    /// A genre's heading.
    Genre(&'a Shelf),
    /// A line of up to `columns` covers of the genre above it.
    Covers(&'a [Cover]),
}

/// Lays the shelf view out as the shelf list's entries, with up to `columns` covers on a line.
/// `headings` says which headings come with them (see [`Headings`]); with section headings,
/// sections whose title is in `folded` show their heading only.
pub fn layout_items<'a>(
    view: &'a ShelfView,
    columns: usize,
    folded: &HashSet<String>,
    headings: Headings,
) -> Vec<ShelfItem<'a>> {
    let columns = columns.max(1);
    match headings {
        Headings::None => {
            return view
                .sections
                .iter()
                .flat_map(|section| &section.shelves)
                .flat_map(|shelf| shelf.covers.chunks(columns))
                .map(ShelfItem::Covers)
                .collect();
        }
        Headings::Genres => {
            let mut items = Vec::new();
            for shelf in view.sections.iter().flat_map(|section| &section.shelves) {
                items.push(ShelfItem::Genre(shelf));
                items.extend(shelf.covers.chunks(columns).map(ShelfItem::Covers));
            }
            return items;
        }
        Headings::SectionsAndGenres => {}
    }
    let mut items = Vec::new();
    for section in &view.sections {
        let expanded = !folded.contains(section.title);
        items.push(ShelfItem::Section { section, expanded });
        if !expanded {
            continue;
        }
        for shelf in &section.shelves {
            items.push(ShelfItem::Genre(shelf));
            items.extend(shelf.covers.chunks(columns).map(ShelfItem::Covers));
        }
    }
    items
}
