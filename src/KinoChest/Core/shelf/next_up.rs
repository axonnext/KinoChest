//! What is next to watch, for Continue Watching and Surprise Me.
use super::*;

/// What to watch next, as Surprise Me picks it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NextUp {
    /// A movie, by record key.
    Movie(String),
    /// An episode (by record key) of a series (by group key).
    Episode { series: String, episode: String },
}

impl NextUp {
    /// The file that opens, independent of the current series provider ID.
    pub fn video_key(&self) -> &str {
        match self {
            Self::Movie(key) => key,
            Self::Episode { episode, .. } => episode,
        }
    }
}

/// Every movie series in the library (see [`resolve_order`], all the movies sorted together),
/// with its movies' record keys in the series' order: release order, or its files' numbers
/// (see [`compare_places`]).
#[cfg(test)]
pub fn movie_series_lineups(catalog: &AxonDirectoryCatalog) -> HashMap<String, Vec<String>> {
    lineups_for(movie_order(catalog))
        .into_iter()
        .map(|(series, films)| {
            (
                series,
                films.into_iter().map(|(key, _)| key.to_owned()).collect(),
            )
        })
        .collect()
}

// Complete line-ups remain an independent reference for collection order.
#[cfg(test)]
pub(super) fn lineups_for(
    order: MovieOrder<'_>,
) -> HashMap<String, Vec<(&str, &AxonCatalogRecord)>> {
    struct Member<'a> {
        key: &'a str,
        record: &'a AxonCatalogRecord,
        series: String,
        title: String,
        year: u32,
        part: Option<u32>,
    }
    let mut members = parallel::map_owned(
        order.into_iter().collect(),
        |(key, (series, part, record))| {
            let AxonCatalogRecord::Movie { title, .. } = record else {
                unreachable!("only movies have collection membership")
            };
            Member {
                key,
                record,
                series,
                part,
                title: search_key(movie_name(title, record.raw_filename())),
                year: record.start_year_num(),
            }
        },
    );
    // Only the order within a collection is observable. Every member has
    // the same collection title and start year, so no place index is needed.
    parallel::sort_by(&mut members, |a, b| {
        a.series
            .cmp(&b.series)
            .then_with(|| a.part.cmp(&b.part))
            .then_with(|| a.year.cmp(&b.year))
            .then_with(|| a.title.cmp(&b.title))
            .then_with(|| a.key.cmp(b.key))
    });
    let mut lineups: HashMap<String, Vec<_>> = HashMap::new();
    for member in members {
        lineups
            .entry(member.series)
            .or_default()
            .push((member.key, member.record));
    }
    lineups
}

// Field order matches a collection’s release order. The full key breaks
// ties between copies with identical parts, years and folded titles.
#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct MovieRelease<'a> {
    part: Option<u32>,
    year: u32,
    title: String,
    key: &'a str,
}

// In priority order. An exact filename that has already been watched
// blocks unrelated parts, but another unwatched copy can still win.
#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum CollectionPick<'a> {
    Named(MovieRelease<'a>),
    WatchedName,
    Other(MovieRelease<'a>),
}

/// A visible collection needs only its earliest eligible movie. Let the
/// workers discard ineligible members and prepare the remaining sort keys
/// in bounded batches. Keep one decision across all batches and shelves.
fn collection_picks<'a>(
    order: &'a MovieOrder<'a>,
    view: &ShelfView,
    scope: &Scope,
    query: &str,
) -> HashMap<&'a str, CollectionPick<'a>> {
    if order.is_empty() {
        return HashMap::new();
    }
    let visible: HashSet<_> = view
        .sections
        .iter()
        .flat_map(|section| &section.shelves)
        .flat_map(|shelf| &shelf.covers)
        .filter(|cover| !cover.series.is_empty())
        .map(|cover| cover.series.as_str())
        .collect();
    if visible.is_empty() {
        return HashMap::new();
    }
    let text = search_key(models::unquote_video_search(query));
    let mut picks = HashMap::with_capacity(visible.len());
    parallel::select(
        order.iter(),
        128,
        |(&key, (series, part, record))| {
            let series = series.as_str();
            if !visible.contains(series) || !scope.admits(record) {
                return None;
            }
            let named = !text.is_empty() && matches_search_key(record.raw_filename(), &text);
            if record.is_watched() {
                return named.then_some((series, CollectionPick::WatchedName));
            }
            let AxonCatalogRecord::Movie { title, .. } = record else {
                unreachable!("only movies have collection membership")
            };
            let release = MovieRelease {
                part: *part,
                year: record.start_year_num(),
                title: search_key(movie_name(title, record.raw_filename())),
                key,
            };
            let pick = if named {
                CollectionPick::Named(release)
            } else {
                CollectionPick::Other(release)
            };
            Some((series, pick))
        },
        |(series, pick)| match picks.entry(series) {
            std::collections::hash_map::Entry::Vacant(slot) => {
                slot.insert(pick);
            }
            std::collections::hash_map::Entry::Occupied(mut slot) => {
                if pick < *slot.get() {
                    slot.insert(pick);
                }
            }
        },
    );
    picks
}

/// What is next to watch among the titles a view shows (the same scope and search as
/// [`build_shelf_view`]), in the view's order: an unwatched movie of no series; for a series of
/// movies with any movie on show, its first eligible unwatched movie in the series' order
/// (see [`collection_picks`]), even across genres. Date and status filters still apply.
/// A complete filename limits that collection's choice to files with that name.
/// For TV, take the first unwatched episode within the filter or search, otherwise the first unwatched episode
/// (see [`next_episode`]). A series is one choice, however many of its titles show, and
/// nothing comes of a series that is all watched.
pub fn next_to_watch(catalog: &AxonDirectoryCatalog, query: &str, scope: &Scope) -> Vec<NextUp> {
    if *scope == Scope::Nothing {
        return Vec::new();
    }
    // A pasted path explicitly selects one file. Otherwise resolve the
    // catalogue once and reuse the same memberships on both sides of the
    // filter, including collections split across several shelves.
    let titles = project_titles(
        catalog,
        query,
        scope,
        TitleView::Surprise,
        !models::is_video_path_query(query),
    );
    let view = shelves_with_order(
        scope,
        SortMode::TitleAsc,
        titles.films,
        titles.series,
        &titles.order,
    );
    let mut collections = collection_picks(&titles.order, &view, scope, query);
    let mut picks = Vec::new();
    let covers = view
        .sections
        .iter()
        .flat_map(|section| &section.shelves)
        .flat_map(|shelf| &shelf.covers);
    for cover in covers {
        match cover_target(&cover.key) {
            Some(CoverTarget::Movie(key)) => {
                if cover.series.is_empty() {
                    if !cover.watched {
                        picks.push(NextUp::Movie(key.to_owned()));
                    }
                } else if let Some(CollectionPick::Named(next) | CollectionPick::Other(next)) =
                    collections.remove(cover.series.as_str())
                {
                    // The first cover determines the collection’s place in
                    // the view. Later covers cannot add a second choice.
                    picks.push(NextUp::Movie(next.key.to_owned()));
                }
            }
            Some(CoverTarget::Series(group)) => {
                // The shelf already contains exactly one cover per TV group.
                if let Some(next) = &cover.next_unwatched_key {
                    picks.push(NextUp::Episode {
                        series: group.to_string(),
                        episode: next.clone(),
                    });
                }
            }
            None => {}
        }
    }
    picks
}

/// Surprise Me's pick among `choices` (see [`next_to_watch`]), by a random `seed`: never the
/// same as the `last` pick while there is another to choose. `None` when there is no choice.
pub fn surprise_pick<'a>(
    choices: &'a [NextUp],
    seed: u64,
    last: Option<&NextUp>,
) -> Option<&'a NextUp> {
    let Some(last) = last.filter(|_| choices.len() > 1) else {
        return (!choices.is_empty()).then(|| &choices[(seed % choices.len() as u64) as usize]);
    };
    let previous = last.video_key();
    let mut fresh = choices.iter().filter(|pick| pick.video_key() != previous);
    let count = fresh.clone().count();
    if count == 0 {
        return None;
    }
    fresh.nth((seed % count as u64) as usize)
}
