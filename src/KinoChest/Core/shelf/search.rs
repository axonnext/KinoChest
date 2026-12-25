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

/// Strip only a provider date that agrees with the known premiere. Keep
/// titles like "1917", "Kino (2004)" from 2021 and "(Director's Cut)" intact.
pub(crate) fn title_without_year(title: &str, year: u32) -> &str {
    if year == 0 {
        return title;
    }
    let Some((name, date)) = title
        .trim_end()
        .strip_suffix(')')
        .and_then(|t| t.rsplit_once(" ("))
        .or_else(|| {
            title
                .trim_end()
                .strip_suffix(']')
                .and_then(|t| t.rsplit_once(" ["))
        })
    else {
        return title;
    };
    let (start, end) = match date.split_once(['-', '–', '—']) {
        Some((start, end)) => (start.trim(), end.trim()),
        None => (date.trim(), ""),
    };
    let valid_year = |s: &str| s.len() == 4 && s.bytes().all(|b| b.is_ascii_digit());
    let name = name.trim_end();
    if !name.is_empty()
        && valid_year(start)
        && start.parse::<u32>().ok() == Some(year)
        && (end.is_empty()
            || end.eq_ignore_ascii_case("Present")
            || (valid_year(end) && end >= start))
    {
        name
    } else {
        title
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
            let premiere = text
                .rsplit_once(['(', '['])
                .map(|(_, suffix)| year_number(suffix))
                .filter(|year| title_without_year(&text, *year) != text);
            Self::Text(EpisodeQuery {
                premiere,
                dotted: DottedTitle::parse(&text, kind),
                title_text: title_search_key(&text),
                space: if text.is_ascii() {
                    text.rfind(' ')
                } else {
                    None
                },
                date_suffix: matches!(text.as_bytes().last(), Some(b']' | b')')),
                title_only: !text.contains('(') && text.bytes().any(|b| b.is_ascii_alphabetic()),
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
        provider_title: Option<&str>,
        year: &str,
        record: &AxonCatalogRecord,
        shelf: &std::cell::OnceCell<String>,
    ) -> bool {
        match self {
            Self::Path(file) => file.as_deref() == Some(key),
            Self::Filename(file) => matches_search_key(record.raw_filename(), file),
            Self::Text(query) => {
                let text = &query.text;
                if text.is_empty() {
                    return true;
                }
                // A filename fallback keeps literal punctuation.
                let from_file = provider_title.is_none();
                let title = provider_title.unwrap_or_else(|| record.raw_filename());
                if query
                    .dotted
                    .as_ref()
                    .is_some_and(|dated| dated.matches(key, record, title, year))
                {
                    return true;
                }
                if query.kind == TvSearch::NumericTitle {
                    // A partial number can occur in a movie's name, but
                    // year fragments, resolutions and audio tags are not titles.
                    if first_year(year) == Some(text.as_str()) {
                        return true;
                    }
                    if from_file {
                        let raw = record
                            .raw_filename()
                            .rsplit(['/', '\\'])
                            .next()
                            .unwrap_or_default();
                        let parsed = parser::parse_video_path(std::path::Path::new(raw), None);
                        return parsed.title.contains(text.as_str());
                    }
                    return title_without_year(title, year_number(year)).contains(text.as_str());
                }
                let permit_filename = query.permits_filename(year);
                let title_match = if from_file {
                    permit_filename && query.matches_field(&movie_display_title(title, year))
                } else {
                    query.matches_label(title, year)
                };
                title_match
                    || (permit_filename && query.matches_field(record.raw_filename()))
                    || query.matches_movie_genre(record, shelf)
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
    premiere: Option<u32>,
    text: String,
    title_text: String,
    space: Option<usize>,
    date_suffix: bool,
    title_only: bool,
    kind: TvSearch,
    dotted: Option<DottedTitle>,
}

// The scanner treats dots in numeric titles as word separators. Keep
// the original spelling to verify it against a file or folder at search time.
struct DottedTitle {
    original: String,
    spaced: String,
    year: Option<u32>,
}

impl DottedTitle {
    fn parse(text: &str, kind: TvSearch) -> Option<Self> {
        if !text.contains('.') {
            return None;
        }
        let (title, year) = match kind {
            TvSearch::NumericTitle => (text, None),
            TvSearch::Text => {
                let (title, date) = text
                    .strip_suffix(')')
                    .and_then(|t| t.rsplit_once(" ("))
                    .or_else(|| text.strip_suffix(']').and_then(|t| t.rsplit_once(" [")))?;
                (
                    title,
                    Some(first_year(date).filter(|y| *y == date)?.parse().ok()?),
                )
            }
            _ => return None,
        };
        title
            .split('.')
            .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
            .then(|| Self {
                original: title.to_owned(),
                spaced: title.replace('.', " "),
                year,
            })
    }
}

impl DottedTitle {
    fn matches(&self, key: &str, record: &AxonCatalogRecord, name: &str, years: &str) -> bool {
        name.trim() == self.spaced
            && !record.has_match()
            && self.year.is_none_or(|year| year == year_number(years))
            && key.split('/').any(|part| {
                part.strip_prefix(self.original.as_str())
                    .is_some_and(|rest| {
                        rest.is_empty() || rest.starts_with(['.', ' ', '_', '-', '(', '['])
                    })
            })
    }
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

/// Compare a complete release label without changing the provider's spelling.
/// An explicit end year must agree with the catalogue, even for a remake.
fn same_release(date: &str, years: &str) -> bool {
    let Some(premiere) = first_year(years) else {
        return false;
    };
    let split = |c: char| matches!(c, '-' | '–' | '—');
    let Some((start, end)) = date.split_once(split) else {
        return date.trim() == premiere;
    };
    let Some((known_start, known_end)) = years.split_once(split) else {
        return false;
    };
    let end = end.trim();
    start.trim() == premiere
        && known_start.trim() == premiere
        && (end.is_empty()
            || end.eq_ignore_ascii_case("Present")
            || (end.len() == 4 && end.bytes().all(|c| c.is_ascii_digit()) && end >= premiere))
        && end.eq_ignore_ascii_case(known_end.trim())
}

/// A start year identifies the show even when List displays its full
/// run. Require a complete name and year, never an end year or a fragment.
pub(crate) fn names_series_start(folded_query: &str, title: &str, years: &str) -> bool {
    folded_query
        .strip_suffix(')')
        .and_then(|text| text.rsplit_once(" ("))
        .or_else(|| {
            folded_query
                .strip_suffix(']')
                .and_then(|text| text.rsplit_once(" ["))
        })
        .is_some_and(|(name, year)| {
            !name.is_empty()
                && same_release(year, years)
                && !scores::missing(title)
                && title_search_key(title_without_year(title.trim(), year_number(years))) == name
        })
}

impl EpisodeQuery {
    // ASCII case folding preserves byte offsets. A substring must start
    // within the prefix that leaves enough bytes for the whole query.
    // Screen out misses before allocating or folding any field. Unicode
    // normalization can change lengths, so leave it to the full comparison.
    fn possible(&self, field: &str, needle: &str, partial: bool) -> bool {
        if !field.is_ascii() || needle.is_empty() {
            return true;
        }
        let a = field.as_bytes();
        let b = needle.as_bytes();
        if a.len() == b.len() {
            return a[0].eq_ignore_ascii_case(&b[0])
                && a[a.len() - 1].eq_ignore_ascii_case(&b[b.len() - 1]);
        }
        if !partial || a.len() < b.len() {
            return false;
        }
        // For a phrase, the final space fixes an alignment. Check both
        // ends at that same position, including later spaces if needed.
        // The query offset is only shared by its ASCII title and raw keys.
        if let Some(space) = self.space {
            let end = space + a.len() - b.len();
            return field[space..=end].match_indices(' ').any(|(start, _)| {
                a[start].eq_ignore_ascii_case(&b[0])
                    && a[start + b.len() - 1].eq_ignore_ascii_case(&b[b.len() - 1])
            });
        }
        let starts = &a[..=a.len() - b.len()];
        starts.contains(&b[0])
            || (b[0].is_ascii_lowercase() && starts.contains(&b[0].to_ascii_uppercase()))
    }

    fn matches_field(&self, field: &str) -> bool {
        self.possible(field, &self.text, true) && search_key(field).contains(&self.text)
    }

    // A shelf is either the manual choice, a provider genre with its
    // usual capitalisation, or Unsorted. Avoid ranking all provider genres
    // just to reject a longer search. Cleaning comma-separated labels can
    // insert spaces, so always use the full comparison for such lists.
    fn matches_movie_genre(
        &self,
        record: &AxonCatalogRecord,
        shelf: &std::cell::OnceCell<String>,
    ) -> bool {
        let genre = &record.details().genre;
        if !self.possible(genre, &self.text, true)
            && !genre.contains(',')
            && !self.possible(record.shelf_genre(), &self.text, true)
            && !self.possible(UNSORTED_SHELF, &self.text, true)
        {
            return false;
        }
        self.matches_field(shelf.get_or_init(|| shelf_of(record)))
            || self.matches_field(&genre_text(record))
    }

    // A release filename can predate a corrected match. A full filename
    // or path is still handled separately, before ordinary text search.
    fn permits_filename(&self, years: &str) -> bool {
        self.premiere.is_none_or(|wanted| {
            let known = year_number(years);
            known == 0 || known == wanted
        })
    }

    fn matches_label(&self, title: &str, years: &str) -> bool {
        // Keep a full provider spelling searchable after a refresh
        // separates the title from its bracketed premiere.
        if self.date_suffix && names_series_start(&self.title_text, title, years) {
            return true;
        }
        // A word cannot come from a four-digit year, and a match crossing
        // the separator would have to include the opening parenthesis.
        let years = years.trim();
        if self.title_only
            && !matches!(title.as_bytes().last(), Some(b']' | b')'))
            && (years.is_empty() || (years.len() == 4 && years.bytes().all(|b| b.is_ascii_digit())))
        {
            if !self.possible(title, &self.title_text, true) {
                false
            } else if title.len() == self.title_text.len() && title.is_ascii() {
                title.eq_ignore_ascii_case(&self.title_text)
            } else {
                title_search_key(title).contains(&self.title_text)
            }
        } else {
            // A date written in square brackets is normalised on the
            // row. Accept the complete original name as an alias, but
            // keep partial searches tied to the displayed title.
            title_search_key(&movie_display_title(title, years)).contains(&self.title_text)
                || (matches!(title.as_bytes().last(), Some(b']' | b')'))
                    && title_search_key(title) == self.title_text)
        }
    }

    fn names_show(&self, title: &str, years: &str) -> bool {
        let title = title.trim();
        !scores::missing(title)
            && (title_search_key(title_without_year(title, year_number(years))) == self.title_text
                || title_search_key(title) == self.title_text
                || title_search_key(&movie_display_title(title, years)) == self.title_text
                || names_series_start(&self.title_text, title, years))
    }

    fn matches_show(&self, title: &str, years: &str) -> bool {
        if scores::missing(title) {
            return false;
        }
        let title = title.trim();
        match self.kind {
            TvSearch::NumericTitle | TvSearch::Position => {
                matches_search_key(title_without_year(title, year_number(years)), &self.text)
            }
            TvSearch::Text => self.matches_label(title, years),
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

    fn episode_hit(
        &self,
        raw_filename: &str,
        episode_name: &str,
        series_hit: bool,
    ) -> Option<EpisodeHit> {
        // A real series can be called E:60. Its name is searchable,
        // but an episode code never selects a file or a generated title.
        if self.kind == TvSearch::Position {
            return None;
        }
        // Once the show already counts, only a complete file or episode
        // title can change which action the search selects.
        let partial = !series_hit && self.kind == TvSearch::Text;
        let mut file_hit = false;
        if matches!(self.kind, TvSearch::Text | TvSearch::NumberedFilename)
            && self.possible(raw_filename, &self.text, partial)
        {
            let file = search_key(raw_filename);
            if file == self.text {
                return Some(EpisodeHit::Filename);
            }
            file_hit = partial && file.contains(&self.text);
        }
        if self.kind == TvSearch::NumberedFilename {
            return None;
        }
        // Reject impossible titles before trimming and classifying the
        // provider value. Trimming only removes possible substring starts.
        if self.possible(episode_name, &self.title_text, true)
            && let Some(name) = models::episode_title(episode_name)
            && (partial || name.len() == self.title_text.len() || !name.is_ascii())
        {
            let title = title_search_key(name);
            if title == self.title_text {
                return Some(EpisodeHit::Title);
            }
            if partial && title.contains(&self.title_text) {
                return Some(EpisodeHit::Partial);
            }
        }
        file_hit.then_some(EpisodeHit::Partial)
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
    displayed: &str,
    years: &str,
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
    let permit_filename = query.permits_filename(years);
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
                    let alias = series::series_alias(show_name.trim(), year_display, years);
                    // The shared check already tested the displayed name.
                    // Only a different provider alias needs another comparison.
                    let hit = alias != displayed && query.matches_show(alias, years);
                    previous_show = Some((show_name, year_display, hit));
                    hit
                }
            }
            || (query.kind == TvSearch::Text && {
                let genre = &record.details().genre;
                match previous_genre {
                    Some((old, hit)) if old == genre => hit,
                    _ => {
                        let hit = query.matches_field(&genre_text(record));
                        previous_genre = Some((genre, hit));
                        hit
                    }
                }
            });
        let hit = query.episode_hit(
            if permit_filename { raw_filename } else { "" },
            episode_name,
            series_hit,
        );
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
    if query.text.is_empty() {
        if scope.targets_filtered_episode() {
            return filtered_episodes(episodes, playback, scope);
        }
        if *scope != Scope::MissingRatings && scope.browse_filter() == BrowseFilter::Any {
            result.count = episodes.len();
            return result;
        }
    }
    let dotted_show = query.dotted.as_ref().is_some_and(|dotted|{
        show_name.trim()==dotted.spaced && episodes.iter().any(|(key,row)|{
            matches!(row,AxonCatalogRecord::TvSeriesEpisode{show_name,..} if dotted.matches(key,row,show_name,years))
        })
    });
    let shared = query.text.is_empty()
        || dotted_show
        || query.matches_series(episodes, show_name, years)
        || (query.kind == TvSearch::Text && query.matches_field(shelf));
    let mut hits = EpisodeHits {
        result,
        best: EpisodeHit::Partial,
        whole_show: shared,
    };
    episode_ranges(
        episodes,
        |rows| search_episodes(rows, scope, query, shared, show_name, years),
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
        dotted_show
            || (query.names_show(show_name, years)
                && !series_name(episodes.iter().map(|(_, record)| *record)).is_empty())
            || {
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
                    query.names_show(
                        series::series_alias(show_name.trim(), year_display, years),
                        years,
                    )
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

#[cfg(test)]
mod title_cases {
    use super::super::tests::{catalog, named_movie, show_episode};
    use super::*;
    fn check_search_views(lib: &AxonDirectoryCatalog, query: &str, expected: usize) {
        for view in [TitleView::Shelf, TitleView::List] {
            let results = project_titles(lib, query, &Scope::Everything, view, false);
            let episodes = results
                .series
                .iter()
                .map(|series| series.matches.count)
                .sum::<usize>();
            assert_eq!(results.films.len() + episodes, expected, "{query}");
        }
    }

    #[test]
    fn position_like_show_names_match_only_the_complete_saved_title() {
        let mut real = show_episode("E:60", "tt1000001", "Sport", 1, 1, false);
        real.set_raw_filename("E60.S01E01.mkv".into());
        let mut other = show_episode("Other", "tt1000002", "Sport", 1, 60, false);
        other.set_raw_filename("Other.S01E60.mkv".into());
        let lib = catalog(vec![("E60.S01E01.mkv", real), ("Other.S01E60.mkv", other)]);
        for query in ["E:60", "e:60", "E:60 (2010)"] {
            check_search_views(&lib, query, 1);
            assert_eq!(episode_search_target(&lib, "id:tt1000001", query), None);
        }
        for code in ["S01E60", "E60", "Episode 60", "60"] {
            check_search_views(&lib, code, 0);
            assert!(next_to_watch(&lib, code, &Scope::Everything).is_empty());
        }
    }

    #[test]
    fn numeric_title_search_ignores_partial_movie_years_and_release_tags() {
        let mut movie = named_movie("Dune", "2024", "Drama", "8.5");
        movie.set_raw_filename("Dune.2024.24fps.mkv".into());
        let lib = catalog(vec![
            ("Dune.2024.24fps.mkv", movie),
            (
                "Other.mkv",
                named_movie("Other (2024)", "2024", "Drama", "7.5"),
            ),
            (
                "Show.mkv",
                show_episode("24", "tt1000001", "Drama", 1, 1, false),
            ),
        ]);
        check_search_views(&lib, "24", 1);
        assert_eq!(
            next_to_watch(&lib, "24", &Scope::Everything)[0].video_key(),
            "Show.mkv"
        );
        check_search_views(&lib, "2024", 2);
        check_search_views(&lib, "Dune (2024)", 1);
        check_search_views(&lib, "Dune.2024.24fps.mkv", 1);

        let title = catalog(vec![(
            "Film.mkv",
            named_movie("24 Hours", "2001", "Drama", "7"),
        )]);
        check_search_views(&title, "24", 1);
    }

    #[test]
    fn numeric_movie_keeps_the_same_dotted_title_after_an_offline_scan() {
        let key = "2.0.2018.1080p.mkv";
        let root = std::path::Path::new("Library");
        let path = root.join(key);
        let parsed = crate::Core::parser::parse_video_path(&path, Some(root));
        let film = crate::Core::omdb::unmatched_record(
            &parsed,
            crate::Core::omdb::FileFacts::new(&path, Default::default()),
            0,
        );
        assert!(film.episode_numbers().is_none());
        let mut other = named_movie("Other", "2018", "Drama", "7.1");
        other.set_raw_filename("Other.2018.AAC.2.0.mkv".into());
        let lib = catalog(vec![(key, film), ("Other.2018.AAC.2.0.mkv", other)]);
        check_search_views(&lib, &parsed.title, 1);
        check_search_views(&lib, key, 1);
        check_search_views(&lib, "2.0", 1);
        check_search_views(&lib, "2.0 (2018)", 1);
        check_search_views(&lib, "2.0 [2018]", 1);
        check_search_views(&lib, "2.0 (2019)", 0);
        check_search_views(&lib, "2.00", 0);
        assert_eq!(
            next_to_watch(&lib, "2.0", &Scope::Everything)[0].video_key(),
            key
        );
    }

    #[test]
    fn dotted_show_title_plus_start_year_is_still_a_title() {
        let root = std::path::Path::new("Library");
        let mut lib = AxonDirectoryCatalog::default();
        for key in ["11.22.63.2016.S01E01.mkv", "11.22.63.2016.S01E02.mkv"] {
            let path = root.join(key);
            let parsed = crate::Core::parser::parse_video_path(&path, Some(root));
            let mut row = crate::Core::omdb::unmatched_record(
                &parsed,
                crate::Core::omdb::FileFacts::new(&path, Default::default()),
                0,
            );
            row.set_watched(key.ends_with("01.mkv"));
            lib.entries.insert(key.into(), row);
        }
        lib.reindex_series();
        check_search_views(&lib, "11.22.63", 2);
        check_search_views(&lib, "11 22 63 (2016)", 2);
        check_search_views(&lib, "11.22.63 (2017)", 0);
        check_search_views(&lib, "11.22.63 (2016)", 2);
        check_search_views(&lib, "11.22.63 [2016]", 2);
        check_search_views(&lib, "11.22 (2016)", 0);
        let choices = next_to_watch(&lib, "11.22.63 (2016)", &Scope::Everything);
        assert_eq!(choices.len(), 1);
        assert_eq!(choices[0].video_key(), "11.22.63.2016.S01E02.mkv");
    }

    #[test]
    fn complete_series_ranges_match_across_dashes_without_crossing_remakes() {
        let mut lib = AxonDirectoryCatalog::default();
        for (id, years) in [("tt1000001", "2019 - 2022"), ("tt1000002", "2023–Present")] {
            for n in [1, 2] {
                let mut rec = show_episode("North Shore", id, "Drama", 1, n, n == 1);
                let key = format!("{id}/{n}.mkv");
                rec.set_raw_filename(format!("{n}.mkv"));
                if let AxonCatalogRecord::TvSeriesEpisode { year_display, .. } = &mut rec {
                    *year_display = years.into();
                }
                lib.entries.insert(key, rec);
            }
        }
        lib.reindex_series();
        for (query, id) in [
            ("North Shore [2019–2022]", "tt1000001"),
            ("North Shore (2019 — 2022)", "tt1000001"),
            ("North Shore [2023 - present]", "tt1000002"),
            ("North Shore (2023)", "tt1000002"),
        ] {
            check_search_views(&lib, query, 2);
            let choices = next_to_watch(&lib, query, &Scope::Everything);
            assert_eq!(choices.len(), 1, "{query}");
            assert_eq!(choices[0].video_key(), format!("{id}/2.mkv"), "{query}");
        }
        for query in [
            "North Shore [2019–2023]",
            "North Shore [2019 — Present]",
            "North Shore (2022)",
            "North Shore [2023–2020]",
            "North Shore [2019–22]",
        ] {
            check_search_views(&lib, query, 0);
            assert!(
                next_to_watch(&lib, query, &Scope::Everything).is_empty(),
                "{query}"
            );
        }
    }
}

#[test]
fn title_filter_keeps_every_real_alignment_and_unicode_fold() {
    let catalog = AxonDirectoryCatalog::default();
    // Include the very last legal start, one-byte searches, coincident
    // endpoints, punctuation, leading whitespace and expanding folds.
    for field in [
        "AaA TRAILS",
        "A Midnight Train",
        "  Final Act  ",
        "Pilot",
        "24 Hours",
        "North Shore (2021)",
        "L’Avventura",
        "O'Brien",
        "Straße",
        "Cafe\u{301}",
        "Σίσυφος",
        "東京",
        "a.d.",
        "E:60",
        "ⓐ",
        "1+1",
        "K",
    ] {
        let key = title_search_key(field);
        for (start, _) in key.char_indices() {
            for end in (start + 1..=key.len()).filter(|&i| key.is_char_boundary(i)) {
                let part = &key[start..end];
                let CatalogQuery::Text(q) = CatalogQuery::new(&catalog, part) else {
                    continue;
                };
                if key.contains(&q.title_text) {
                    assert!(
                        q.possible(field, &q.title_text, true),
                        "{field:?} / {part:?}"
                    );
                }
                if key == q.title_text {
                    assert!(
                        q.possible(field, &q.title_text, false),
                        "{field:?} / {part:?}"
                    );
                }
            }
        }
    }
    let CatalogQuery::Text(q) = CatalogQuery::new(&catalog, "Act") else {
        panic!()
    };
    for miss in ["xxa", "tx", "xxxax", "XXXXXA"] {
        assert!(!q.possible(miss, &q.title_text, true), "{miss}");
    }
    assert!(q.possible("xxACT", &q.title_text, true));
    assert!(!q.possible("xxACT", &q.title_text, false));
}
