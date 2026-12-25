//! Titles, sizes and links the way the window shows them.
use super::*;
use crate::Core::air_date::AirDate;

/// File sizes in the open library. Keep a partial subtotal distinct from
/// a measured zero, and retain exact bytes until the last display step.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MediaSize {
    pub bytes: u128,
    pub incomplete: bool,
}

impl From<&FileFingerprint> for MediaSize {
    fn from(file: &FileFingerprint) -> Self {
        let mut size = Self::default();
        size.include(file);
        size
    }
}

impl MediaSize {
    pub fn include(&mut self, file: &FileFingerprint) {
        if file.is_unknown() {
            self.incomplete = true;
        } else {
            self.bytes += u128::from(file.size_bytes);
        }
    }

    pub fn label(self) -> String {
        match (self.incomplete, self.bytes) {
            (true, 0) => "—".into(),
            (true, n) => format!("≥ {}", format_file_size(n)),
            (false, n) => format_file_size(n),
        }
    }
}

/// A series' button for its page on the web, in the list and in its panel.
pub const SERIES_INFO: &str = "Series Info";

/// A site a title has a page on, named as the app names it (TVDb as IMDb is), in the order TV's
/// links look to them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Site {
    Tvdb,
    Imdb,
    Tmdb,
}

impl Site {
    pub(super) fn name(self) -> &'static str {
        match self {
            Site::Tvdb => "TVDb",
            Site::Imdb => "IMDb",
            Site::Tmdb => "TMDB",
        }
    }

    /// The info page's button for a title's page there, and a series' context menu's.
    pub(super) fn open_label(self) -> &'static str {
        match self {
            Site::Tvdb => "Open on TVDb",
            Site::Imdb => "Open on IMDb",
            Site::Tmdb => "Open on TMDB",
        }
    }
}

// Links in imported catalogues can be absent, stale or point at another
// title. Use the stored ID when the link is missing, never when they disagree.
pub(super) fn imdb_page_id(id: &str, url: &str) -> Option<String> {
    let stored = omdb::provider_imdb_id(id);
    let linked = omdb::normalize_imdb_id(url);
    match (stored, linked) {
        (Some(a), Some(b)) if a != b => None,
        (id, link) => id.or(link),
    }
}

pub(super) fn has_imdb_match(id: &str, url: &str) -> bool {
    imdb_data::valid_title_id(id.trim())
        || (!id.is_empty() && omdb::provider_imdb_id(id).is_some())
        || (!scores::missing(url) && omdb::normalize_imdb_id(url).is_some())
}

/// The list and the series panel use the same unambiguous series page.
/// Prefer TVDb over IMDb, then TMDB. Leave the link empty if none qualifies.
pub fn series_info_link<'a>(
    episodes: impl IntoIterator<Item = &'a AxonCatalogRecord>,
) -> (String, &'static str) {
    let url = best_series_page(episodes)
        .map(|(url, _)| url)
        .unwrap_or_default();
    (url, SERIES_INFO)
}

/// The context menu names the site chosen by Series Info and uses TVDb
/// as the default label when there is no page to open.
pub fn series_open_link<'a>(
    episodes: impl IntoIterator<Item = &'a AxonCatalogRecord>,
) -> (String, &'static str) {
    match best_series_page(episodes) {
        Some((url, site)) => (url, site.open_label()),
        None => (String::new(), Site::Tvdb.open_label()),
    }
}

/// What a series is about, from its episodes: the first one's that has it; empty when none has.
pub fn series_plot_of<'a>(episodes: impl IntoIterator<Item = &'a AxonCatalogRecord>) -> &'a str {
    episodes
        .into_iter()
        .map(AxonCatalogRecord::series_plot)
        .find(|plot| !scores::missing(plot))
        .unwrap_or("")
}

/// Prefer the most recent numeric show rating. Break equal-date ties by
/// file path so shelf, sort and panel agree even in different traversal orders.
pub fn series_imdb_rating_of<'a>(
    episodes: impl IntoIterator<Item = &'a AxonCatalogRecord>,
) -> &'a str {
    episodes
        .into_iter()
        .filter(|record| {
            imdb_data::tenths_of(record.series_imdb_rating().trim().as_bytes()).is_some()
        })
        .max_by(|a, b| {
            a.imdb_rated_unix_secs()
                .cmp(&b.imdb_rated_unix_secs())
                .then_with(|| b.file_path().cmp(a.file_path()))
                .then_with(|| a.series_imdb_rating().cmp(b.series_imdb_rating()))
        })
        .map(AxonCatalogRecord::series_imdb_rating)
        .unwrap_or("")
}

/// Episodes grouped by IMDb can disagree about a native provider's page.
/// Prefer TVDb, IMDb, then TMDB, skipping any site with conflicting pages.
fn best_series_page<'a>(
    episodes: impl IntoIterator<Item = &'a AxonCatalogRecord>,
) -> Option<(String, Site)> {
    let (mut tvdb, mut imdb, mut tmdb) = (None, None, None);
    let (mut mixed_tvdb, mut mixed_imdb, mut mixed_tmdb) = (false, false, false);
    for record in episodes {
        let AxonCatalogRecord::TvSeriesEpisode {
            series_tvdb_id,
            series_imdb_url,
            series_imdb_id,
            series_tmdb_id,
            ..
        } = record
        else {
            continue;
        };
        if let Some(id) = native_id(series_tvdb_id) {
            mixed_tvdb |= tvdb.replace(id).is_some_and(|old| old != id);
        }
        // Compare title IDs so referral parameters and mobile links do
        // not create a conflict. A contradictory URL cannot select a show.
        let stored = omdb::provider_imdb_id(series_imdb_id);
        let linked = omdb::normalize_imdb_id(series_imdb_url);
        if let (Some(a), Some(b)) = (&stored, &linked) {
            mixed_imdb |= a != b;
        }
        if let Some(id) = stored.or(linked) {
            mixed_imdb |= imdb.as_ref().is_some_and(|old| old != &id);
            imdb = Some(id);
        }
        if let Some(id) = native_id(series_tmdb_id) {
            mixed_tmdb |= tmdb.replace(id).is_some_and(|old| old != id);
        }
    }
    if !mixed_tvdb && let Some(id) = tvdb {
        return Some((crate::Core::tvdb::series_url(id), Site::Tvdb));
    }
    if !mixed_imdb && let Some(id) = imdb {
        return Some((omdb::imdb_title_url(&id), Site::Imdb));
    }
    if !mixed_tmdb && let Some(id) = tmdb {
        return Some((tmdb::show_url(id), Site::Tmdb));
    }
    None
}

/// Use the same position in the series panel, Episode Info and Review Matches.
/// A missing season means absolute numbering. Season zero is an actual season.
/// An episode known by the day it aired has the day for its position, whatever its season.
pub(crate) fn episode_position(season: Option<u32>, episode: u32) -> String {
    if let Some(day) = AirDate::from_number(episode) {
        return day.to_string();
    }
    match season {
        Some(season) => format!("S{season:02}E{episode:02}"),
        None => format!("Episode {episode}"),
    }
}

/// Scans use "Episode" for a missing title, and imports can contain N/A.
pub(crate) fn episode_title(name: &str) -> Option<&str> {
    let name = name.trim();
    (!scores::missing(name) && !name.eq_ignore_ascii_case("Episode")).then_some(name)
}

/// Episode rows, Continue Watching and removal prompts all put the title first.
pub fn episode_display_line(episode_name: &str, season: Option<u32>, episode: u32) -> String {
    let position = episode_position(season, episode);
    let Some(name) = episode_title(episode_name) else {
        return position;
    };
    if name.eq_ignore_ascii_case(&position) {
        position
    } else if season.is_some() || AirDate::from_number(episode).is_some() {
        format!("{name} · {position}")
    } else {
        format!("{name}: {position}")
    }
}

/// Empty values and provider placeholders cannot replace a known release year.
pub(crate) fn known_year_display(year: &str) -> bool {
    shelf::first_year(year).is_some()
}

/// A movie's title with its year, `The Matrix (1999)`; just the title when the year is not known
/// (home videos and other unmatched files), rather than `Holiday 2019 ()`.
pub fn movie_display_title(title: &str, year: &str) -> String {
    let year = year.trim();
    let premiere = shelf::year_number(year);
    if premiere == 0 {
        title.to_owned()
    } else {
        // A provider can return both a dated title and a separate year
        // range. Keep a different year when it belongs to the title.
        let name = shelf::title_without_year(title, premiere);
        format!("{name} ({year})")
    }
}

/// Formats raw byte sizes into human-readable strings (e.g. `1.42 GB`).
pub fn format_file_size(bytes: u128) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    const TB: f64 = GB * 1024.0;
    let b = bytes as f64;
    if b >= TB {
        format!("{:.2} TB", b / TB)
    } else if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.0} KB", b / KB)
    } else {
        format!("{} B", bytes)
    }
}

/// A library's name in the sidebar: its folder's name, or its whole path for a drive's root.
pub(crate) fn library_name(folder: &Path) -> String {
    folder
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| folder_display(folder))
}

pub(crate) fn folder_display(folder: &Path) -> String {
    folder.display().to_string()
}
