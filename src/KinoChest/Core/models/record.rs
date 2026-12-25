//! One catalogued video: a movie or an episode.
use super::*;

/// File metadata stored with the video record so scans can skip unchanged files.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, Default, PartialEq, Eq, Hash)]
#[serde(deny_unknown_fields)]
pub struct FileFingerprint {
    pub size_bytes: u64,
    pub modified_unix_secs: u64,
    #[serde(default, skip_serializing_if = "whole_second")]
    pub modified_subsec_nanos: u32,
    /// A volume and file number, where the filesystem supplies them. Store
    /// the two whole numbers exactly, including when the high bit is set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub object: Option<[u64; 2]>,
}

fn whole_second(nanos: &u32) -> bool {
    *nanos == 0
}

impl FileFingerprint {
    pub fn from_metadata(size_bytes: u64, modified: std::time::SystemTime) -> Self {
        let duration = modified
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default();
        Self {
            size_bytes,
            modified_unix_secs: duration.as_secs(),
            modified_subsec_nanos: duration.subsec_nanos(),
            object: None,
        }
    }

    pub fn with_object(self, object: Option<[u64; 2]>) -> Self {
        Self { object, ..self }
    }

    /// A move across volumes can change the file number. Compare only size
    /// and modification time when finding candidates for a reviewed move.
    pub fn content_stamp(self) -> Self {
        self.with_object(None)
    }

    /// Only use for an unambiguous missing-source/new-destination pair.
    /// A move within a volume should retain its file number.
    pub fn can_move_to(self, next: Self) -> bool {
        self.content_stamp() == next.content_stamp()
            && match (self.object, next.object) {
                (Some([drive, id]), Some([other, new_id])) => drive != other || id == new_id,
                (Some(_), None) => false,
                (None, _) => true,
            }
    }

    /// All fields are zero when the scan could not read the file metadata.
    pub fn is_unknown(&self) -> bool {
        self.size_bytes == 0 && self.modified_unix_secs == 0 && self.modified_subsec_nanos == 0
    }
}

/// Extended IMDb/OMDb details shown on a title's info page.
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ExtendedDetails {
    #[serde(default)]
    pub imdb_rating: String,
    #[serde(default)]
    pub runtime: String,
    #[serde(default)]
    pub genre: String,
    #[serde(default)]
    pub director: String,
    #[serde(default)]
    pub plot: String,
    /// OMDb's poster image URL (for a TV episode, the series' poster). Written only when known.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub poster_url: String,
    /// Rotten Tomatoes' score ("83%"), as OMDb gives it. Written only when known.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub rotten_tomatoes: String,
    /// Metacritic's score out of 100 ("73"), as OMDb gives it. Written only when known.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub metacritic: String,
}

/// Whose poster a poster is, which decides the folder it is kept in inside the posters folder:
/// a movie's in `movies`, a TV show's (every episode shows its show's) in `tvshows`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum PosterKind {
    Movie,
    Show,
}

impl PosterKind {
    pub const ALL: [PosterKind; 2] = [PosterKind::Movie, PosterKind::Show];

    /// The folder its posters are kept in, inside the posters folder.
    pub fn folder(self) -> &'static str {
        match self {
            PosterKind::Movie => "movies",
            PosterKind::Show => "tvshows",
        }
    }
}

fn is_false(value: &bool) -> bool {
    !*value
}

/// Takes the file numbers out of videos on a drive where they do not last (see
/// `media_identity`). Returns how many videos had one.
pub(crate) fn drop_file_numbers<'a>(
    records: impl Iterator<Item = &'a mut AxonCatalogRecord>,
) -> usize {
    let mut dropped = 0;
    for record in records {
        let saved = *record.fingerprint();
        if saved.object.is_some() {
            record.set_fingerprint(saved.content_stamp());
            dropped += 1;
        }
    }
    dropped
}

fn is_zero(value: &u64) -> bool {
    *value == 0
}

/// One video, as `serde_axon` encodes it: a node named Movie or TvSeriesEpisode. A library's
/// catalogue document writes it as a `movie` or `episode` node (see [`crate::Core::catalogue`]).
/// Unset optional metadata is omitted and restored to its default when the record is read.
///
/// An episode carries its series' name, IDs, links, plot, and rating besides its own, so it is
/// about two hundred bytes larger than a movie. Records are kept once each in the catalog's
/// map, so the difference is not worth an allocation per episode to box it away.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub enum AxonCatalogRecord {
    Movie {
        title: String,
        year: String,
        imdb_id: String,
        imdb_url: String,
        raw_filename: String,
        file_path: String,
        watched: bool,
        fingerprint: FileFingerprint,
        details: ExtendedDetails,
        /// Set by Fix Match: scans never replace a manually chosen match.
        #[serde(default, skip_serializing_if = "is_false")]
        manual_match: bool,
        /// When a service last gave a definitive answer for this file (0 = never).
        /// Unmatched files are only re-queried after a retry window, which keeps scans inside
        /// OMDb's daily quota.
        #[serde(default, skip_serializing_if = "is_zero")]
        last_lookup_unix_secs: u64,
        /// The shelf the user chose for this title in the shelf view (empty = chosen from its
        /// genres). Kept across rescans and Fix Match.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        shelf_genre: String,
        /// TMDB's ID for the movie, when TMDB identified it.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        tmdb_id: String,
        /// TMDB identified the movie, but OMDb could not be asked for its IMDb rating (its daily
        /// limit was used up, or it was unreachable): the next scan asks again.
        #[serde(default, skip_serializing_if = "is_false")]
        omdb_pending: bool,
        /// When the IMDb ratings file the movie's rating was last taken from was downloaded (0 =
        /// never; see `imdb_data`): IMDb's own rating replaces OMDb's wherever IMDb has one, and
        /// is taken again a day later. Written only when set.
        #[serde(default, skip_serializing_if = "is_zero")]
        imdb_rated_unix_secs: u64,
        /// The series of movies TMDB puts the movie in: its collection's name ("Pines of the
        /// Caribbean Collection") and TMDB ID, so a sort by title keeps the series together in
        /// release order (see `collections`). Written only when it is in one.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        collection: String,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        collection_tmdb_id: String,
        /// When TMDB was last asked which series the movie is in (0 = never; see
        /// `collections`). Written only when set.
        #[serde(default, skip_serializing_if = "is_zero")]
        collection_checked_unix_secs: u64,
        /// Last request for Rotten Tomatoes and Metacritic scores from OMDb
        /// during a lookup or a background refresh. Zero means never requested.
        #[serde(default, skip_serializing_if = "is_zero")]
        scores_checked_unix_secs: u64,
        /// Date first catalogued for Recently Added. Kept across new lookups,
        /// moves and renames. Zero means the date is unknown.
        #[serde(default, skip_serializing_if = "is_zero")]
        added_unix_secs: u64,
    },
    TvSeriesEpisode {
        show_name: String,
        /// Formatted per user specification:
        /// - Single season: `year` (renders as `<tvshowName> (year):`)
        /// - Multi-season finished: `startYear - endYear` (renders as `<tvshowName> (year - year):`)
        /// - Multi-season ongoing: `startYear - Present`
        year_display: String,
        series_imdb_id: String,
        series_imdb_url: String,
        episode_name: String,
        /// `None` for an episode numbered only within its show (`Episode 4`), with no season.
        /// Written only when known.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        season_number: Option<u32>,
        episode_number: u32,
        episode_imdb_id: String,
        episode_imdb_url: String,
        raw_filename: String,
        file_path: String,
        watched: bool,
        fingerprint: FileFingerprint,
        details: ExtendedDetails,
        /// Set by Fix Match: scans never replace a manually chosen match.
        #[serde(default, skip_serializing_if = "is_false")]
        manual_match: bool,
        /// When a service last gave a definitive answer for this file (0 = never).
        #[serde(default, skip_serializing_if = "is_zero")]
        last_lookup_unix_secs: u64,
        /// The shelf the user chose for the whole series (set on every episode; empty = chosen
        /// from its genres). Kept across rescans and Fix Match.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        shelf_genre: String,
        /// TVDb's IDs for the series and the episode, when TVDb identified it.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        series_tvdb_id: String,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        episode_tvdb_id: String,
        /// TVDb or TMDB identified the episode, but OMDb could not be asked for its IMDb
        /// rating and links (its daily limit was used up, or it was unreachable): the next scan
        /// asks again.
        #[serde(default, skip_serializing_if = "is_false")]
        omdb_pending: bool,
        /// TMDB's IDs for the series and the episode, when TMDB identified it.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        series_tmdb_id: String,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        episode_tmdb_id: String,
        /// What the series is about (its overview), from the service that identified it, for the
        /// series' page. Kept on every episode, as the show's name is. Written only when known.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        series_plot: String,
        /// IMDb's rating of the whole series, for the series' page; the episode's own is in its
        /// details. Kept on every episode. Written only when known.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        series_imdb_rating: String,
        /// When the IMDb ratings file the episode's and its series' ratings were last taken from
        /// was downloaded, as for a movie (0 = never). Written only when set.
        #[serde(default, skip_serializing_if = "is_zero")]
        imdb_rated_unix_secs: u64,
        /// When IMDb's episode list was last looked through for the episode's IMDb ID, OMDb
        /// having given none (0 = never; see `imdb_data`): an episode the list did not have is
        /// looked for again a week later. Written only when set.
        #[serde(default, skip_serializing_if = "is_zero")]
        imdb_listed_unix_secs: u64,
        /// Date first catalogued for Recently Added. Zero means the date is unknown.
        #[serde(default, skip_serializing_if = "is_zero")]
        added_unix_secs: u64,
    },
}

impl AxonCatalogRecord {
    /// Whether OMDb, TVDb, or TMDB identified this video (else it is listed under
    /// Unmatched).
    pub fn has_match(&self) -> bool {
        match self {
            Self::Movie {
                imdb_id,
                imdb_url,
                tmdb_id,
                ..
            } => native_id(tmdb_id).is_some() || has_imdb_match(imdb_id, imdb_url),
            Self::TvSeriesEpisode {
                series_imdb_id,
                series_imdb_url,
                episode_imdb_id,
                episode_imdb_url,
                series_tvdb_id,
                series_tmdb_id,
                episode_tvdb_id,
                episode_tmdb_id,
                ..
            } => {
                [
                    series_tvdb_id,
                    series_tmdb_id,
                    episode_tvdb_id,
                    episode_tmdb_id,
                ]
                .iter()
                .any(|id| native_id(id).is_some())
                    || has_imdb_match(series_imdb_id, series_imdb_url)
                    || has_imdb_match(episode_imdb_id, episode_imdb_url)
            }
        }
    }

    /// TVDb or TMDB identified this video but its IMDb rating and links are still to be
    /// fetched from OMDb.
    pub fn is_omdb_pending(&self) -> bool {
        match self {
            AxonCatalogRecord::Movie { omdb_pending, .. }
            | AxonCatalogRecord::TvSeriesEpisode { omdb_pending, .. } => *omdb_pending,
        }
    }

    /// The title's own page and the site it is on: a movie's IMDb page, else TMDB's; an episode's
    /// TVDb page, else IMDb's, else TMDB's (when TMDB has the episode and the file names its
    /// season). `None` when no site has a page for it: a series' page is never the episode's.
    fn own_page(&self) -> Option<(String, Site)> {
        match self {
            AxonCatalogRecord::Movie {
                imdb_id,
                imdb_url,
                tmdb_id,
                ..
            } => {
                if let Some(id) = imdb_page_id(imdb_id, imdb_url) {
                    Some((omdb::imdb_title_url(&id), Site::Imdb))
                } else {
                    let id = native_id(tmdb_id)?;
                    Some((tmdb::movie_url(id), Site::Tmdb))
                }
            }
            AxonCatalogRecord::TvSeriesEpisode {
                episode_tvdb_id,
                series_tmdb_id,
                episode_tmdb_id,
                season_number,
                episode_number,
                ..
            } => {
                if let Some(id) = native_id(episode_tvdb_id) {
                    return Some((crate::Core::tvdb::episode_url(id), Site::Tvdb));
                }
                let imdb = self.episode_imdb_url_effective();
                if !imdb.is_empty() {
                    return Some((imdb, Site::Imdb));
                }
                match (native_id(series_tmdb_id), season_number) {
                    (Some(series), Some(season)) if native_id(episode_tmdb_id).is_some() => Some((
                        tmdb::episode_url(series, *season, *episode_number),
                        Site::Tmdb,
                    )),
                    _ => None,
                }
            }
        }
    }

    /// The site a title's links look to first: IMDb for a movie, TVDb for TV.
    fn first_site(&self) -> Site {
        match self {
            AxonCatalogRecord::Movie { .. } => Site::Imdb,
            AxonCatalogRecord::TvSeriesEpisode { .. } => Site::Tvdb,
        }
    }

    /// The title's own page and its site's name (a movie's row button): `"IMDb"`, else `"TMDB"`
    /// for a movie; `"TVDb"`, else `"IMDb"`, else `"TMDB"` for an episode. Empty, named for the
    /// site looked to first, when no site has a page for it.
    pub fn primary_link(&self) -> (String, &'static str) {
        match self.own_page() {
            Some((url, site)) => (url, site.name()),
            None => (String::new(), self.first_site().name()),
        }
    }

    /// The info page's button, and the item of the context menu of a movie or an episode: the
    /// title's own page, named for its site. A movie's page on IMDb, else TMDB ("Open on IMDb",
    /// "Open on TMDB"); an episode's own page on TVDb, else IMDb, else TMDB ("Open on TVDb", …),
    /// never its series' (Series Info opens that). Empty, named for the site looked to first,
    /// when no site has a page for it.
    pub fn info_link(&self) -> (String, &'static str) {
        match self.own_page() {
            Some((url, site)) => (url, site.open_label()),
            None => (String::new(), self.first_site().open_label()),
        }
    }

    pub fn is_watched(&self) -> bool {
        match self {
            AxonCatalogRecord::Movie { watched, .. } => *watched,
            AxonCatalogRecord::TvSeriesEpisode { watched, .. } => *watched,
        }
    }

    pub fn set_watched(&mut self, value: bool) {
        match self {
            AxonCatalogRecord::Movie { watched, .. } => *watched = value,
            AxonCatalogRecord::TvSeriesEpisode { watched, .. } => *watched = value,
        }
    }

    pub fn is_manual_match(&self) -> bool {
        match self {
            AxonCatalogRecord::Movie { manual_match, .. } => *manual_match,
            AxonCatalogRecord::TvSeriesEpisode { manual_match, .. } => *manual_match,
        }
    }

    pub fn set_manual_match(&mut self, value: bool) {
        match self {
            AxonCatalogRecord::Movie { manual_match, .. } => *manual_match = value,
            AxonCatalogRecord::TvSeriesEpisode { manual_match, .. } => *manual_match = value,
        }
    }

    pub fn last_lookup_unix_secs(&self) -> u64 {
        match self {
            AxonCatalogRecord::Movie {
                last_lookup_unix_secs,
                ..
            } => *last_lookup_unix_secs,
            AxonCatalogRecord::TvSeriesEpisode {
                last_lookup_unix_secs,
                ..
            } => *last_lookup_unix_secs,
        }
    }

    pub fn file_path(&self) -> &str {
        match self {
            AxonCatalogRecord::Movie { file_path, .. } => file_path,
            AxonCatalogRecord::TvSeriesEpisode { file_path, .. } => file_path,
        }
    }

    pub fn set_file_path(&mut self, value: String) {
        match self {
            AxonCatalogRecord::Movie { file_path, .. } => *file_path = value,
            AxonCatalogRecord::TvSeriesEpisode { file_path, .. } => *file_path = value,
        }
    }

    pub fn raw_filename(&self) -> &str {
        match self {
            AxonCatalogRecord::Movie { raw_filename, .. } => raw_filename,
            AxonCatalogRecord::TvSeriesEpisode { raw_filename, .. } => raw_filename,
        }
    }

    pub fn set_raw_filename(&mut self, value: String) {
        match self {
            AxonCatalogRecord::Movie { raw_filename, .. } => *raw_filename = value,
            AxonCatalogRecord::TvSeriesEpisode { raw_filename, .. } => *raw_filename = value,
        }
    }

    pub fn fingerprint(&self) -> &FileFingerprint {
        match self {
            AxonCatalogRecord::Movie { fingerprint, .. } => fingerprint,
            AxonCatalogRecord::TvSeriesEpisode { fingerprint, .. } => fingerprint,
        }
    }

    pub fn set_fingerprint(&mut self, value: FileFingerprint) {
        match self {
            AxonCatalogRecord::Movie { fingerprint, .. } => *fingerprint = value,
            AxonCatalogRecord::TvSeriesEpisode { fingerprint, .. } => *fingerprint = value,
        }
    }

    pub fn details(&self) -> &ExtendedDetails {
        match self {
            AxonCatalogRecord::Movie { details, .. } => details,
            AxonCatalogRecord::TvSeriesEpisode { details, .. } => details,
        }
    }

    fn details_mut(&mut self) -> &mut ExtendedDetails {
        match self {
            AxonCatalogRecord::Movie { details, .. } => details,
            AxonCatalogRecord::TvSeriesEpisode { details, .. } => details,
        }
    }

    /// The poster image URL (the series' poster for an episode), empty when unknown.
    pub fn poster_url(&self) -> &str {
        &self.details().poster_url
    }

    /// Whose poster [`poster_url`](Self::poster_url) is: a movie's, or (for an episode) a show's.
    pub fn poster_kind(&self) -> PosterKind {
        match self {
            AxonCatalogRecord::Movie { .. } => PosterKind::Movie,
            AxonCatalogRecord::TvSeriesEpisode { .. } => PosterKind::Show,
        }
    }

    pub fn set_poster_url(&mut self, value: String) {
        self.details_mut().poster_url = value;
    }

    /// Sets the IMDb rating a lookup gave (OMDb's), and when it was made. IMDb's own is then due
    /// (see [`imdb_rated_unix_secs`](Self::imdb_rated_unix_secs)), to replace it where IMDb has
    /// one.
    pub fn set_imdb_rating(&mut self, rating: String, looked_up_at: u64) {
        self.details_mut().imdb_rating = rating;
        match self {
            AxonCatalogRecord::Movie {
                last_lookup_unix_secs,
                imdb_rated_unix_secs,
                ..
            }
            | AxonCatalogRecord::TvSeriesEpisode {
                last_lookup_unix_secs,
                imdb_rated_unix_secs,
                ..
            } => {
                *last_lookup_unix_secs = looked_up_at;
                *imdb_rated_unix_secs = 0;
            }
        }
    }

    /// The title's own IMDb ID: a movie's, or an episode's (empty when unknown).
    pub fn title_imdb_id(&self) -> &str {
        match self {
            AxonCatalogRecord::Movie { imdb_id, .. } => imdb_id,
            AxonCatalogRecord::TvSeriesEpisode {
                episode_imdb_id,
                series_imdb_id,
                ..
            } => {
                if episode_imdb_id.trim() == series_imdb_id.trim() {
                    ""
                } else {
                    episode_imdb_id
                }
            }
        }
    }

    /// An episode's series' IMDb ID (empty when unknown, and for a movie).
    pub fn series_imdb_id(&self) -> &str {
        match self {
            AxonCatalogRecord::Movie { .. } => "",
            AxonCatalogRecord::TvSeriesEpisode { series_imdb_id, .. } => series_imdb_id,
        }
    }

    /// An episode's season (none for an `Episode N` file) and episode, as its file numbers it;
    /// `None` for a movie.
    pub fn episode_numbers(&self) -> Option<(Option<u32>, u32)> {
        match self {
            AxonCatalogRecord::Movie { .. } => None,
            AxonCatalogRecord::TvSeriesEpisode {
                season_number,
                episode_number,
                ..
            } => Some((*season_number, *episode_number)),
        }
    }

    /// Gives an episode the IMDb ID found for it, and its IMDb page, where it has none (a movie
    /// is left as it is). Returns true when it changed.
    pub fn set_episode_imdb_id(&mut self, id: &str) -> bool {
        use crate::Core::imdb_data::verified_identity;
        let Self::TvSeriesEpisode {
            episode_imdb_id,
            episode_imdb_url,
            series_imdb_id,
            series_imdb_url,
            imdb_rated_unix_secs,
            details,
            ..
        } = self
        else {
            return false;
        };
        if !imdb_data::valid_title_id(id) || episode_imdb_id.as_str() == id {
            return false;
        }
        let Some(previous) = verified_identity(episode_imdb_id, episode_imdb_url) else {
            return false;
        };
        let stored = verified_identity(series_imdb_id, "").flatten();
        let linked = verified_identity("", series_imdb_url).flatten();
        if stored.zip(linked).is_some_and(|(a, b)| a != b) {
            return false;
        }
        let parent = stored.or(linked);
        let incoming = verified_identity(id, "").flatten();
        if incoming == parent {
            return false;
        }
        // An empty field, N/A or an equivalent saved page does not invalidate
        // the episode's own score. A duplicated show ID cannot vouch for it.
        if previous.is_some() && previous == parent {
            details.imdb_rating.clear();
        } else if previous.is_some() && previous != incoming {
            return false;
        }
        *episode_imdb_id = id.to_string();
        *episode_imdb_url = omdb::imdb_title_url(id);
        // Any previous dataset check could rate the series only.
        *imdb_rated_unix_secs = 0;
        true
    }

    /// Sets the title's own IMDb rating (IMDb's, from its data), without touching when it was
    /// looked up. Returns true when it changed.
    pub fn set_title_imdb_rating(&mut self, rating: &str) -> bool {
        let details = self.details_mut();
        if details.imdb_rating == rating {
            return false;
        }
        details.imdb_rating = rating.to_string();
        true
    }

    /// When the IMDb ratings file the title's ratings were last taken from was downloaded
    /// (0 = never; see `imdb_data`).
    pub fn imdb_rated_unix_secs(&self) -> u64 {
        match self {
            AxonCatalogRecord::Movie {
                imdb_rated_unix_secs,
                ..
            }
            | AxonCatalogRecord::TvSeriesEpisode {
                imdb_rated_unix_secs,
                ..
            } => *imdb_rated_unix_secs,
        }
    }

    /// When a scan added the title to the catalogue. Zero means the date is unknown.
    pub fn added_unix_secs(&self) -> u64 {
        match self {
            AxonCatalogRecord::Movie {
                added_unix_secs, ..
            }
            | AxonCatalogRecord::TvSeriesEpisode {
                added_unix_secs, ..
            } => *added_unix_secs,
        }
    }

    /// Records when a scan added the title to the catalog.
    pub fn set_added_unix_secs(&mut self, added: u64) {
        match self {
            AxonCatalogRecord::Movie {
                added_unix_secs, ..
            }
            | AxonCatalogRecord::TvSeriesEpisode {
                added_unix_secs, ..
            } => *added_unix_secs = added,
        }
    }

    /// Records when the IMDb ratings file the title's ratings were taken from was downloaded.
    /// Returns true when it changed.
    pub fn set_imdb_rated_unix_secs(&mut self, taken: u64) -> bool {
        match self {
            AxonCatalogRecord::Movie {
                imdb_rated_unix_secs,
                ..
            }
            | AxonCatalogRecord::TvSeriesEpisode {
                imdb_rated_unix_secs,
                ..
            } => {
                let changed = *imdb_rated_unix_secs != taken;
                *imdb_rated_unix_secs = taken;
                changed
            }
        }
    }

    /// A movie's TMDB ID, when TMDB identified it (`None` for an episode).
    pub fn movie_tmdb_id(&self) -> Option<u64> {
        match self {
            AxonCatalogRecord::Movie { tmdb_id, .. } => native_id(tmdb_id),
            AxonCatalogRecord::TvSeriesEpisode { .. } => None,
        }
    }

    /// The TMDB ID of the series of movies a movie is in (empty when it is in none, or it has
    /// not been asked; and for an episode).
    pub fn collection_tmdb_id(&self) -> &str {
        match self {
            AxonCatalogRecord::Movie {
                collection_tmdb_id, ..
            } => collection_tmdb_id,
            AxonCatalogRecord::TvSeriesEpisode { .. } => "",
        }
    }

    /// When TMDB was last asked which series of movies a movie is in (0 = never, and for an
    /// episode).
    pub fn collection_checked_unix_secs(&self) -> u64 {
        match self {
            AxonCatalogRecord::Movie {
                collection_checked_unix_secs,
                ..
            } => *collection_checked_unix_secs,
            AxonCatalogRecord::TvSeriesEpisode { .. } => 0,
        }
    }

    /// Keeps the series of movies TMDB says a movie is in (its collection's TMDB ID and name;
    /// both empty for none), and when TMDB said so; an episode is left as it is. Returns
    /// whether the series changed, and whether anything did.
    pub fn set_collection(&mut self, id: &str, name: &str, checked: u64) -> (bool, bool) {
        match self {
            AxonCatalogRecord::Movie {
                collection,
                collection_tmdb_id,
                collection_checked_unix_secs,
                ..
            } => {
                let series_changed = collection_tmdb_id != id;
                let changed = series_changed
                    || collection != name
                    || *collection_checked_unix_secs != checked;
                *collection_tmdb_id = id.to_string();
                *collection = name.to_string();
                *collection_checked_unix_secs = checked;
                (series_changed, changed)
            }
            AxonCatalogRecord::TvSeriesEpisode { .. } => (false, false),
        }
    }

    /// Keeps the series of movies `earlier` (this movie's record before a scan looked it up
    /// again) was found in, and when TMDB was asked, when the scan did not ask TMDB and the movie
    /// is still the same one (the same IMDb ID). Otherwise, and for an episode, changes nothing.
    pub fn keep_collection_of(&mut self, earlier: &AxonCatalogRecord) {
        if let (
            AxonCatalogRecord::Movie {
                imdb_id,
                collection,
                collection_tmdb_id,
                collection_checked_unix_secs,
                ..
            },
            AxonCatalogRecord::Movie {
                imdb_id: earlier_imdb_id,
                collection: earlier_collection,
                collection_tmdb_id: earlier_collection_tmdb_id,
                collection_checked_unix_secs: earlier_checked,
                ..
            },
        ) = (self, earlier)
            && *collection_checked_unix_secs == 0
            && !imdb_id.trim().is_empty()
            && imdb_id.trim() == earlier_imdb_id.trim()
        {
            collection.clone_from(earlier_collection);
            collection_tmdb_id.clone_from(earlier_collection_tmdb_id);
            *collection_checked_unix_secs = *earlier_checked;
        }
    }

    /// When IMDb's listing or a native provider last answered an episode-ID check (0 = never,
    /// and for a movie).
    pub fn imdb_listed_unix_secs(&self) -> u64 {
        match self {
            AxonCatalogRecord::Movie { .. } => 0,
            AxonCatalogRecord::TvSeriesEpisode {
                imdb_listed_unix_secs,
                ..
            } => *imdb_listed_unix_secs,
        }
    }

    /// Records when IMDb's episode list was looked through for an episode's IMDb ID (a movie is
    /// left as it is). Returns true when it changed.
    pub fn set_imdb_listed_unix_secs(&mut self, taken: u64) -> bool {
        match self {
            AxonCatalogRecord::TvSeriesEpisode {
                imdb_listed_unix_secs,
                ..
            } if *imdb_listed_unix_secs != taken => {
                *imdb_listed_unix_secs = taken;
                true
            }
            _ => false,
        }
    }

    /// OMDb's genres for this title, in OMDb's order (`"Action, Sci-Fi"` → `["Action", "Sci-Fi"]`).
    pub fn genres(&self) -> Vec<&str> {
        scores::genre_names(&self.details().genre).collect()
    }

    /// The shelf the user chose (empty when the shelf follows the genres).
    pub fn shelf_genre(&self) -> &str {
        match self {
            AxonCatalogRecord::Movie { shelf_genre, .. } => shelf_genre,
            AxonCatalogRecord::TvSeriesEpisode { shelf_genre, .. } => shelf_genre,
        }
    }

    pub fn set_shelf_genre(&mut self, value: String) {
        match self {
            AxonCatalogRecord::Movie { shelf_genre, .. } => *shelf_genre = value,
            AxonCatalogRecord::TvSeriesEpisode { shelf_genre, .. } => *shelf_genre = value,
        }
    }

    /// The IMDb ID a poster can be looked up by: the movie's, or the series' for an episode.
    pub fn poster_imdb_id(&self) -> &str {
        match self {
            AxonCatalogRecord::Movie { imdb_id, .. } => imdb_id,
            AxonCatalogRecord::TvSeriesEpisode { series_imdb_id, .. } => series_imdb_id,
        }
    }

    /// An episode must never open either of the series references.
    pub fn episode_imdb_url_effective(&self) -> String {
        let Self::TvSeriesEpisode {
            episode_imdb_id,
            episode_imdb_url,
            series_imdb_id,
            series_imdb_url,
            ..
        } = self
        else {
            return String::new();
        };
        let Some(id) = imdb_page_id(episode_imdb_id, episode_imdb_url) else {
            return String::new();
        };
        if id.eq_ignore_ascii_case(series_imdb_id.trim())
            || omdb::normalize_imdb_id(series_imdb_url).as_ref() == Some(&id)
        {
            return String::new();
        }
        omdb::imdb_title_url(&id)
    }

    /// Key that groups episodes of one show: the series IMDb ID when known, else its TVDb ID,
    /// else its TMDB ID, else the show name. Grouping by ID keeps a show in one card even when its episodes were
    /// fetched years apart and carry different year ranges (`2019 - Present` vs `2019 - 2023`).
    pub fn series_group_key(&self) -> Option<String> {
        match self {
            AxonCatalogRecord::Movie { .. } => None,
            AxonCatalogRecord::TvSeriesEpisode {
                series_imdb_id,
                series_tvdb_id,
                series_tmdb_id,
                show_name,
                file_path,
                year_display,
                ..
            } => Some(if imdb_data::valid_title_id(series_imdb_id.trim()) {
                format!("id:{}", series_imdb_id.trim())
            } else if let Some(id) = native_id(series_tvdb_id) {
                format!("tvdb:{id}")
            } else if let Some(id) = native_id(series_tmdb_id) {
                format!("tmdb:{id}")
            } else {
                // Only use a local group when the provider has not supplied an identity.
                // Lengths keep names with punctuation unambiguous. Group season folders
                // with their parent show but keep distinct roots and release years apart.
                let dir = show_folder(file_path);
                // Search, series grouping and shelf inheritance must agree on
                // the two lowercase forms of Greek sigma.
                let name = shelf::search_key(show_name.trim());
                let year = year_display.trim();
                let parent = dir.to_string_lossy();
                #[cfg(windows)]
                let parent = parent.replace('\\', "/");
                format!("name:{}:{name}:{}:{year}:{parent}", name.len(), year.len())
            }),
        }
    }

    /// Updates a TV episode with what a scan learned about its series: show name, year display,
    /// and, when the services had them, the series poster, what the series is about, and IMDb's
    /// rating of it (OMDb's, so IMDb's own is then due, to replace it where IMDb has one).
    /// Returns true when anything changed.
    pub fn apply_series_info(
        &mut self,
        new_show_name: &str,
        new_year_display: &str,
        new_poster_url: &str,
        new_plot: &str,
        new_imdb_rating: &str,
    ) -> bool {
        match self {
            AxonCatalogRecord::Movie { .. } => false,
            AxonCatalogRecord::TvSeriesEpisode {
                show_name,
                year_display,
                details,
                series_plot,
                series_imdb_rating,
                imdb_rated_unix_secs,
                ..
            } => {
                // Partial replies must leave the last usable values and their
                // timestamps intact, even when a different field changes.
                let new_imdb_rating = scores::imdb_label(new_imdb_rating);
                let poster_changed =
                    !scores::missing(new_poster_url) && details.poster_url != new_poster_url;
                let plot_changed = !scores::missing(new_plot) && series_plot != new_plot;
                let rating_changed =
                    !new_imdb_rating.is_empty() && series_imdb_rating != new_imdb_rating;
                let name_changed = !scores::missing(new_show_name) && show_name != new_show_name;
                let year_changed =
                    known_year_display(new_year_display) && year_display != new_year_display.trim();
                let changed = name_changed
                    || year_changed
                    || poster_changed
                    || plot_changed
                    || rating_changed;
                if changed {
                    if name_changed {
                        *show_name = new_show_name.to_string();
                    }
                    if year_changed {
                        *year_display = new_year_display.trim().to_string();
                    }
                    if poster_changed {
                        details.poster_url = new_poster_url.to_string();
                    }
                    if plot_changed {
                        *series_plot = new_plot.to_string();
                    }
                    if rating_changed {
                        *series_imdb_rating = new_imdb_rating.to_string();
                        *imdb_rated_unix_secs = 0;
                    }
                }
                changed
            }
        }
    }

    /// What an episode's series is about, when it is known; empty for a movie.
    pub fn series_plot(&self) -> &str {
        match self {
            AxonCatalogRecord::Movie { .. } => "",
            AxonCatalogRecord::TvSeriesEpisode { series_plot, .. } => series_plot,
        }
    }

    /// Keeps what an episode's series is about (a movie has no series). Returns true when it
    /// changed.
    pub fn set_series_plot(&mut self, plot: &str) -> bool {
        match self {
            AxonCatalogRecord::TvSeriesEpisode { series_plot, .. } if series_plot != plot => {
                *series_plot = plot.to_string();
                true
            }
            _ => false,
        }
    }

    /// IMDb's rating of an episode's whole series, when it is known; empty for a movie.
    pub fn series_imdb_rating(&self) -> &str {
        match self {
            AxonCatalogRecord::Movie { .. } => "",
            AxonCatalogRecord::TvSeriesEpisode {
                series_imdb_rating, ..
            } => series_imdb_rating,
        }
    }

    /// Keeps IMDb's rating of an episode's whole series (a movie has no series). Returns true
    /// when it changed.
    pub fn set_series_imdb_rating(&mut self, rating: &str) -> bool {
        match self {
            AxonCatalogRecord::TvSeriesEpisode {
                series_imdb_rating, ..
            } if series_imdb_rating != rating => {
                *series_imdb_rating = rating.to_string();
                true
            }
            _ => false,
        }
    }

    /// The sidebar, episode list and search must agree with the score badge.
    pub fn missing_episode_rating(&self) -> bool {
        self.episode_numbers().is_some()
            && scores::imdb_label(&self.details().imdb_rating).is_empty()
    }

    pub fn parsed_rating(&self) -> f32 {
        imdb_data::tenths_of(self.details().imdb_rating.trim().as_bytes())
            .map_or(0.0, |tenths| f32::from(tenths) / 10.0)
    }

    pub fn start_year_num(&self) -> u32 {
        let raw = match self {
            AxonCatalogRecord::Movie { year, .. } => year.as_str(),
            AxonCatalogRecord::TvSeriesEpisode { year_display, .. } => year_display.as_str(),
        };
        shelf::year_number(raw)
    }
}
