//! The search box: titles, episodes, years, IDs and pasted paths.
use super::*;

/// Compare canonically equivalent accents and Unicode case variants using one
/// key. Keep the original spelling on screen and the actual paths on disk.
pub(crate) fn search_key(text: &str) -> String {
    if text.is_ascii() {
        return text.to_ascii_lowercase();
    }
    let normalizer = icu_normalizer::ComposingNormalizer::new_nfc();
    unicase::UniCase::new(normalizer.normalize(text)).to_folded_case()
}

/// Compare against an already folded query without allocating one string
/// per record in the common ASCII case.
pub(crate) fn matches_search_key(name: &str, folded: &str) -> bool {
    if name.is_ascii() {
        name.eq_ignore_ascii_case(folded)
    } else {
        search_key(name) == folded
    }
}

/// `text` in other letter cases, for tests that a comparison ignores case: all capitals, all
/// small letters, each letter's case swapped, and every other letter raised.
#[cfg(test)]
pub(crate) fn case_variants(text: &str) -> [String; 4] {
    let upper = |c: char| c.to_uppercase().collect::<String>();
    let lower = |c: char| c.to_lowercase().collect::<String>();
    [
        text.to_uppercase(),
        text.to_lowercase(),
        text.chars()
            .map(|c| if c.is_uppercase() { lower(c) } else { upper(c) })
            .collect(),
        text.chars()
            .enumerate()
            .map(|(at, c)| if at % 2 == 0 { upper(c) } else { lower(c) })
            .collect(),
    ]
}

/// A pasted title can use a typographic apostrophe where the catalogue
/// uses a straight one. Keep this comparison out of file and folder keys.
pub(crate) fn title_search_key(text: &str) -> String {
    let key = search_key(text);
    if key.contains('’') {
        key.replace('’', "'")
    } else {
        key
    }
}

/// A pasted path selects a single catalogue key. A full filename can
/// select files in several folders, but never a longer filename as well.
pub(crate) enum CatalogQuery {
    Text(EpisodeQuery),
    Filename(String),
    Path(Option<String>),
}

impl CatalogQuery {
    pub(crate) fn new(catalog: &AxonDirectoryCatalog, query: &str) -> Self {
        let text = models::unquote_video_search(query);
        if models::is_video_path_query(text) {
            let key = models::pasted_file(text, &catalog.library_root, catalog.entries.keys());
            Self::Path(key.cloned())
        } else {
            let text = search_key(text);
            // Resolve a complete filename across the whole catalogue before
            // grouping shows. Without an exact name, keep ordinary text search.
            if models::video_search_name(&text)
                && parallel::any(catalog.entries.values(), 256, |record| {
                    matches_search_key(record.raw_filename(), &text)
                })
            {
                return Self::Filename(text);
            }
            let kind = TvSearch::new(&text);
            Self::Text(EpisodeQuery {
                title_text: title_search_key(&text),
                text,
                kind,
            })
        }
    }

    /// The displayed shelf (including Unsorted) is searchable alongside
    /// the provider's genres. Use the same fields for covers and list rows.
    pub(crate) fn matches_movie(
        &self,
        key: &str,
        display_title: &str,
        record: &AxonCatalogRecord,
        shelf: &str,
    ) -> bool {
        match self {
            Self::Path(file) => file.as_deref() == Some(key),
            Self::Filename(file) => matches_search_key(record.raw_filename(), file),
            Self::Text(query) => {
                let text = &query.text;
                if text.is_empty() {
                    return true;
                }
                // If a movie has no title, its caption is a filename too.
                let title_match = match record {
                    AxonCatalogRecord::Movie { title, .. } if scores::missing(title) => {
                        search_key(display_title).contains(text)
                    }
                    _ => title_search_key(display_title).contains(&query.title_text),
                };
                title_match
                    || [record.raw_filename(), shelf]
                        .iter()
                        .any(|field| search_key(field).contains(text))
                    || search_key(&genre_text(record)).contains(text)
            }
        }
    }
}

/// Classify a search once per view. Only titles, filenames and genre text
/// are searchable. No variant looks up a season or an episode position.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum TvSearch {
    Text,
    NumericTitle,
    NumberedFilename,
    Position,
}

pub(crate) struct EpisodeQuery {
    text: String,
    title_text: String,
    kind: TvSearch,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum EpisodeHit {
    Partial,
    Title,
    Filename,
}

impl TvSearch {
    pub(crate) fn new(text: &str) -> Self {
        // A video can have a numeric extension such as .264.
        if release_name::numbered_filename_query(text) {
            Self::NumberedFilename
        } else if !release_name::number_only_query(text) {
            Self::Text
        } else if release_name::numeric_title_query(text) {
            Self::NumericTitle
        } else {
            Self::Position
        }
    }
}

/// A start year identifies the show even when List displays its full
/// run. Require a complete name and year, never an end year or a fragment.
pub(crate) fn names_series_start(folded_query: &str, title: &str, years: &str) -> bool {
    folded_query
        .strip_suffix(')')
        .and_then(|text| text.rsplit_once(" ("))
        .is_some_and(|(name, year)| {
            !name.is_empty()
                && first_year(years) == Some(year)
                && !scores::missing(title)
                && title_search_key(title.trim()) == name
        })
}

impl EpisodeQuery {
    fn names_show(&self, title: &str, years: &str) -> bool {
        let title = title.trim();
        !scores::missing(title)
            && (title_search_key(title) == self.title_text
                || title_search_key(&movie_display_title(title, years)) == self.title_text
                || names_series_start(&self.title_text, title, years))
    }

    fn matches_show(&self, title: &str, years: &str) -> bool {
        if scores::missing(title) {
            return false;
        }
        match self.kind {
            TvSearch::NumericTitle => title.trim() == self.text,
            TvSearch::Text => {
                title_search_key(&movie_display_title(title, years)).contains(&self.title_text)
                    || names_series_start(&self.title_text, title, years)
            }
            _ => false,
        }
    }

    fn matches_series(
        &self,
        episodes: &[(&String, &AxonCatalogRecord)],
        displayed: &str,
        years: &str,
    ) -> bool {
        if !self.matches_show(displayed, years) {
            return false;
        }
        // An untitled series borrows its first filename for display. Keep
        // the complete year-labelled row searchable as a show, but treat
        // the filename itself just like every other file in the series.
        !series_name(episodes.iter().map(|(_, record)| *record)).is_empty()
            || (models::known_year_display(years)
                && search_key(&movie_display_title(displayed, years)) == self.text)
    }

    fn episode_hit(&self, raw_filename: &str, episode_name: &str) -> Option<EpisodeHit> {
        let filename = matches!(self.kind, TvSearch::Text | TvSearch::NumberedFilename)
            .then(|| search_key(raw_filename));
        if filename.as_ref() == Some(&self.text) {
            return Some(EpisodeHit::Filename);
        }
        if self.kind == TvSearch::NumberedFilename {
            return None;
        }
        let title = models::episode_title(episode_name).map(title_search_key);
        if title.as_ref() == Some(&self.title_text) {
            return Some(EpisodeHit::Title);
        }
        (self.kind == TvSearch::Text
            && (filename.is_some_and(|name| name.contains(&self.text))
                || title.is_some_and(|name| name.contains(&self.title_text))))
        .then_some(EpisodeHit::Partial)
    }
}

/// The result count includes all matching copies. A search for a show or
/// genre leaves the usual whole-show actions in place.
#[derive(Default)]
pub(crate) struct EpisodeMatches<'a> {
    pub count: usize,
    pub target: Option<(&'a String, &'a AxonCatalogRecord)>,
    pub unwatched: Option<&'a String>,
}

/// A single show can account for most of a library. Reduce each range on
/// the shared workers and combine results in season order. Nested calls
/// inside a parallel pass over shows run on their existing worker.
fn episode_ranges<'a, T: Send>(
    episodes: &[(&'a String, &'a AxonCatalogRecord)],
    inspect: impl Fn(&[(&'a String, &'a AxonCatalogRecord)]) -> T + Sync,
    mut accept: impl FnMut(T),
) {
    const GRAIN: usize = 128;
    for window in episodes.chunks(parallel::ROW_BATCH) {
        if window.len() < GRAIN * 2 || crate::Core::resources::local_limit() == 1 {
            accept(inspect(window));
        } else {
            for part in parallel::map_ranges(window.len(), window.len() / GRAIN, |range| {
                inspect(&window[range])
            }) {
                accept(part);
            }
        }
    }
}

/// The input follows the season tabs and the order within each season.
/// A batch imported together shares a date, so retain the first episode
/// in that batch. Surprise Me follows story order within the filter.
pub(crate) fn filtered_episodes<'a>(
    episodes: &[(&'a String, &'a AxonCatalogRecord)],
    playback: &SeriesPlayback<'a>,
    scope: &Scope,
) -> EpisodeMatches<'a> {
    debug_assert!(scope.targets_filtered_episode());
    let mut matches = EpisodeMatches::default();
    let progress = playback.progress;
    // For watched filters for_scope has already removed non-playable
    // files. A completed show's replay target is not an unwatched file.
    if progress.total == episodes.len() && !progress.clips_only() {
        match scope.browse_filter() {
            BrowseFilter::Unwatched => {
                matches.count = progress.total - progress.watched;
                if matches.count > 0 {
                    matches.target = playback.next;
                    matches.unwatched = playback.next.map(|(key, _)| key);
                }
                return matches;
            }
            BrowseFilter::Watched => {
                matches.count = progress.watched;
                if matches.count > 0 {
                    matches.target = episodes.iter().copied().find(|(_, row)| row.is_watched());
                }
                return matches;
            }
            _ => {}
        }
    }
    let recent = scope.is_recent();
    let all_playable = playback.preferred.is_none() && !progress.clips_only();
    let newer = |current: &AxonCatalogRecord, row: &AxonCatalogRecord| {
        recent && row.added_unix_secs() > current.added_unix_secs()
    };
    episode_ranges(
        episodes,
        |rows| {
            let mut part = EpisodeMatches::default();
            for &(key, row) in rows {
                if scope.admits(row) {
                    part.count += 1;
                    if part.target.is_none_or(|(_, old)| newer(old, row)) {
                        part.target = Some((key, row));
                    }
                    if all_playable && part.unwatched.is_none() && !row.is_watched() {
                        part.unwatched = Some(key);
                    }
                }
            }
            part
        },
        |part| {
            matches.count += part.count;
            if let Some((key, row)) = part.target
                && matches.target.is_none_or(|(_, old)| newer(old, row))
            {
                matches.target = Some((key, row));
            }
            matches.unwatched = matches.unwatched.or(part.unwatched);
        },
    );
    // Only a mixed show needs a separate search among its primary files.
    // A newer extra may be the visible target but cannot replace the first
    // eligible regular episode in Surprise Me.
    if let Some(primary) = &playback.preferred {
        let first = primary
            .iter()
            .copied()
            .find(|(_, row)| !row.is_watched() && scope.admits(row));
        matches.unwatched = first.map(|(key, _)| key);
        if scope.browse_filter() == BrowseFilter::Unwatched && first.is_some() {
            matches.target = first;
        }
    }
    matches
}

/// Search one contiguous part of a show. Count every match, but keep only
/// the first target and the first unwatched copy at the best rank.
struct EpisodeHits<'a> {
    result: EpisodeMatches<'a>,
    best: EpisodeHit,
    whole_show: bool,
}

impl<'a> EpisodeHits<'a> {
    // Pieces arrive in season order. A stronger later match replaces both
    // targets, while a tied piece can supply a missing unwatched copy.
    fn append(&mut self, later: Self) {
        self.whole_show |= later.whole_show;
        self.result.count += later.result.count;
        match later.best.cmp(&self.best) {
            Ordering::Greater => {
                self.best = later.best;
                self.result.target = later.result.target;
                self.result.unwatched = later.result.unwatched;
            }
            Ordering::Equal => {
                self.result.target = self.result.target.or(later.result.target);
                self.result.unwatched = self.result.unwatched.or(later.result.unwatched);
            }
            Ordering::Less => {}
        }
    }
}

fn search_episodes<'a>(
    episodes: &[(&'a String, &'a AxonCatalogRecord)],
    scope: &Scope,
    query: &EpisodeQuery,
    shared: bool,
) -> EpisodeHits<'a> {
    let mut result = EpisodeMatches::default();
    let mut whole_show = shared;
    let mut best = EpisodeHit::Partial;
    // Missing Ratings still has to inspect each episode's score, even
    // when there is no search text to compare.
    if query.text.is_empty() {
        result.count = episodes.iter().filter(|(_, row)| scope.admits(row)).count();
        return EpisodeHits {
            result,
            best,
            whole_show,
        };
    }
    // Neighbouring episodes usually share the same title and genres. Cache
    // just the last comparison, preserving translated aliases and overrides.
    let mut previous_show = None;
    let mut previous_genre = None;
    for &(key, record) in episodes {
        let AxonCatalogRecord::TvSeriesEpisode {
            show_name,
            year_display,
            episode_name,
            raw_filename,
            ..
        } = record
        else {
            continue;
        };
        if !scope.admits(record) {
            continue;
        }
        // A partial match on the show or its genre keeps the show in the
        // results. It must not hide an exact episode title in the same show.
        let series_hit = shared
            || match previous_show {
                Some((name, years, hit)) if name == show_name && years == year_display => hit,
                _ => {
                    let hit = query.matches_show(show_name, year_display);
                    previous_show = Some((show_name, year_display, hit));
                    hit
                }
            }
            || (query.kind == TvSearch::Text && {
                let genre = &record.details().genre;
                match previous_genre {
                    Some((old, hit)) if old == genre => hit,
                    _ => {
                        let hit = search_key(&genre_text(record)).contains(&query.text);
                        previous_genre = Some((genre, hit));
                        hit
                    }
                }
            });
        let hit = query.episode_hit(raw_filename, episode_name);
        whole_show |= series_hit;
        if series_hit || hit.is_some() {
            result.count += 1;
        }
        let Some(hit) = hit else { continue };
        // Count every match, but open a complete filename before a title,
        // and a complete title before a partial match. Surprise Me can use
        // another copy of the best match, never an unrelated partial hit.
        if hit > best {
            best = hit;
            result.target = None;
            result.unwatched = None;
        }
        if hit == best {
            result.target.get_or_insert((key, record));
            if !record.is_watched() {
                result.unwatched.get_or_insert(key);
            }
        }
    }
    EpisodeHits {
        result,
        best,
        whole_show,
    }
}

/// Both views pass the same season-ordered rows. Decide which file to open
/// while counting them, including whether a different copy is still unwatched.
pub(crate) fn matching_episodes<'a>(
    episodes: &[(&'a String, &'a AxonCatalogRecord)],
    playback: &SeriesPlayback<'a>,
    scope: &Scope,
    query: &CatalogQuery,
    show_name: &str,
    years: &str,
    shelf: &str,
) -> EpisodeMatches<'a> {
    let mut result = EpisodeMatches::default();
    let query = match query {
        CatalogQuery::Path(file) => {
            if let Some(file) = file
                && let Some(&(key, record)) = episodes.iter().find(|(key, _)| *key == file)
                && scope.admits(record)
            {
                result.count = 1;
                result.target = Some((key, record));
                result.unwatched = (!record.is_watched()).then_some(key);
            }
            return result;
        }
        CatalogQuery::Filename(file) => {
            parallel::select(
                episodes.iter().copied(),
                256,
                |(key, record)| {
                    (scope.admits(record) && matches_search_key(record.raw_filename(), file))
                        .then_some((key, record))
                },
                |(key, record)| {
                    result.count += 1;
                    result.target.get_or_insert((key, record));
                    if !record.is_watched() {
                        result.unwatched.get_or_insert(key);
                    }
                },
            );
            return result;
        }
        CatalogQuery::Text(text) => text,
    };
    if query.kind == TvSearch::Position {
        return result;
    }
    if query.text.is_empty() {
        if scope.targets_filtered_episode() {
            return filtered_episodes(episodes, playback, scope);
        }
        if *scope != Scope::MissingRatings && scope.browse_filter() == BrowseFilter::Any {
            result.count = episodes.len();
            return result;
        }
    }
    let shared = query.text.is_empty()
        || query.matches_series(episodes, show_name, years)
        || (query.kind == TvSearch::Text && search_key(shelf).contains(&query.text));
    let mut hits = EpisodeHits {
        result,
        best: EpisodeHit::Partial,
        whole_show: shared,
    };
    episode_ranges(
        episodes,
        |rows| search_episodes(rows, scope, query, shared),
        |part| hits.append(part),
    );
    let EpisodeHits {
        mut result,
        best,
        whole_show,
    } = hits;
    // Look for exact aliases only when an episode title competes with a
    // show match. A partial match on the cover can mask an exact alias
    // recorded against another episode. A complete filename still wins.
    let names_series = || {
        query.names_show(
            series_name(episodes.iter().map(|(_, record)| *record)),
            years,
        ) || {
            let mut previous = None;
            episodes.iter().any(|&(_, record)| {
                let AxonCatalogRecord::TvSeriesEpisode {
                    show_name,
                    year_display,
                    ..
                } = record
                else {
                    return false;
                };
                let alias = (show_name, year_display);
                if previous == Some(alias) || !scope.admits(record) {
                    return false;
                }
                previous = Some(alias);
                query.names_show(show_name, year_display)
            })
        }
    };
    if whole_show && (best == EpisodeHit::Partial || (best == EpisodeHit::Title && names_series()))
    {
        result.target = None;
        result.unwatched = None;
    }
    result
}

/// Recheck against the current catalogue in case a menu outlived its result.
pub(crate) fn episode_search_matches<'a>(
    catalog: &'a AxonDirectoryCatalog,
    group_key: &str,
    query: &str,
) -> EpisodeMatches<'a> {
    let query = CatalogQuery::new(catalog, query);
    let episodes = series_episodes(catalog, group_key);
    let (playback, genres) = SeriesPlayback::with_genres(&episodes, false);
    let (name, _, years) = playback.heading(&episodes);
    matching_episodes(
        &episodes,
        &playback,
        &Scope::Everything,
        &query,
        name,
        years,
        &genres.shelf(),
    )
}

#[cfg(test)]
pub(crate) fn episode_search_target<'a>(
    catalog: &'a AxonDirectoryCatalog,
    group_key: &str,
    query: &str,
) -> Option<&'a str> {
    if query.trim().is_empty() {
        return None;
    }
    episode_search_matches(catalog, group_key, query)
        .target
        .map(|(key, _)| key.as_str())
}
