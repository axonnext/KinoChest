//! A show put together from its episodes: name, years, order, progress and poster.
use super::*;

/// Keys are relative to the library. A parent directory named Extras
/// outside the library must not turn all its episodes into extras.
pub(crate) fn series_extra(key: &str) -> bool {
    parser::is_sample_or_extra(std::path::Path::new(key), std::path::Path::new(""))
}

/// A catalogue entry can have a series ID but no saved title. Treat
/// Extras/Season 2 as a show folder only at the library root and when
/// the season agrees. Show/Extras/Season 2 is still bonus material.
fn unnamed_extras_season(key: &str, row: &AxonCatalogRecord) -> bool {
    let Some((Some(season @ 1..), 1..)) = row.episode_numbers() else {
        return false;
    };
    let Some(parent) = std::path::Path::new(key).parent() else {
        return false;
    };
    let Some(show) = parent.parent() else {
        return false;
    };
    show.to_str()
        .is_some_and(|name| name.eq_ignore_ascii_case("Extras"))
        && parent
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(parser::season_from_folder_name)
            == Some(season)
}

fn file_kind(key: &str) -> VideoKind {
    parser::episode_kind(key)
}

fn playback_kind(key: &str, row: &AxonCatalogRecord) -> VideoKind {
    playback_for(key, row, file_kind(key))
}

// A real episode can end in a marker word, for example “The Trailer”.
// Require its complete multiword title and matching episode position.
// Folder markers and explicit companion suffixes still take precedence.
fn named_episode_not_clip(key: &str, row: &AxonCatalogRecord) -> bool {
    let AxonCatalogRecord::TvSeriesEpisode {
        episode_name,
        season_number: Some(season),
        episode_number,
        ..
    } = row
    else {
        return false;
    };
    let path = std::path::Path::new(key);
    let Some(stem) = path.file_stem().and_then(|name| name.to_str()) else {
        return false;
    };
    let mut words = episode_name.split_whitespace().rev();
    let Some(last) = words.next() else {
        return false;
    };
    if !parser::EXTRA_LAST_TOKENS
        .iter()
        .any(|marker| marker.eq_ignore_ascii_case(last))
        || words.next().is_none()
    {
        return false;
    }
    let mut file = stem.rsplit([' ', '.', '_']).filter(|w| !w.is_empty());
    if !episode_name.split_whitespace().rev().all(|word| {
        file.next()
            .is_some_and(|part| part.eq_ignore_ascii_case(word))
    }) {
        return false;
    }
    if stem
        .get(..7)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("sample-"))
        || parser::video_kind(
            &path.with_file_name("episode.mkv"),
            std::path::Path::new(""),
        ) != VideoKind::Regular
    {
        return false;
    }
    if file.next().and_then(release_name::explicit_season_episode)
        == Some((*season, *episode_number))
    {
        return true;
    }
    // A spaced dash or a number within a season folder can introduce
    // the same title. Require the parser to confirm the entire position.
    let parsed = parser::parse_video_path(path, None);
    parsed.season == Some(*season)
        && parsed.episode == Some(*episode_number)
        && parsed
            .episode_title
            .as_deref()
            .is_some_and(|title| title.eq_ignore_ascii_case(episode_name.trim()))
}

#[test]
fn a_confirmed_full_episode_title_ending_in_trailer_remains_playable() {
    let mut row = crate::Core::fixtures::episode("tt1000001", "2004", 2, 5);
    if let AxonCatalogRecord::TvSeriesEpisode { episode_name, .. } = &mut row {
        *episode_name = "The Trailer".into();
    }
    assert_eq!(
        playback_kind("Show/Show.S02E05.The.Trailer.mkv", &row),
        VideoKind::Regular
    );
    for key in [
        "Show/Show.S02E05.trailer.mkv",
        "Show/Trailers/Show.S02E05.The.Trailer.mkv",
        "Show/Show.S02E06.The.Trailer.mkv",
        "Show/Show.S02E05.The.Trailer-trailer.mkv",
    ] {
        assert_eq!(playback_kind(key, &row), VideoKind::Clip, "{key}");
    }
}

fn playback_for(key: &str, row: &AxonCatalogRecord, kind: VideoKind) -> VideoKind {
    if kind == VideoKind::Clip && named_episode_not_clip(key, row) {
        return VideoKind::Regular;
    }
    if kind == VideoKind::ExtrasFolder
        && (matches!(row.episode_numbers(), Some((Some(0), 1..)))
            || matches!(row, AxonCatalogRecord::TvSeriesEpisode { show_name, .. }
                if show_name.trim().eq_ignore_ascii_case("Extras")
                    || (scores::missing(show_name) && unnamed_extras_season(key, row))))
    {
        VideoKind::Regular
    } else {
        kind
    }
}

/// Count the best available kind in one pass, regardless of the order of
/// the files. Retain the marks of a clips-only group for direct browsing,
/// but do not include it in any episode progress filter.
#[derive(Default, Clone, Copy)]
pub(crate) struct SeriesProgress {
    kind: Option<VideoKind>,
    pub total: usize,
    pub watched: usize,
}

impl SeriesProgress {
    pub(super) fn observe(&mut self, kind: VideoKind, watched: bool) {
        if self.kind.is_none_or(|old| kind < old) {
            *self = Self {
                kind: Some(kind),
                ..Self::default()
            };
        }
        if self.kind == Some(kind) {
            self.total += 1;
            self.watched += usize::from(watched);
        }
    }

    pub fn clips_only(self) -> bool {
        self.kind == Some(VideoKind::Clip)
    }

    pub fn complete(self) -> bool {
        self.total > 0 && self.watched == self.total
    }

    pub(super) fn partly_watched(self) -> bool {
        self.watched > 0 && !self.complete() && !self.clips_only()
    }

    pub fn badge(self) -> (bool, String) {
        let fraction = if self.partly_watched() {
            format!("{}/{}", self.watched, self.total)
        } else {
            String::new()
        };
        (self.complete(), fraction)
    }
}

/// Parsing a video path can include Unicode folding and folder checks.
/// Resolve it once per episode, then reduce in the original order even
/// when a better kind first appears in a later worker batch.
pub(super) fn visit_playback<'a>(
    episodes: &[(&'a String, &'a AxonCatalogRecord)],
    mut visit: impl FnMut(usize, VideoKind, bool, (&'a String, &'a AxonCatalogRecord)),
) {
    parallel::project(
        episodes.iter().copied().enumerate(),
        128,
        |(i, (key, row))| {
            // A numbered special may count towards playback but cannot
            // override the genre from a regular file outside Extras.
            let kind = file_kind(key);
            (
                i,
                playback_for(key, row, kind),
                kind != VideoKind::Regular,
                (key, row),
            )
        },
        |(i, kind, extra, episode)| visit(i, kind, extra, episode),
    );
}

#[cfg(test)]
pub(crate) fn series_progress(episodes: &[(&String, &AxonCatalogRecord)]) -> SeriesProgress {
    SeriesPlayback::in_order(episodes).progress
}

/// Reuse the same playback decision for the heading, toggle and next
/// episode. Only mixed groups need a separate list of playable rows.
#[derive(Default)]
pub(crate) struct SeriesPlayback<'a> {
    pub progress: SeriesProgress,
    pub(super) preferred: Option<Vec<(&'a String, &'a AxonCatalogRecord)>>,
    pub(super) next: Option<(&'a String, &'a AxonCatalogRecord)>,
}

impl<'a> SeriesPlayback<'a> {
    /// The caller supplies the same sorted order shown on the series page.
    pub(crate) fn in_order(episodes: &[(&'a String, &'a AxonCatalogRecord)]) -> Self {
        Self::collect(episodes, |_, _| ())
    }

    pub(crate) fn with_genres(
        episodes: &[(&'a String, &'a AxonCatalogRecord)],
        include_options: bool,
    ) -> (Self, SeriesGenres<'a>) {
        let mut genres = SeriesGenres::default();
        let playback = Self::collect(episodes, |extra, row| {
            genres.include(row, extra, include_options);
        });
        (playback, genres)
    }

    pub(crate) fn resume_key(&self) -> Option<&'a str> {
        self.next
            .filter(|_| self.progress.partly_watched())
            .map(|(key, _)| key.as_str())
    }

    /// Use the complete series for its genre even when only the main
    /// episodes should participate in a watched or unwatched action.
    pub(crate) fn for_scope(
        episodes: &mut Vec<(&'a String, &'a AxonCatalogRecord)>,
        scope: &Scope,
    ) -> (Self, String) {
        let (mut playback, genres) = Self::with_genres(episodes, false);
        if scope.follows_watched() {
            playback.keep_playable(episodes);
        }
        (playback, genres.shelf())
    }

    fn collect(
        episodes: &[(&'a String, &'a AxonCatalogRecord)],
        mut inspect: impl FnMut(bool, &'a AxonCatalogRecord),
    ) -> Self {
        let mut result = Self::default();
        visit_playback(episodes, |i, kind, extra, episode| {
            inspect(extra, episode.1);
            if let Some(best) = result.progress.kind {
                if kind > best {
                    result
                        .preferred
                        .get_or_insert_with(|| episodes[..i].to_vec());
                    return;
                }
                if kind < best {
                    result.preferred.get_or_insert_default().clear();
                    result.next = None;
                }
            }
            let watched = episode.1.is_watched();
            if result.next.is_none() || (!watched && result.progress.complete()) {
                result.next = Some(episode);
            }
            result.progress.observe(kind, watched);
            if let Some(preferred) = &mut result.preferred {
                preferred.push(episode);
            }
        });
        result
    }

    pub(crate) fn primary<'b>(
        &'b self,
        episodes: &'b [(&'a String, &'a AxonCatalogRecord)],
    ) -> &'b [(&'a String, &'a AxonCatalogRecord)] {
        self.preferred.as_deref().unwrap_or(episodes)
    }

    pub(crate) fn heading(
        &self,
        episodes: &[(&'a String, &'a AxonCatalogRecord)],
    ) -> (&'a str, bool, &'a str) {
        heading_from(episodes, self.primary(episodes))
    }

    fn keep_primary(&mut self, episodes: &mut Vec<(&'a String, &'a AxonCatalogRecord)>) {
        if let Some(primary) = self.preferred.take() {
            *episodes = primary;
        }
    }

    fn keep_playable(&mut self, episodes: &mut Vec<(&'a String, &'a AxonCatalogRecord)>) {
        if self.progress.clips_only() {
            episodes.clear();
            *self = Self::default();
        } else {
            self.keep_primary(episodes);
        }
    }
}

/// A show-level toggle follows the badge. Explicit clips can still be
/// marked individually or together if the group contains only clips.
pub(crate) fn series_mark_targets<'a>(
    episodes: &mut Vec<(&'a String, &'a AxonCatalogRecord)>,
) -> bool {
    let mut playback = SeriesPlayback::in_order(episodes);
    playback.keep_primary(episodes);
    playback.progress.complete()
}

/// Series tabs put numbered seasons first, then Specials, then episodes without a season.
pub(crate) fn episode_order(season: Option<u32>, episode: u32) -> (u8, u32, u32) {
    match season {
        Some(0) => (1, 0, episode),
        Some(season) => (0, season, episode),
        None => (2, 0, episode),
    }
}

/// Several series fields use the first episode with a value. Keep this choice identical on
/// the shelf, in the list, in the sidebar and on the series page, regardless of file names.
pub(crate) fn sort_series_episodes(episodes: &mut [(&String, &AxonCatalogRecord)]) {
    let order = |row: &AxonCatalogRecord| {
        let (season, episode) = row.episode_numbers().unwrap_or_default();
        episode_order(season, episode)
    };
    parallel::sort_by(episodes, |(left, a), (right, b)| {
        order(a).cmp(&order(b)).then_with(|| left.cmp(right))
    });
}

/// Independent catalogue-order reference for progress and sidebar tests.
#[cfg(test)]
pub(super) fn visit_episodes<'a>(
    catalog: &'a AxonDirectoryCatalog,
    mut visit: impl FnMut(String, &'a String, &'a AxonCatalogRecord),
) {
    for (key, row) in &catalog.entries {
        if let Some(group) = catalog.series_links.key(row) {
            visit(group, key, row);
        }
    }
}

/// Resolve one show's membership on the workers. Drop unrelated group
/// names there instead of forwarding every TV row to the user interface.
fn select_members<'a, T: Send>(
    entries: &'a BTreeMap<String, AxonCatalogRecord>,
    links: &SeriesLinks,
    group: &str,
    project: impl Fn(&'a String, &'a AxonCatalogRecord) -> T + Sync,
) -> Vec<T> {
    let mut members = Vec::new();
    parallel::select(
        entries
            .iter()
            .filter(|(_, row)| row.episode_numbers().is_some()),
        256,
        |(key, row)| (links.key(row).as_deref() == Some(group)).then(|| project(key, row)),
        |member| members.push(member),
    );
    members
}

fn group_members<'a>(
    catalog: &'a AxonDirectoryCatalog,
    group_key: &str,
) -> Vec<(&'a String, &'a AxonCatalogRecord)> {
    select_members(
        &catalog.entries,
        &catalog.series_links,
        group_key,
        |key, row| (key, row),
    )
}

/// Retain the exact same ordered keys for the edit and its queued save.
pub(crate) fn series_member_keys(
    entries: &BTreeMap<String, AxonCatalogRecord>,
    links: &SeriesLinks,
    group: &str,
) -> Vec<String> {
    select_members(entries, links, group, |key, _| key.clone())
}

/// Every episode of one series in the catalog (by [`AxonCatalogRecord::series_group_key`]), in
/// the order shown on the series page.
pub fn series_episodes<'a>(
    catalog: &'a AxonDirectoryCatalog,
    group_key: &str,
) -> Vec<(&'a String, &'a AxonCatalogRecord)> {
    let mut episodes = group_members(catalog, group_key);
    sort_series_episodes(&mut episodes);
    episodes
}

/// Preserve the first name in episode order, skipping incomplete records that have an ID
/// but no title. This keeps the series searchable even when episode one has no name.
pub fn series_name<'a>(episodes: impl IntoIterator<Item = &'a AxonCatalogRecord>) -> &'a str {
    series_name_source(episodes).0
}

fn series_name_source<'a>(
    episodes: impl IntoIterator<Item = &'a AxonCatalogRecord>,
) -> (&'a str, &'a str) {
    episodes
        .into_iter()
        .find_map(|record| match record {
            AxonCatalogRecord::TvSeriesEpisode {
                show_name,
                year_display,
                ..
            } if !scores::missing(show_name) => Some((show_name.trim(), year_display.as_str())),
            _ => None,
        })
        .unwrap_or_default()
}

/// A provider name can come from an older lookup than the current
/// premiere. Strip only a date confirmed by that name's own record.
pub(super) fn series_alias<'a>(name: &'a str, saved: &str, current: &str) -> &'a str {
    if name.ends_with([')', ']'])
        && !current.is_empty()
        && saved != current
        && first_year(saved) != first_year(current)
    {
        title_without_year(name, year_number(saved))
    } else {
        name
    }
}

/// Use the same episodes for a show's name, years and progress. An
/// earlier trailer can supply missing information, but cannot override
/// a real episode. Track filename fallbacks for the hover label.
fn heading_from<'a>(
    episodes: &[(&String, &'a AxonCatalogRecord)],
    primary: &[(&String, &'a AxonCatalogRecord)],
) -> (&'a str, bool, &'a str) {
    let (mut name, mut saved) = series_name_source(primary.iter().map(|(_, row)| *row));
    let mut years = series_year_display(primary.iter().map(|(_, row)| *row));
    if primary.len() != episodes.len() {
        if name.is_empty() {
            (name, saved) = series_name_source(episodes.iter().map(|(_, row)| *row));
        }
        if years.is_empty() {
            years = series_year_display(episodes.iter().map(|(_, row)| *row));
        }
    }
    if !name.is_empty() {
        return (series_alias(name, saved, years), false, years);
    }
    let filename = primary
        .iter()
        .chain(episodes.iter())
        .map(|(_, row)| row.raw_filename())
        .find(|name| !name.trim().is_empty())
        .unwrap_or_default();
    (filename, true, years)
}

/// A mixed group can have a regular episode that supersedes an earlier
/// trailer. In that case, or if the heading needs a filename, use the
/// complete playback pass to decide which episodes supply its metadata.
pub(super) fn uniform_heading_and_shelf<'a>(
    episodes: &[(&String, &'a AxonCatalogRecord)],
) -> Option<((&'a str, bool, &'a str), String)> {
    let (&(_, first), rest) = episodes.split_first()?;
    let AxonCatalogRecord::TvSeriesEpisode {
        show_name,
        year_display,
        ..
    } = first
    else {
        return None;
    };
    if scores::missing(show_name)
        || !rest.iter().all(|&(_, row)| {
            let AxonCatalogRecord::TvSeriesEpisode {
                show_name: name,
                year_display: year,
                ..
            } = row
            else {
                return false;
            };
            name == show_name
                && year == year_display
                && row.shelf_genre() == first.shelf_genre()
                && row.details().genre == first.details().genre
        })
    {
        return None;
    }
    let one = &episodes[..1];
    let mut genres = SeriesGenres::default();
    genres.include(first, false, false);
    Some((heading_from(one, one), genres.shelf()))
}

/// Fix Match displays a title and count from the same ordered episode list.
pub(crate) fn series_title_and_count(
    catalog: &AxonDirectoryCatalog,
    group_key: &str,
) -> Option<(String, usize)> {
    let episodes = series_episodes(catalog, group_key);
    episodes.first()?;
    let (name, _, years) = SeriesPlayback::in_order(&episodes).heading(&episodes);
    Some((movie_display_title(name, years), episodes.len()))
}

#[cfg(test)]
pub fn series_title(catalog: &AxonDirectoryCatalog, group_key: &str) -> Option<String> {
    series_title_and_count(catalog, group_key).map(|(title, _)| title)
}

/// The episode Play starts a series with (Play in its context menu): the first one not watched,
/// in the order the series panel lists them (its seasons, then Specials, then episodes numbered
/// without a season), or the first one when every episode is watched.
pub fn next_episode<'a>(catalog: &'a AxonDirectoryCatalog, group_key: &str) -> Option<&'a String> {
    next_episode_in(group_members(catalog, group_key)).map(|(key, _)| key)
}

/// Prefer a regular episode to a trailer or sample, including on replay.
/// The relative path breaks ties between copies of the same episode.
pub fn next_episode_in<'a>(
    episodes: impl IntoIterator<Item = (&'a String, &'a AxonCatalogRecord)>,
) -> Option<(&'a String, &'a AxonCatalogRecord)> {
    let mut best = None;
    parallel::select(
        episodes.into_iter(),
        128,
        |(key, record)| {
            let (season, episode) = record.episode_numbers()?;
            let order = (
                playback_kind(key, record),
                record.is_watched(),
                episode_order(season, episode),
                key,
            );
            Some((order, (key, record)))
        },
        |(order, episode)| {
            if best.is_none_or(|(current, _)| order < current) {
                best = Some((order, episode));
            }
        },
    );
    best.map(|(_, episode)| episode)
}

/// Independent reference for checking the combined Continue Watching count.
#[cfg(test)]
pub fn partly_watched_count(catalog: &AxonDirectoryCatalog) -> usize {
    let mut series = HashMap::<String, SeriesProgress>::new();
    visit_episodes(catalog, |group, key, row| {
        series
            .entry(group)
            .or_default()
            .observe(playback_kind(key, row), row.is_watched());
    });
    let expected = series
        .into_values()
        .filter(|p| !p.clips_only() && p.watched > 0 && !p.complete())
        .count();
    let actual = browse_summary(catalog, 0).2;
    assert_eq!(actual, expected);
    actual
}

/// Use the same whole-show rating as Series Info. Unknown ratings sort after rated shows.
pub fn series_sort_rating<'a>(episodes: impl IntoIterator<Item = &'a AxonCatalogRecord>) -> f32 {
    series_imdb_rating_of(episodes)
        .trim()
        .parse::<f32>()
        .ok()
        .filter(|rating| (0.0..=10.0).contains(rating))
        .unwrap_or(0.0)
}

/// Put the matched position first on narrow covers. The same show can
/// have two editions of that episode, even with identical filenames.
pub(crate) fn episode_result_line(
    target: Option<(&String, &AxonCatalogRecord)>,
    episodes: &[(&String, &AxonCatalogRecord)],
) -> String {
    let Some((key, record)) = target else {
        return String::new();
    };
    let AxonCatalogRecord::TvSeriesEpisode {
        episode_name,
        season_number,
        episode_number,
        ..
    } = record
    else {
        return String::new();
    };
    let number = models::episode_position(*season_number, *episode_number);
    let name = models::episode_title(episode_name)
        .filter(|name| !name.eq_ignore_ascii_case(&number))
        .unwrap_or("");
    let multiple = episodes
        .iter()
        .any(|(other, row)| *other != key && row.episode_numbers() == record.episode_numbers());
    episode_file_caption(&number, name, key, multiple, "")
}

/// Both the search result and the selected file's technical details name
/// the actual copy. Without a title, keep the info panel's filename fallback.
pub(crate) fn episode_file_caption(
    position: &str,
    name: &str,
    key: &str,
    multiple: bool,
    fallback: &str,
) -> String {
    let mut label = position.to_owned();
    if !name.is_empty() {
        label.push_str(" · ");
        label.push_str(name);
    }
    if multiple {
        label.push_str(" · ");
        label.push_str(&crate::Core::scanner::shown_key(key));
    } else if name.is_empty() && !fallback.is_empty() {
        label.push_str(" · ");
        label.push_str(fallback);
    }
    label
}

/// The folder that holds every episode of a series (Reveal in Folder in its context menu), as a
/// path inside the library: the deepest folder their record keys share, `/`-separated, and empty
/// for the library's own folder. `None` when the series has no episode.
pub fn series_folder(catalog: &AxonDirectoryCatalog, group_key: &str) -> Option<String> {
    let mut shared: Option<Vec<&str>> = None;
    for (key, _) in series_episodes(catalog, group_key) {
        let mut folders: Vec<&str> = key.split('/').collect();
        // The file's own name.
        folders.pop();
        shared = Some(match shared {
            None => folders,
            Some(mut common) => {
                let alike = common
                    .iter()
                    .zip(&folders)
                    .take_while(|(a, b)| a == b)
                    .count();
                common.truncate(alike);
                common
            }
        });
    }
    shared.map(|folders| folders.join("/"))
}

/// Use the same ID checks for the poster lookup as for saving its answer.
pub(crate) fn poster_lookup_id(record: &AxonCatalogRecord) -> &str {
    let id = record.poster_imdb_id().trim();
    if crate::Core::imdb_data::valid_title_id(id) {
        id
    } else {
        ""
    }
}

/// Use the newest series artwork, even when an earlier episode still has an
/// obsolete URL. A manual correction wins a same-second tie. Otherwise keep
/// the existing episode order. The series IMDb ID is the lookup fallback.
pub fn series_poster_source<'a>(
    episodes: impl IntoIterator<Item = &'a AxonCatalogRecord>,
) -> (String, String) {
    let mut best = None;
    let mut imdb_id = "";
    for episode in episodes {
        if imdb_id.is_empty() {
            imdb_id = poster_lookup_id(episode);
        }
        let url = episode.poster_url().trim();
        if scores::missing(url) {
            continue;
        }
        let priority = (episode.last_lookup_unix_secs(), episode.is_manual_match());
        if best.is_none_or(|(current, _)| priority > current) {
            best = Some((priority, url));
        }
    }
    (
        best.map(|(_, url)| url).unwrap_or_default().to_owned(),
        imdb_id.to_owned(),
    )
}

/// Hidden extras can supply a verified link from a native ID to IMDb.
/// Use the resolved key for that link without taking artwork from a hidden file.
pub(crate) fn group_poster_source<'a>(
    group: &str,
    episodes: impl IntoIterator<Item = &'a AxonCatalogRecord>,
) -> (String, String) {
    let (url, mut id) = series_poster_source(episodes);
    if id.is_empty()
        && let Some(linked) = group.strip_prefix("id:")
        && crate::Core::imdb_data::valid_title_id(linked)
    {
        linked.clone_into(&mut id);
    }
    (url, id)
}

/// A series' year range as its most recently looked-up episode gives it ("2008 - 2013"). OMDb's
/// range changes while a show runs ("2019 - Present", later "2019 - 2023"), so the newest lookup
/// is the most accurate; equally recent ranges are told apart by text, so the answer never depends
/// on the order the episodes come in. Empty when no episode knows the range.
pub fn series_year_display<'a>(
    episodes: impl IntoIterator<Item = &'a AxonCatalogRecord>,
) -> &'a str {
    let mut best: Option<(u64, &str)> = None;
    for episode in episodes {
        let AxonCatalogRecord::TvSeriesEpisode {
            year_display,
            last_lookup_unix_secs,
            ..
        } = episode
        else {
            continue;
        };
        let years = year_display.trim();
        if !models::known_year_display(years) {
            continue;
        }
        let candidate = (*last_lookup_unix_secs, years);
        if best.is_none_or(|current| candidate > current) {
            best = Some(candidate);
        }
    }
    best.map(|(_, years)| years).unwrap_or_default()
}

/// Use the same first standalone four-digit year on Episode Info and in both sort orders.
pub(crate) fn first_year(years: &str) -> Option<&str> {
    years
        .split(|c: char| !c.is_ascii_digit())
        .find(|digits| digits.len() == 4)
        .filter(|digits| !digits.starts_with('0'))
}

/// The first year in a year range ("2008 - 2013" → 2008), 0 when there is none.
pub fn year_number(years: &str) -> u32 {
    first_year(years)
        .and_then(|year| year.parse().ok())
        .unwrap_or(0)
}
