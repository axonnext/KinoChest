//! What the view covers: the sidebar's choice, the filter and the search together.
use super::*;

/// The parent of a Movies or Television selection in Browse.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BrowseFilter {
    #[default]
    Any,
    Unwatched,
    Watched,
    RecentlyAdded {
        now: u64,
    },
}

impl BrowseFilter {
    pub fn from_ui(group: i32, now: u64) -> Self {
        match group {
            1 => Self::Unwatched,
            2 => Self::Watched,
            3 => Self::RecentlyAdded { now },
            _ => Self::Any,
        }
    }

    fn admits(self, record: &AxonCatalogRecord) -> bool {
        match self {
            Self::Any => true,
            Self::Unwatched => !record.is_watched(),
            Self::Watched => record.is_watched(),
            Self::RecentlyAdded { now } => is_recent(record.added_unix_secs(), now),
        }
    }
}

/// What the shelf (or the list) shows: the sidebar's choice, or a search.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Scope {
    /// Expanding a group or media type alone does not select a view.
    #[default]
    Nothing,
    MovieGenre {
        genre: String,
        filter: BrowseFilter,
    },
    TvGenre {
        genre: String,
        filter: BrowseFilter,
    },
    AllMovies {
        filter: BrowseFilter,
    },
    AllTv {
        filter: BrowseFilter,
    },
    /// A search: it reaches across the whole library.
    Everything,
    /// Videos none of TMDB, TVDb, and OMDb could identify.
    Unmatched,
    /// All episode files without a displayed score, including unmatched files.
    MissingRatings,
    /// The TV series partly watched: some episodes watched, some still to watch.
    ContinueWatching,
}

/// How long a video stays in Recently Added after a scan adds it: 30 days.
pub const RECENTLY_ADDED_SECS: u64 = 30 * 24 * 60 * 60;

/// Zero means no date. Ignore future dates until the clock catches up.
fn is_recent(added: u64, now: u64) -> bool {
    added != 0
        && now
            .checked_sub(added)
            .is_some_and(|age| age <= RECENTLY_ADDED_SECS)
}

/// Track individual video transitions, even when a series stays in the sidebar.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RecentWindow {
    pub(super) checked_at: u64,
    pub(super) movies: Option<u64>,
    pub(super) television: Option<u64>,
}

impl RecentWindow {
    pub fn needs_refresh(&self, now: u64) -> bool {
        self.due(self.movies, now) || self.due(self.television, now)
    }

    fn due(&self, deadline: Option<u64>, now: u64) -> bool {
        now < self.checked_at || deadline.is_some_and(|at| now >= at)
    }

    /// Both counters share the sidebar, but the rows and covers belong to one media type.
    pub fn view_needs_refresh(&self, scope: &Scope, now: u64) -> bool {
        scope.is_recent()
            && self.due(
                if scope.wants_movies() {
                    self.movies
                } else {
                    self.television
                },
                now,
            )
    }

    /// Return membership and track the first second a video enters or leaves the window.
    pub(super) fn observe(&mut self, record: &AxonCatalogRecord) -> bool {
        let added = record.added_unix_secs();
        let recent = is_recent(added, self.checked_at);
        let change = if recent {
            // The thirtieth day is inclusive to the second.
            added.checked_add(RECENTLY_ADDED_SECS + 1)
        } else {
            (added > self.checked_at).then_some(added)
        };
        if let Some(at) = change {
            let deadline = match record {
                AxonCatalogRecord::Movie { .. } => &mut self.movies,
                AxonCatalogRecord::TvSeriesEpisode { .. } => &mut self.television,
            };
            *deadline = Some(deadline.map_or(at, |earliest| earliest.min(at)));
        }
        recent
    }
}

impl Scope {
    /// Genre tabs 1 and 2 and All tabs 5 and 6 use the same parent filter.
    /// Searches always span the library, leaving the sidebar selection intact.
    pub fn from_ui(view: i32, genre: &str, group: i32, query: &str, now: u64) -> Scope {
        if !query.trim().is_empty() {
            return Scope::Everything;
        }
        let filter = BrowseFilter::from_ui(group, now);
        match view {
            1 if !genre.is_empty() => Scope::MovieGenre {
                genre: genre.to_string(),
                filter,
            },
            2 if !genre.is_empty() => Scope::TvGenre {
                genre: genre.to_string(),
                filter,
            },
            4 => Scope::Unmatched,
            5 => Scope::AllMovies { filter },
            6 => Scope::AllTv { filter },
            7 => Scope::ContinueWatching,
            9 => Scope::MissingRatings,
            _ => Scope::Nothing,
        }
    }

    /// What the view is called above it: "Movies › Action", "Unwatched › Television › Comedy",
    /// "Watched › Movies › All", "Search results".
    pub fn title(&self) -> String {
        let path = |section: &str, genre: &str, filter: BrowseFilter| match filter {
            BrowseFilter::Any => format!("{section} › {genre}"),
            BrowseFilter::Unwatched => format!("Unwatched › {section} › {genre}"),
            BrowseFilter::Watched => format!("Watched › {section} › {genre}"),
            BrowseFilter::RecentlyAdded { .. } => format!("Recently Added › {section} › {genre}"),
        };
        match self {
            Scope::Nothing => String::new(),
            Scope::MovieGenre { genre, filter } => path(MOVIES_SECTION, genre, *filter),
            Scope::TvGenre { genre, filter } => path(TV_SECTION, genre, *filter),
            Scope::AllMovies { filter } => path(MOVIES_SECTION, ALL_GENRES, *filter),
            Scope::AllTv { filter } => path(TV_SECTION, ALL_GENRES, *filter),
            Scope::Everything => "Search results".to_string(),
            Scope::Unmatched => "Unmatched".to_string(),
            Scope::MissingRatings => "Missing Ratings".to_string(),
            Scope::ContinueWatching => "Continue Watching".to_string(),
        }
    }

    /// One genre: its title names it, so the shelf needs no headings.
    pub fn is_genre(&self) -> bool {
        matches!(self, Scope::MovieGenre { .. } | Scope::TvGenre { .. })
    }

    /// The headings the shelf shows: none for one genre (the view's title names it), each
    /// genre's for All under Movies or Television and for Continue Watching (the title names
    /// the section), and sections and their genres for a search or Unmatched.
    pub fn headings(&self) -> Headings {
        match self {
            Scope::Nothing | Scope::MovieGenre { .. } | Scope::TvGenre { .. } => Headings::None,
            Scope::AllMovies { .. }
            | Scope::AllTv { .. }
            | Scope::MissingRatings
            | Scope::ContinueWatching => Headings::Genres,
            Scope::Everything | Scope::Unmatched => Headings::SectionsAndGenres,
        }
    }

    pub(super) fn browse_filter(&self) -> BrowseFilter {
        match self {
            Scope::MovieGenre { filter, .. }
            | Scope::TvGenre { filter, .. }
            | Scope::AllMovies { filter }
            | Scope::AllTv { filter } => *filter,
            _ => BrowseFilter::Any,
        }
    }

    pub fn is_recent(&self) -> bool {
        matches!(self.browse_filter(), BrowseFilter::RecentlyAdded { .. })
    }

    /// Media type and genre are checked separately by both Shelf and List.
    pub fn admits(&self, record: &AxonCatalogRecord) -> bool {
        match self {
            Scope::Unmatched => !record.has_match(),
            Scope::MissingRatings => record.missing_episode_rating(),
            _ => self.browse_filter().admits(record),
        }
    }

    pub fn wants_movies(&self) -> bool {
        !matches!(
            self,
            Scope::Nothing
                | Scope::TvGenre { .. }
                | Scope::AllTv { .. }
                | Scope::ContinueWatching
                | Scope::MissingRatings
        )
    }

    /// A filtered TV result represents specific episodes. Opening the
    /// show should reveal one of them, even if season one is complete.
    pub(crate) fn targets_filtered_episode(&self) -> bool {
        *self == Scope::Unmatched
            || (matches!(self, Scope::AllTv { .. } | Scope::TvGenre { .. })
                && self.browse_filter() != BrowseFilter::Any)
    }

    /// Whether the series on show name their next episode (Continue Watching).
    pub fn names_next_episode(&self) -> bool {
        *self == Scope::ContinueWatching
    }

    /// Whether what the view holds depends on what is watched (a genre or All under Unwatched
    /// or Watched, Continue Watching), so that marking a title watched or unwatched rebuilds
    /// the view rather than changing its cover or row in place.
    pub fn follows_watched(&self) -> bool {
        *self == Scope::ContinueWatching
            || matches!(
                self.browse_filter(),
                BrowseFilter::Unwatched | BrowseFilter::Watched
            )
    }

    pub fn wants_series(&self) -> bool {
        !matches!(
            self,
            Scope::Nothing | Scope::MovieGenre { .. } | Scope::AllMovies { .. }
        )
    }

    /// Whether a title on `shelf` belongs to this scope's genre (any genre for other scopes).
    pub fn wants_genre(&self, shelf: &str) -> bool {
        match self {
            Scope::MovieGenre { genre, .. } | Scope::TvGenre { genre, .. } => {
                same_genre(genre, shelf)
            }
            _ => true,
        }
    }
}
