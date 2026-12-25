mod config;
mod labels;
mod links;
mod paths;
mod record;
#[cfg(test)]
mod tests;

use crate::Core::{imdb_data, omdb, parallel, parser, scores, shelf, tmdb};
pub(crate) use config::{AppConfig, LibraryEntry};
pub(crate) use labels::{
    MediaSize, SERIES_INFO, episode_display_line, episode_position, episode_title, folder_display,
    format_file_size, known_year_display, library_name, movie_display_title, series_imdb_rating_of,
    series_info_link, series_open_link, series_plot_of,
};
use labels::{Site, has_imdb_match, imdb_page_id};
pub(crate) use links::{SeriesLinks, ShowFolder, native_id, show_folder};
#[cfg(test)]
pub(crate) use paths::ordinary_windows_component;
#[cfg(any(windows, test))]
pub(crate) use paths::ordinary_windows_path;
pub(crate) use paths::{
    is_video_path_query, library_path, pasted_file, unquote_video_search, valid_library_key,
    video_search_name,
};
pub(crate) use record::{
    AxonCatalogRecord, ExtendedDetails, FileFingerprint, PosterKind, drop_file_numbers,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

/// One library's catalog, as the app holds it while the library is open.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AxonDirectoryCatalog {
    pub series_links: SeriesLinks,
    /// Platform volume and directory identifiers observed during a completed scan.
    pub root_identity: String,
    /// The library folder, as the sidebar shows it.
    pub library_root: String,
    /// Video records keyed by library-relative paths with forward slashes.
    pub entries: BTreeMap<String, AxonCatalogRecord>,
}

impl AxonDirectoryCatalog {
    /// The URL and the IMDb ID can come from different episodes. Only replace
    /// the exact address that failed, or fill an empty address on an ID lookup.
    pub fn apply_poster_url(
        &mut self,
        imdb: &str,
        previous: &str,
        url: &str,
        fill: bool,
    ) -> crate::Core::merge::RecordEdits {
        let mut changed = crate::Core::merge::RecordEdits::default();
        let url = url.trim();
        let previous = previous.trim();
        if !imdb_data::valid_title_id(imdb) || scores::missing(url) {
            return changed;
        }
        let group = format!("id:{imdb}");
        let mut replaced_kinds = std::collections::BTreeSet::new();
        // A whole show can share an address, including through a
        // confirmed provider alias. Keep the result sparse for a movie.
        parallel::select(
            self.entries.iter(),
            256,
            |(key, record)| {
                let old = crate::Core::posters::poster_address(record.poster_url());
                let eligible = if old.is_empty() {
                    fill
                } else {
                    old == previous
                };
                if !eligible || old == url {
                    return None;
                }
                (record.poster_imdb_id().trim() == imdb
                    || self.series_links.identity_key(record).as_deref() == Some(group.as_str()))
                .then(|| (key.clone(), (!old.is_empty()).then(|| record.poster_kind())))
            },
            |(key, replaced)| {
                changed.keys.insert(key);
                // Only an exact match for the failed URL can be replaced.
                if let Some(kind) = replaced {
                    replaced_kinds.insert(kind);
                }
            },
        );
        changed.old_posters.extend(
            replaced_kinds
                .into_iter()
                .map(|kind| (kind, previous.to_owned())),
        );
        for key in &changed.keys {
            self.entries
                .get_mut(key)
                .expect("selected poster entry")
                .set_poster_url(url.to_owned());
        }
        changed
    }

    pub fn reindex_series(&mut self) {
        self.series_links =
            SeriesLinks::build(self.entries.values(), Path::new(&self.library_root));
    }

    /// Hidden extras can supply an ID pair or expose a conflict between two
    /// providers. Filtering must not change which series a visible file belongs to.
    pub fn reindex_series_with_hidden(&mut self, hidden: &BTreeMap<String, AxonCatalogRecord>) {
        self.series_links = SeriesLinks::build(
            self.entries.values().chain(hidden.values()),
            Path::new(&self.library_root),
        );
    }
}

/// Search candidate returned by OMDb search (`&s=`) for the interactive Fix Match modal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OmdbSearchCandidate {
    pub imdb_id: String,
    pub title: String,
    pub year: String,
    pub media_type: String,
}

/// Sort modes available in the main toolbar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortMode {
    TitleAsc = 0,
    TitleDesc = 1,
    YearNewest = 2,
    YearOldest = 3,
    RatingHigh = 4,
}

impl SortMode {
    pub fn from_index(index: i32) -> Self {
        match index {
            1 => Self::TitleDesc,
            2 => Self::YearNewest,
            3 => Self::YearOldest,
            4 => Self::RatingHigh,
            _ => Self::TitleAsc,
        }
    }
}

/// Library-wide figures shared by Browse, the footer and scan results.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LibraryStats {
    pub movie_count: usize,
    pub series_count: usize,
    pub episode_count: usize,
    pub unmatched_count: usize,
    pub missing_rating_count: usize,
    pub movies_size: MediaSize,
    pub television_size: MediaSize,
}

impl LibraryStats {
    pub fn total_size(&self) -> MediaSize {
        MediaSize {
            bytes: self.movies_size.bytes + self.television_size.bytes,
            incomplete: self.movies_size.incomplete || self.television_size.incomplete,
        }
    }
}
