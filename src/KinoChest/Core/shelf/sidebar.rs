//! The genres and counts in the sidebar, and the library's figures, from one pass over the
//! catalogue.
use super::*;

/// A series as the sidebar sees it: its genre (see [`series_shelf`]), whether every one of its
/// episodes is watched, and whether any is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeriesSummary {
    pub shelf: String,
    pub all_watched: bool,
    pub any_watched: bool,
    pub any_recent: bool,
}

impl SeriesSummary {
    pub(super) fn of(episodes: &mut [(&String, &AxonCatalogRecord)], any_recent: bool) -> Self {
        sort_series_episodes(episodes);
        let mut progress = SeriesProgress::default();
        let mut genres = SeriesGenres::default();
        visit_playback(episodes, |_, kind, extra, (_, row)| {
            progress.observe(kind, row.is_watched());
            genres.include(row, extra, false);
        });
        Self {
            any_recent,
            shelf: genres.shelf(),
            all_watched: progress.clips_only() || progress.complete(),
            any_watched: !progress.clips_only() && progress.watched > 0,
        }
    }
}

/// Genres with how many titles each has, in the shelves' order (alphabetical, [`UNSORTED_SHELF`]
/// last).
pub type GenreList = Vec<(String, usize)>;

/// The genres under Movies and under Television, with how many movies or series each has. For
/// the sidebar.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct GenreCounts {
    pub movies: GenreList,
    pub television: GenreList,
}

impl GenreCounts {
    /// How many movies (or series) all the genres hold together.
    pub fn total(genres: &[(String, usize)]) -> usize {
        genres.iter().map(|(_, count)| count).sum()
    }
}

fn in_shelf_order(mut list: GenreList) -> GenreList {
    list.sort_by_cached_key(|(name, _)| (name == UNSORTED_SHELF, search_key(name)));
    list
}

/// Counts for each Browse group and the time when the recent counts need updating.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SidebarGenres {
    /// Every movie and series.
    pub all: GenreCounts,
    /// The movies not watched yet, and the series with an episode still to watch.
    pub unwatched: GenreCounts,
    /// The movies watched, and the series with an episode watched.
    pub watched: GenreCounts,
    pub recent: GenreCounts,
    pub window: RecentWindow,
}

impl SidebarGenres {
    pub fn of(&self, filter: BrowseFilter) -> &GenreCounts {
        match filter {
            BrowseFilter::Any => &self.all,
            BrowseFilter::Unwatched => &self.unwatched,
            BrowseFilter::Watched => &self.watched,
            BrowseFilter::RecentlyAdded { .. } => &self.recent,
        }
    }
}

/// Each filter gets its own display label. A hidden title must not choose the spelling
/// of a custom genre in the sidebar while its shelf uses the visible titles only.
#[derive(Default)]
struct Tally {
    all: (String, usize),
    unwatched: (String, usize),
    watched: (String, usize),
    recent: (String, usize),
}

impl Tally {
    fn include(&mut self, name: &str, any_watched: bool, all_watched: bool, recent: bool) {
        if recent {
            *genre_bucket(&mut self.recent, name) += 1;
        }
        *genre_bucket(&mut self.all, name) += 1;
        if !all_watched {
            *genre_bucket(&mut self.unwatched, name) += 1;
        }
        if any_watched {
            *genre_bucket(&mut self.watched, name) += 1;
        }
    }
}

/// An expiry tick only needs the Browse groups. Skip match and rating
/// checks when the catalogue itself has not changed.
pub fn sidebar_genres(catalog: &AxonDirectoryCatalog, now: u64) -> SidebarGenres {
    tally_browse::<false>(catalog, now).0
}

/// Full refresh. Count every file for storage, including clips, but reuse
/// the sidebar's resolved shows and playable episodes for Continue Watching.
pub fn browse_summary(
    catalog: &AxonDirectoryCatalog,
    now: u64,
) -> (SidebarGenres, LibraryStats, usize) {
    tally_browse::<true>(catalog, now)
}

fn tally_browse<const WITH_STATS: bool>(
    catalog: &AxonDirectoryCatalog,
    now: u64,
) -> (SidebarGenres, LibraryStats, usize) {
    enum Title {
        Movie { name: String, folded: String },
        Episode(String),
    }

    let mut window = RecentWindow {
        checked_at: now,
        ..RecentWindow::default()
    };
    let mut movies = HashMap::<String, Tally>::new();
    let mut groups = HashMap::<String, (Vec<_>, bool)>::new();
    let mut stats = LibraryStats::default();

    // Resolve each series identity once. Limit temporary names, folded
    // genres and match results to one batch even in an all-movie library.
    parallel::project(
        catalog.entries.iter(),
        128,
        |(key, row)| {
            let title = match catalog.series_links.key(row) {
                Some(group) => Title::Episode(group),
                None => {
                    let name = shelf_of(row);
                    let folded = search_key(&name);
                    Title::Movie { name, folded }
                }
            };
            let unmatched = WITH_STATS && !row.has_match();
            let missing = WITH_STATS && row.missing_episode_rating();
            (key, row, title, unmatched, missing)
        },
        |(key, row, title, unmatched, missing)| {
            // Even when the show already has a new episode another one
            // can expire first. Keep the earliest deadline in each branch.
            let recent = window.observe(row);
            if WITH_STATS {
                stats.unmatched_count += usize::from(unmatched);
            }
            match title {
                Title::Movie { name, folded } => {
                    if WITH_STATS {
                        stats.movie_count += 1;
                        stats.movies_size.include(row.fingerprint());
                    }
                    let watched = row.is_watched();
                    movies
                        .entry(folded)
                        .or_default()
                        .include(&name, watched, watched, recent);
                }
                Title::Episode(group) => {
                    if WITH_STATS {
                        stats.episode_count += 1;
                        stats.television_size.include(row.fingerprint());
                        stats.missing_rating_count += usize::from(missing);
                    }
                    let (episodes, any_recent) = groups.entry(group).or_default();
                    episodes.push((key, row));
                    *any_recent |= recent;
                }
            }
        },
    );
    stats.series_count = groups.len();
    let mut partly_watched = 0;
    let mut television = HashMap::<String, Tally>::new();
    // Once grouped, names are no longer needed. Reduce each show directly
    // into its genre without building another table keyed by series ID.
    let mut series = groups.into_values();
    while series.len() != 0 {
        let batch: Vec<_> = series.by_ref().take(parallel::ROW_BATCH).collect();
        for (folded, summary) in parallel::map_owned(batch, |(mut episodes, any_recent)| {
            let summary = SeriesSummary::of(&mut episodes, any_recent);
            (search_key(&summary.shelf), summary)
        }) {
            if WITH_STATS && summary.any_watched && !summary.all_watched {
                partly_watched += 1;
            }
            television.entry(folded).or_default().include(
                &summary.shelf,
                summary.any_watched,
                summary.all_watched,
                summary.any_recent,
            );
        }
    }
    let (movies, unwatched_movies, watched_movies, recent_movies) = split_tallies(movies);
    let (television, unwatched_television, watched_television, recent_television) =
        split_tallies(television);
    let genres = SidebarGenres {
        window,
        recent: GenreCounts {
            movies: recent_movies,
            television: recent_television,
        },
        all: GenreCounts { movies, television },
        unwatched: GenreCounts {
            movies: unwatched_movies,
            television: unwatched_television,
        },
        watched: GenreCounts {
            movies: watched_movies,
            television: watched_television,
        },
    };
    (genres, stats, partly_watched)
}

/// Keep each group's spelling and sort order independent of hidden titles.
fn split_tallies(tallies: HashMap<String, Tally>) -> (GenreList, GenreList, GenreList, GenreList) {
    let mut recent = Vec::new();
    let mut all = Vec::with_capacity(tallies.len());
    let mut unwatched = Vec::new();
    let mut watched = Vec::new();
    for tally in tallies.into_values() {
        if tally.recent.1 > 0 {
            recent.push(tally.recent);
        }
        if tally.unwatched.1 > 0 {
            unwatched.push(tally.unwatched);
        }
        if tally.watched.1 > 0 {
            watched.push(tally.watched);
        }
        all.push(tally.all);
    }
    (
        in_shelf_order(all),
        in_shelf_order(unwatched),
        in_shelf_order(watched),
        in_shelf_order(recent),
    )
}
