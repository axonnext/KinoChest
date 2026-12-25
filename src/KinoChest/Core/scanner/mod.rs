#[cfg(test)]
mod adaptive_tests;
mod checks;
mod mounts;
mod moves;
mod ratings;
mod survey;
#[cfg(test)]
pub(crate) mod tests;
mod walk;

use crate::Core::{
    imdb_data,
    lookup::{self, Looked, Lookup, NATIVE_BACKFILL_LIMIT, NativeEpisode, OwnRating},
    media_identity,
    models::{self, AxonCatalogRecord, AxonDirectoryCatalog, FileFingerprint},
    omdb::{FileFacts, SeriesInfo, unmatched_record},
    parallel::{self, Pace},
    parser::{
        self, ParsedMediaFilename, VideoExtension, is_ignored_entry_name, is_sample_or_extra,
        parse_video_path, video_extension,
    },
    release_name::series_number,
    resources, scores, shelf,
    signature::read_video_signature,
    tmdb::TmdbToken,
    tvdb::TvdbCredentials,
};
#[cfg(test)]
pub(crate) use checks::check_video_paths;
#[cfg(test)]
use checks::review_case_aliases;
#[cfg(all(test, unix))]
use checks::video_missing;
pub(crate) use checks::{
    accept_reviewed_replacements, check_video_paths_after_scan, confirmed_file_change,
    review_still_valid,
};
use checks::{library_parents_present, ordinary_entry};
use mounts::unmounted_inside;
pub(crate) use mounts::{awaits_drive, unmounted_mount_points};
#[cfg(test)]
use mounts::{not_mounted, unescape_octal};
#[cfg(test)]
use moves::pair_moves;
use moves::{filename_exchanges, identify_moves, moves_from_extras, moves_into_extras};
use ratings::{
    EpisodeIdChecked, EpisodeIdSource, EpisodeToRate, rating_identities, rating_request,
};
pub(crate) use ratings::{OwnRatingFound, episode_identity, episode_to_rate, series_identity};
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, BinaryHeap, HashMap, HashSet};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
#[cfg(all(test, unix))]
use survey::preview_file;
use survey::resolved;
pub(crate) use survey::{LibrarySurvey, shown_key, survey_library};
#[cfg(test)]
use survey::{WalkTrail, shown_folder};
#[cfg(test)]
use walk::unfinished_download;
pub(crate) use walk::videos_under;
use walk::{
    UnreadablePaths, WALK_PROGRESS_EVERY, WalkFile, entry_fingerprint, queued_fingerprint,
    read_scan_batch, unavailable_directory, walk_library,
};
use walkdir::WalkDir;

/// Unmatched files are re-queried at most this often (unless the file itself changes), which
/// keeps repeated scans of a library full of home videos inside OMDb's daily request quota.
pub const UNMATCHED_RETRY_SECS: u64 = 7 * 24 * 60 * 60;

/// Before version 1.1.0 some names were read with less in them: a film's without the year of its
/// folder, an episode's as a film's or with its season in its number. The next scan checks the
/// matches from that time (up to 2 January 2027, UTC).
const NAMES_SINCE: u64 = 1_798_848_000;

/// Progress event emitted to the Slint UI thread during directory scanning.
#[derive(Debug, Clone)]
pub struct ScanProgressEvent {
    pub current: usize,
    /// 0 while the folder tree is still being walked (total not known yet).
    pub total: usize,
    pub filename: String,
    pub from_cache: bool,
    /// Files for which an online lookup has already completed.
    pub fetched_count: usize,
}

/// An independent copy of one catalogue entry made at scan start. The
/// scan never touches the live catalogue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotEntry {
    pub fingerprint: FileFingerprint,
    pub file_path: String,
    pub raw_filename: String,
    pub has_match: bool,
    pub manual: bool,
    pub last_lookup_unix_secs: u64,
    /// TVDb identified the episode but its IMDb data is still to be fetched from OMDb.
    pub omdb_pending: bool,
    /// A TV episode (matched or not), as opposed to a movie.
    pub is_episode: bool,
    /// A pinned episode with an unverified score.
    pub episode_to_rate: Option<EpisodeToRate>,
    // A rated file need not be queried to check another copy's numbering.
    absolute_page: Option<(u64, u64, u32)>,
    pub native_episode: Option<NativeEpisode>,
    /// Matched automatically to something else than its name says now, see
    /// [`contradicts_folder_year`], [`names_an_episode`] and [`holds_its_season`].
    pub misread: bool,
    /// When a scan added the video (see `AxonCatalogRecord::added_unix_secs`).
    pub added_unix_secs: u64,
}

pub type ScanSnapshot = BTreeMap<String, SnapshotEntry>;

#[cfg(test)]
pub fn snapshot_of(catalog: &AxonDirectoryCatalog) -> ScanSnapshot {
    snapshot_with_missing(catalog, &BTreeMap::new())
}

/// A row hidden from browsing still owns its history when the scanner
/// discovers a rename or a move to another folder.
pub(crate) fn snapshot_with_missing(
    catalog: &AxonDirectoryCatalog,
    missing: &BTreeMap<String, AxonCatalogRecord>,
) -> ScanSnapshot {
    // Compute provider identities and rating requests on borrowed records.
    // Preserve input order for the bulk tree builder, including the existing
    // rule that a missing record wins when its key is also visible.
    let mut entries = Vec::with_capacity(catalog.entries.len() + missing.len());
    let root = Path::new(&catalog.library_root);
    parallel::project(
        catalog.entries.iter().chain(missing),
        128,
        |(key, record)| {
            let native_episode = NativeEpisode::from_record(record);
            (
                key.clone(),
                SnapshotEntry {
                    fingerprint: *record.fingerprint(),
                    file_path: record.file_path().to_string(),
                    raw_filename: record.raw_filename().to_string(),
                    has_match: record.has_match(),
                    manual: record.is_manual_match(),
                    last_lookup_unix_secs: record.last_lookup_unix_secs(),
                    omdb_pending: record.is_omdb_pending(),
                    is_episode: matches!(record, AxonCatalogRecord::TvSeriesEpisode { .. }),
                    episode_to_rate: rating_request(record, || native_episode.is_some()),
                    absolute_page: match record.episode_numbers() {
                        Some((None, number))
                            if number > 0 && !imdb_data::uses_provider_order(record) =>
                        {
                            rating_identities(record)
                                .and_then(|(series, id)| Some((series?, id?, number)))
                        }
                        _ => None,
                    },
                    native_episode,
                    misread: contradicts_folder_year(record, root)
                        || names_an_episode(record, root)
                        || holds_its_season(record, root),
                    added_unix_secs: record.added_unix_secs(),
                },
            )
        },
        |item| entries.push(item),
    );
    entries.into_iter().collect()
}

/// Whether a film was matched to one of another year than its folder names, and has no year of its
/// own that could be the reason: `The Thing (2011)/The Thing.mkv` as the film of 1982. A year's
/// difference is usual between a release and its catalogue entry.
fn contradicts_folder_year(record: &AxonCatalogRecord, root: &Path) -> bool {
    let year = record.start_year_num();
    if year == 0
        || record.is_manual_match()
        || !record.has_match()
        || !matches!(record, AxonCatalogRecord::Movie { .. })
    {
        return false;
    }
    let path = Path::new(record.file_path());
    let Some(folder) = path.parent().and_then(Path::file_name) else {
        return false;
    };
    // Nearly every dated folder names the year of its film. Read only the others.
    let folder = folder.to_string_lossy();
    if !folder.bytes().any(|c| c.is_ascii_digit())
        || (year - 1..=year + 1).any(|near| folder.contains(&near.to_string()))
    {
        return false;
    }
    let parsed = parse_video_path(path, Some(root));
    parser::borrows_folder_year(path, &parsed)
        && parsed
            .year
            .is_some_and(|named| shelf::year_number(&named).abs_diff(year) > 1)
}

/// Whether a film's name is an episode's: `Show - 05 - Title.mkv` was the film `Show` once.
fn names_an_episode(record: &AxonCatalogRecord, root: &Path) -> bool {
    let path = Path::new(record.file_path());
    matches!(record, AxonCatalogRecord::Movie { .. })
        && !record.is_manual_match()
        && parser::may_number_an_episode(path)
        && parse_video_path(path, Some(root)).is_episode()
}

/// Whether an episode still has the number of a name that holds its season as well: `205` in the
/// folder of season 2. Asked about once: the season can have that many episodes.
fn holds_its_season(record: &AxonCatalogRecord, root: &Path) -> bool {
    record.last_lookup_unix_secs() < NAMES_SINCE
        && !record.is_manual_match()
        && record
            .episode_numbers()
            .is_some_and(|(season, number)| season.is_some_and(|s| s > 0) && number > 100)
        && parser::split_number_of(Path::new(record.file_path()), Some(root))
            == record.episode_numbers().map(|(_, number)| number)
}

/// Everything a scan needs, all owned and `Send`.
pub struct ScanRequest {
    pub folder: PathBuf,
    pub snapshot: ScanSnapshot,
    /// The OMDb API key (empty when none is set).
    pub api_key: String,
    /// See `AppConfig::omdb_key_added_unix_secs`.
    pub omdb_key_added_unix_secs: u64,
    pub tvdb: TvdbCredentials,
    /// See `AppConfig::tvdb_key_added_unix_secs`.
    pub tvdb_key_added_unix_secs: u64,
    pub tmdb: TmdbToken,
    /// See `AppConfig::tmdb_token_added_unix_secs`.
    pub tmdb_token_added_unix_secs: u64,
    pub ignore_samples: bool,
    pub cancel: Arc<AtomicBool>,
    pub now: u64,
}

/// A file uniquely paired with a missing record by identity or an unambiguous move,
/// with the same file name (or a manual match, or a matched movie whose old or new
/// name ends with its place in its series, see [`series_number`]): the same video, moved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MovedEntry {
    pub from: String,
    pub to: String,
    pub file_path: String,
    pub raw_filename: String,
    pub fingerprint: FileFingerprint,
}

/// Final outcome of a directory scan, merged into the live catalog on the UI thread by
/// [`crate::Core::merge::apply_scan_result`].
#[derive(Debug, Default)]
pub struct ScanResult {
    pub folder: PathBuf,
    /// Timestamp used for this scan's provider lookups, including shared series details.
    pub started_unix_secs: u64,
    /// Keys of every video file found (only meaningful when the walk completed).
    pub seen_keys: BTreeSet<String>,
    /// Canonical targets of links accepted during the walk. Two different videos
    /// can have the same size and modification time.
    pub linked_targets: BTreeMap<String, PathBuf>,
    /// New records, and records re-resolved because their file changed or a retry was due.
    pub resolved: Vec<(String, AxonCatalogRecord)>,
    /// Cached records whose stored path or fingerprint is stale (key, file path, fingerprint).
    pub refreshed: Vec<(String, String, FileFingerprint)>,
    /// Disk fingerprints of replacement files still awaiting identification.
    /// Their catalogue records keep the previous fingerprint so a retry remains due.
    pub deferred_replacements: BTreeMap<String, FileFingerprint>,
    pub moved: Vec<MovedEntry>,
    /// Destination to source for a swap or a sequence of renames that
    /// reuses existing paths. All steps must be applied together.
    pub exchanged: BTreeMap<String, String>,
    /// Hard links can appear during review without changing a file's ID or stamp.
    pub move_link_counts: BTreeMap<String, u64>,
    /// Names held for a rescan because an exchange could not be verified.
    pub deferred_renames: BTreeSet<String>,
    /// New key to old key for uniquely paired renames that need a fresh title lookup.
    pub renamed_from: BTreeMap<String, String>,
    /// Only these filtered records may enter the ordinary rename review.
    pub hidden_sources: BTreeSet<String>,
    /// A different, still ignored file now occupies a hidden source's old name.
    /// Recheck it along with the visible destination before moving the history.
    pub reused_hidden_paths: BTreeMap<String, FileFingerprint>,
    /// Known excluded paths and possible destinations of moves into a filtered folder.
    pub filtered_keys: BTreeSet<String>,
    /// Episode scores checked without changing a pinned match.
    pub ratings: Vec<OwnRatingFound>,
    pub episode_ids: Vec<EpisodeIdChecked>,
    // Keep the provider's two equivalent positions until the merge has
    // checked them against all live and hidden episode links.
    pub(crate) numbering: imdb_data::NumberProofs,
    /// Show name, year display, and poster per series group key (see
    /// `AxonCatalogRecord::series_group_key`), learned from this scan's series lookups.
    pub series_info: BTreeMap<String, SeriesInfo>,
    /// Folders (relative, `/`-separated; empty = the library root) that could not be read.
    /// Entries beneath them are never pruned.
    pub unreadable_dirs: UnreadablePaths,
    /// True when the walk did not finish (cancelled, or the root itself could not be read).
    pub walk_incomplete: bool,
    /// The library folder itself is missing or inaccessible (an unplugged drive, a sleeping
    /// share that did not wake). Nothing was scanned, and nothing may be removed.
    pub folder_missing: bool,
    /// Files skipped because their names are not valid UTF-8 (AXON strings are UTF-8).
    pub skipped_names: usize,
    pub cancelled: bool,
    pub fetched_count: usize,
    pub cached_count: usize,
    /// Files left for a later scan because the services they need were unavailable.
    pub pending_lookups: usize,
    /// Videos TVDb or TMDB identified whose IMDb rating and links OMDb could not give this
    /// time.
    pub imdb_pending: usize,
    /// First OMDb problem met (invalid key, quota, network), already free of the API key.
    pub omdb_problem: Option<String>,
    /// First TVDb problem met, free of the key, the PIN, and the token.
    pub tvdb_problem: Option<String>,
    /// First TMDB problem met, free of the token.
    pub tmdb_problem: Option<String>,
    /// The library is on a FAT32 or exFAT drive (see `media_identity`): the numbers saved for
    /// its videos mean nothing there, and the merge drops them.
    pub without_numbers: bool,
}

impl ScanResult {
    /// An unverified rename, an unreadable entry or one of its descendants.
    pub fn is_protected(&self, key: &str) -> bool {
        self.deferred_renames.contains(key) || self.unreadable_dirs.protects(key)
    }

    fn absent_from_visible_walk(&self, key: &str) -> bool {
        !self.cancelled
            && !self.folder_missing
            && !self.walk_incomplete
            && !self.seen_keys.contains(key)
            && !self.is_protected(key)
    }

    /// Keep filtered records unless the original file has been identified
    /// elsewhere and the file now at the old name is a verified replacement.
    pub fn can_remove(&self, key: &str) -> bool {
        self.absent_from_visible_walk(key)
            && (!self.filtered_keys.contains(key) || self.reused_hidden_paths.contains_key(key))
    }
}

/// A link can have replaced either a single video or a whole folder. Build a
/// case-insensitive index only if Windows actually encounters such a path.
fn catalogue_coverage(snapshot: &ScanSnapshot) -> impl Fn(&str, bool) -> bool + '_ {
    #[cfg(windows)]
    let folded = std::cell::OnceCell::<BTreeMap<String, ()>>::new();
    move |key: &str, include_self: bool| {
        #[cfg(windows)]
        let snapshot = folded.get_or_init(|| {
            snapshot
                .keys()
                .map(|name| (name.to_lowercase(), ()))
                .collect()
        });
        #[cfg(windows)]
        let key = key.to_lowercase();
        #[cfg(windows)]
        let key = key.as_str();
        let prefix = format!("{key}/");
        (include_self && snapshot.contains_key(key))
            || snapshot
                .range(prefix.clone()..)
                .next()
                .is_some_and(|(old, _)| old.starts_with(prefix.as_str()))
    }
}

/// Capture a file's size, timestamp and stable identity, following a file link.
pub fn compute_fingerprint(path: &Path) -> Option<FileFingerprint> {
    observed_fingerprint(path, true)
}

fn metadata_stamp(meta: &fs::Metadata) -> Option<FileFingerprint> {
    if !meta.is_file() {
        return None;
    }
    let stamp = FileFingerprint::from_metadata(meta.len(), meta.modified().ok()?);
    #[cfg(unix)]
    let stamp = {
        use std::os::unix::fs::MetadataExt;
        stamp.with_object(Some([meta.dev(), meta.ino()]))
    };
    Some(stamp)
}

fn observed_fingerprint(path: &Path, follow: bool) -> Option<FileFingerprint> {
    // Keep the identity and stamp together even if a rename occurs during
    // the read. Windows needs a handle for the file number. Query that same
    // handle for metadata. FILE_FLAG_OPEN_REPARSE_POINT checks the link itself.
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        let flags = if follow { 0 } else { 0x0020_0000 };
        if let Ok(file) = fs::OpenOptions::new()
            .access_mode(0)
            .custom_flags(flags)
            .open(path)
        {
            let stamp = metadata_stamp(&file.metadata().ok()?)?;
            return Some(stamp.with_object(media_identity::lasting_key(path, &file)));
        }
    }
    // Unix returns both pieces in one stat. If a Windows drive only supports
    // basic path metadata, retain that stamp without inventing an identity.
    let meta = if follow {
        fs::metadata(path)
    } else {
        fs::symlink_metadata(path)
    }
    .ok()?;
    let stamp = metadata_stamp(&meta)?;
    Some(if media_identity::numbers_last_below(path) {
        stamp
    } else {
        stamp.content_stamp()
    })
}

/// A newly available file number can strengthen a matching stamp. A number
/// that was available and is now missing must never erase the stored identity.
pub(crate) fn cached_file(stored: FileFingerprint, observed: FileFingerprint) -> bool {
    (stored.object.is_none() || stored.object == observed.object)
        && (stored.is_unknown() || stored.content_stamp() == observed.content_stamp())
}

/// A file's key: its path below the library folder, its parts joined with `/` on every platform.
/// The parts are the platform's own, so a `\` inside a Linux or macOS file name stays part of
/// that name instead of becoming a folder separator.
fn relative_key(folder: &Path, path: &Path) -> Option<String> {
    let rel = path.strip_prefix(folder).ok()?;
    let mut key = String::new();
    for component in rel.components() {
        let Component::Normal(name) = component else {
            return None;
        };
        if !key.is_empty() {
            key.push('/');
        }
        key.push_str(name.to_str()?);
    }
    models::valid_library_key(&key).then_some(key)
}

fn file_name_of(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "video".to_string())
}

/// What a scan can ask, for deciding which files already in the catalog to look up again.
#[derive(Debug, Clone, Copy)]
struct Asking {
    now: u64,
    any_key: bool,
    omdb_key: bool,
    /// When the OMDb key was added, while one is set.
    omdb_since: Option<u64>,
    /// When the TVDb key was added, while one is set.
    tvdb_since: Option<u64>,
    /// When the TMDB token was added, while one is set.
    tmdb_since: Option<u64>,
}

/// Look up changed files, unanswered or expired searches, and requests
/// for which a provider has since become available. Respect manual matches.
fn looked_up_again(entry: &SnapshotEntry, unchanged: bool, asking: Asking) -> bool {
    // A credential timestamp ahead of the scan clock cannot establish
    // that the provider was added after the previous search. The retry
    // window and the file's own clock correction still apply below.
    let added_since_lookup =
        |since: u64| entry.last_lookup_unix_secs < since && since <= asking.now;
    let omdb_never_asked = asking.omdb_since.is_some_and(added_since_lookup);
    let tvdb_never_asked = entry.is_episode && asking.tvdb_since.is_some_and(added_since_lookup);
    let tmdb_never_asked = asking.tmdb_since.is_some_and(added_since_lookup);
    // A matched file can still be awaiting its first answer under a new name.
    let retry_due = entry.last_lookup_unix_secs == 0
        || (!entry.has_match
            && (entry.last_lookup_unix_secs > asking.now
                || asking.now.saturating_sub(entry.last_lookup_unix_secs) >= UNMATCHED_RETRY_SECS
                || omdb_never_asked
                || tvdb_never_asked
                || tmdb_never_asked));
    let imdb_due = entry.omdb_pending && asking.omdb_key;
    // When the services know nothing of that name, the match stays and is checked weekly.
    let name_due = entry.misread
        && (entry.last_lookup_unix_secs < NAMES_SINCE
            || entry.last_lookup_unix_secs > asking.now
            || asking.now - entry.last_lookup_unix_secs >= UNMATCHED_RETRY_SECS);
    !entry.manual && asking.any_key && (!unchanged || retry_due || imdb_due || name_due)
}

/// The names of a library's videos, read together with the folders they are in.
struct VideoNames<'a> {
    files: &'a [WalkFile<'a>],
    root: &'a Path,
    /// The season folders looked through so far, and whether each numbers its episodes one by
    /// one past a hundred.
    counted: Mutex<HashMap<String, bool>>,
}

impl<'a> VideoNames<'a> {
    fn new(files: &'a [WalkFile<'a>], root: &'a Path) -> Self {
        Self {
            files,
            root,
            counted: Mutex::default(),
        }
    }

    /// The videos in a folder (its key ends with `/`) and in the folders below it.
    fn below<'f>(&self, folder: &'f str) -> impl Iterator<Item = &'a WalkFile<'a>> + use<'a, 'f> {
        let start = self
            .files
            .partition_point(|other| other.key.as_str() < folder);
        self.files[start..]
            .iter()
            .take_while(move |other| other.key.starts_with(folder))
    }

    /// Two things a name says depend on the files beside it. A number such as 205 in the folder
    /// of season 2 is episode 5, unless the folder numbers more than a hundred episodes one by
    /// one. And the year of a show's folder says nothing about a film beside its episodes:
    /// `Fargo (2014)/Fargo.mkv` is not a film of 2014.
    fn read(&self, file: &WalkFile<'_>) -> ParsedMediaFilename {
        let folder = file.key.rfind('/').map_or("", |end| &file.key[..=end]);
        let mut parsed = parser::parse_beside(&file.path, Some(self.root), || {
            let counted = || self.counted.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(&known) = counted().get(folder) {
                return known;
            }
            let found = self
                .below(folder)
                .filter(|other| !other.key[folder.len()..].contains('/'))
                .any(|other| parser::counts_singly(&other.path, Some(self.root)));
            counted().insert(folder.to_owned(), found);
            found
        });
        if parser::borrows_folder_year(&file.path, &parsed) {
            let title = shelf::search_key(&parsed.title);
            let beside_episodes = self.below(folder).any(|other| {
                let other = parse_video_path(&other.path, Some(self.root));
                other.is_episode() && shelf::search_key(&other.title) == title
            });
            if beside_episodes {
                parsed.year = None;
            }
        }
        parsed
    }
}

/// Refresh the path of a cached record without treating an unidentified replacement
/// as the file previously identified by a provider. Manual matches stay pinned.
fn refresh_cached(
    result: &mut ScanResult,
    key: &str,
    entry: &SnapshotEntry,
    file_path: &str,
    fingerprint: FileFingerprint,
) {
    let changed = !cached_file(entry.fingerprint, fingerprint);
    let saved = if changed && entry.has_match && !entry.manual {
        result
            .deferred_replacements
            .insert(key.to_owned(), fingerprint);
        entry.fingerprint
    } else {
        fingerprint
    };
    if entry.fingerprint != saved || entry.file_path != file_path {
        result
            .refreshed
            .push((key.to_owned(), file_path.to_owned(), saved));
    }
}

/// Scans `req.folder` against the snapshot, looks up new and changed videos via OMDb, and
/// returns the differences. The disk worker handles all catalogue access.
pub fn scan_directory<F>(req: ScanRequest, on_progress: F) -> ScanResult
where
    F: FnMut(ScanProgressEvent),
{
    let lookup = Lookup::new(
        req.api_key.clone(),
        req.tvdb.clone(),
        req.tmdb.clone(),
        Some(req.cancel.clone()),
    );
    scan_with(req, lookup, on_progress)
}

/// [`scan_directory`] with the services to ask.
pub(crate) fn scan_with<F>(mut req: ScanRequest, lookup: Lookup, on_progress: F) -> ScanResult
where
    F: FnMut(ScanProgressEvent),
{
    let without_numbers = drop_numbers(&mut req, &mut HiddenSnapshot::new());
    let mut result = scan_inner(&req, lookup, on_progress);
    result.without_numbers = without_numbers;
    result
}

/// A library on a drive whose file numbers do not last can still have some: earlier versions
/// saved them, and it can have come from another drive. Compared with them, no video would be
/// the one it was. Leave them out, so that size and time decide.
fn drop_numbers(req: &mut ScanRequest, hidden: &mut HiddenSnapshot) -> bool {
    if req.cancel.load(Ordering::Relaxed) || !media_identity::numbers_change(&req.folder) {
        return false;
    }
    let saved = req
        .snapshot
        .values_mut()
        .map(|entry| &mut entry.fingerprint);
    for fingerprint in saved.chain(hidden.values_mut().map(|(fingerprint, _)| fingerprint)) {
        *fingerprint = fingerprint.content_stamp();
    }
    true
}

pub(crate) type HiddenSnapshot = BTreeMap<String, (FileFingerprint, u64)>;

pub(crate) fn hidden_snapshot(hidden: &BTreeMap<String, AxonCatalogRecord>) -> HiddenSnapshot {
    let mut rows = Vec::with_capacity(hidden.len());
    parallel::project(
        hidden.iter(),
        256,
        |(key, row)| (key.clone(), (*row.fingerprint(), row.added_unix_secs())),
        |row| rows.push(row),
    );
    rows.into_iter().collect()
}

/// Hidden extras are not scan targets or candidates for pruning. A new name
/// for a previously catalogued extra can still be a verified rename.
pub(crate) fn scan_with_hidden<F>(
    mut req: ScanRequest,
    mut hidden: HiddenSnapshot,
    verified_root: bool,
    on_progress: F,
) -> ScanResult
where
    F: FnMut(ScanProgressEvent),
{
    if !req.ignore_samples || (hidden.is_empty() && req.snapshot.is_empty()) {
        return scan_directory(req, on_progress);
    }
    let without_numbers = drop_numbers(&mut req, &mut hidden);
    let lookup = Lookup::new(
        req.api_key.clone(),
        req.tvdb.clone(),
        req.tmdb.clone(),
        Some(req.cancel.clone()),
    );
    let workers = scan_readers(&req);
    let mut result = scan_inner_with(&req, lookup, on_progress, workers);
    result.without_numbers = without_numbers;
    moves_into_extras(&req, &hidden, verified_root, &mut result, workers);
    moves_from_extras(&req, &hidden, verified_root, &mut result, workers);
    result.cancelled |= req.cancel.load(Ordering::Relaxed);
    result
}

// Reuse the candidate buffer and stop at the provider quota. Recheck
// files in oldest-first order, preserving the path tie-breaker. A file
// that has changed under us must not take another episode's turn.
fn native_batch<'a, T: Ord>(
    candidates: Vec<Reverse<T>>,
    cancel: &AtomicBool,
    mut verify: impl FnMut(T) -> Option<&'a str>,
) -> HashSet<&'a str> {
    let mut queue = BinaryHeap::from(candidates);
    let mut keys = HashSet::new();
    while keys.len() < NATIVE_BACKFILL_LIMIT && !cancel.load(Ordering::Relaxed) {
        let Some(Reverse(candidate)) = queue.pop() else {
            break;
        };
        if let Some(key) = verify(candidate) {
            keys.insert(key);
        }
    }
    keys
}

fn scan_inner<F>(req: &ScanRequest, lookup: Lookup, on_progress: F) -> ScanResult
where
    F: FnMut(ScanProgressEvent),
{
    scan_inner_with(req, lookup, on_progress, scan_readers(req))
}

fn scan_readers(req: &ScanRequest) -> usize {
    if req.cancel.load(Ordering::Relaxed) {
        1
    } else {
        resources::io_limit(&req.folder)
    }
}

/// An exact observation already has storage in the immutable snapshot.
/// Keep changed stamps and failed reads separate. If a directory walk
/// repeats a name, its last observation still wins, including a recovery.
fn note_survivor<'a>(
    changes: &mut HashMap<&'a str, Option<FileFingerprint>>,
    key: &'a str,
    saved: FileFingerprint,
    observed: Option<FileFingerprint>,
) {
    if observed != Some(saved) {
        changes.insert(key, observed);
    } else if !changes.is_empty() {
        changes.remove(key);
    }
}

/// Keep CPU work independent of the drive's reader limit. The next window
/// starts only after delivery has consumed the previous one. A clean rescan
/// can fetch its saved observations inline without allocating any buffers.
fn prepare_names<'a, T: Sync, U: Send + 'a>(
    mut rows: &'a [T],
    batch: bool,
    cancel: &'a AtomicBool,
    prepare: impl Fn(&T) -> U + Sync + 'a,
) -> impl Iterator<Item = U> + 'a {
    let mut buffered = Vec::new().into_iter();
    std::iter::from_fn(move || {
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        if let Some(value) = buffered.next() {
            return value;
        }
        let value = if !batch || rows.len() < 64 || resources::local_limit() == 1 {
            let (row, rest) = rows.split_first()?;
            rows = rest;
            prepare(row)
        } else {
            let (window, rest) = rows.split_at(rows.len().min(128));
            rows = rest;
            buffered = parallel::map_limit(window, window.len() / 32, |file| {
                (!cancel.load(Ordering::Relaxed)).then(|| prepare(file))
            })
            .into_iter();
            buffered.next()??
        };
        (!cancel.load(Ordering::Relaxed)).then_some(value)
    })
    .fuse()
}

fn scan_inner_with<F>(
    req: &ScanRequest,
    mut lookup: Lookup,
    mut on_progress: F,
    workers: usize,
) -> ScanResult
where
    F: FnMut(ScanProgressEvent),
{
    let mut result = ScanResult {
        folder: req.folder.clone(),
        started_unix_secs: req.now,
        ..ScanResult::default()
    };
    if req.cancel.load(Ordering::Relaxed) {
        result.cancelled = true;
        result.walk_incomplete = true;
        return result;
    }

    // Checked here, on the scan thread: even this one call can take seconds when the folder is
    // on a network share that has to wake up.
    if !req.folder.is_dir() {
        result.folder_missing = true;
        result.walk_incomplete = true;
        return result;
    }
    // A folder whose drive is not mounted, at it or at a folder it lies in, is as good as
    // missing: the empty folder left would make the drive's videos all look gone.
    let unmounted = unmounted_mount_points();
    if awaits_drive(&req.folder, &unmounted) {
        result.folder_missing = true;
        result.walk_incomplete = true;
        return result;
    }

    let unmounted = unmounted_inside(&req.folder, &unmounted);
    let mut files = walk_library(req, &unmounted, workers, &mut result, &mut on_progress);
    if result.cancelled {
        return result;
    }
    result.seen_keys = files.iter().map(|file| file.key.clone()).collect();

    // Entries whose files disappeared (outside unreadable folders) are prune candidates; index
    // them by fingerprint so a moved file can be recognised instead of looked up again.
    let mut missing_by_fingerprint: HashMap<FileFingerprint, Vec<&String>> = HashMap::new();
    let mut uncertain_volumes = HashMap::new();
    let mut unavailable_ids = HashSet::new();
    let mut unidentified = HashSet::new();
    let mut known_stamps = HashSet::new();
    // Both lists use exactly the same ordering. Pair them in one pass so
    // retained paths need no further tree searches during preparation and
    // delivery. Pair even entries with an unknown time, but never infer a
    // move from size alone.
    let mut pending = files.iter_mut().peekable();
    for (key, entry) in &req.snapshot {
        if req.cancel.load(Ordering::Relaxed) {
            result.cancelled = true;
            return result;
        }
        while pending.next_if(|file| file.key < *key).is_some() {}
        let mut present = false;
        while let Some(file) = pending.next_if(|file| file.key == *key) {
            file.saved = Some(entry);
            present = true;
        }
        if present
            || entry.fingerprint.modified_unix_secs == 0
            || result.filtered_keys.contains(key)
        {
            continue;
        }
        if result.can_remove(key) {
            let stamp = entry.fingerprint.content_stamp();
            missing_by_fingerprint.entry(stamp).or_default().push(key);
            if entry.fingerprint.object.is_some() {
                known_stamps.insert(stamp);
            }
        } else {
            let stamp = entry.fingerprint.content_stamp();
            let volume = entry.fingerprint.object.map(|id| id[0]);
            let common = uncertain_volumes.entry(stamp).or_insert(volume);
            if *common != volume {
                *common = None;
            }
            if let Some(id) = entry.fingerprint.object {
                unavailable_ids.insert(id);
            } else {
                unidentified.insert(stamp);
            }
        }
    }
    // A move requires a one-to-one match on both sides. Count destinations up
    // front, then check that the same files are still there when processing them.
    let mut new_fingerprints = HashMap::new();
    let mut destinations: HashMap<FileFingerprint, Vec<&String>> = HashMap::new();
    let check_exchanges = req
        .snapshot
        .values()
        .filter(|entry| entry.fingerprint.object.is_some())
        .nth(1)
        .is_some();
    // Take independent observations in sorted, bounded windows. Keep a
    // single owner of the move graph. No worker can decide that an absent
    // path should lose its history, or run a provider callback.
    let mut survivors = HashSet::new();
    let mut survivor_fingerprints = HashMap::new();
    // Check identity as each observation arrives. On a clean rescan we
    // need neither the exchange graph nor a second pass over the catalogue.
    let mut stable_paths = !result.walk_incomplete && result.unreadable_dirs.is_empty();
    let checked_survivors = check_exchanges || !missing_by_fingerprint.is_empty();
    if checked_survivors {
        let observe = |file: &WalkFile<'_>| {
            queued_fingerprint(
                &req.folder,
                &file.path,
                result.linked_targets.get(&file.key),
            )
        };
        {
            let prepared = parallel::ordered(&files, workers, &req.cancel, &observe);
            for (i, (file, fp)) in files.iter().zip(prepared).enumerate() {
                let key = &file.key;
                if let Some(entry) = file.saved {
                    stable_paths &= fp
                        .and_then(|v| v.object)
                        .is_some_and(|id| entry.fingerprint.object == Some(id));
                    if !missing_by_fingerprint.is_empty() {
                        survivors.extend(entry.fingerprint.object);
                        survivors.extend(fp.and_then(|current| current.object));
                    }
                    note_survivor(&mut survivor_fingerprints, key, entry.fingerprint, fp);
                } else {
                    if let Some(stamp) = fp.map(FileFingerprint::content_stamp)
                        && missing_by_fingerprint.contains_key(&stamp)
                    {
                        destinations.entry(stamp).or_default().push(key);
                    }
                    new_fingerprints.insert(key.as_str(), fp);
                }
                if (i + 1) % WALK_PROGRESS_EVERY == 0 {
                    on_progress(ScanProgressEvent {
                        current: files.len(),
                        total: 0,
                        filename: file_name_of(&file.path),
                        from_cache: true,
                        fetched_count: 0,
                    });
                }
            }
        }
        if req.cancel.load(Ordering::Relaxed) {
            result.cancelled = true;
            return result;
        }
    }
    let (exchanges, mut blocked) = if stable_paths {
        Default::default()
    } else {
        // A possible exchange needs the complete set of observations for
        // alias detection. Only restore exact matches after the entire
        // observation pass finished. A failed read is an explicit None.
        if checked_survivors {
            for file in &files {
                if req.cancel.load(Ordering::Relaxed) {
                    result.cancelled = true;
                    return result;
                }
                if let Some(entry) = file.saved {
                    survivor_fingerprints
                        .entry(file.key.as_str())
                        .or_insert(Some(entry.fingerprint));
                }
            }
        }
        filename_exchanges(
            &req.snapshot,
            &survivor_fingerprints,
            &new_fingerprints,
            &result,
        )
    };
    result.exchanged.extend(
        exchanges
            .iter()
            .map(|(&to, from)| (to.to_owned(), (*from).clone())),
    );
    if !survivors.is_empty() || !blocked.is_empty() {
        for candidates in destinations.values_mut() {
            candidates.retain(|key| {
                !blocked.contains(key.as_str())
                    && new_fingerprints[key.as_str()]
                        .and_then(|fp| fp.object)
                        .is_none_or(|id| !survivors.contains(&id))
            });
        }
    }
    let move_sources = identify_moves(
        &missing_by_fingerprint,
        destinations,
        &req.snapshot,
        &new_fingerprints,
        survivors,
    );
    // A remount can change every file number. Compare a reused path's
    // current stamp with the missing video, regardless of the previous
    // occupant's size. On the same volume we already ruled out a move
    // to a survivor with a different file number.
    if !move_sources.is_empty() {
        let mut competing = HashMap::<FileFingerprint, (Option<u64>, Vec<&str>)>::new();
        for (&key, &current) in &survivor_fingerprints {
            if exchanges.contains_key(key) {
                continue;
            }
            let old = req.snapshot[key].fingerprint;
            if let Some(now) = current
                && old != now
                && (old.object.is_none() || old.object != now.object)
                && missing_by_fingerprint.contains_key(&now.content_stamp())
            {
                let volume = now.object.map(|id| id[0]);
                let (common, names) = competing
                    .entry(now.content_stamp())
                    .or_insert_with(|| (volume, Vec::new()));
                if *common != volume {
                    *common = None;
                }
                names.push(key);
            }
        }
        for (&to, &from) in &move_sources {
            let old = req.snapshot[from].fingerprint;
            if let Some((volume, names)) = competing.get_mut(&old.content_stamp())
                && (volume.is_none() || *volume != old.object.map(|id| id[0]))
                && !(old.object.is_some() && new_fingerprints[to] == Some(old))
            {
                blocked.insert(from.as_str());
                blocked.insert(to);
                // Multiple inferred moves may share one stamp. Visit its paths once.
                blocked.extend(names.drain(..));
            }
        }
    }
    result
        .deferred_renames
        .extend(blocked.iter().map(|key| (*key).to_owned()));
    let has_key = lookup.has_any_key();
    let asking = Asking {
        now: req.now,
        any_key: has_key,
        omdb_key: lookup.has_omdb_key(),
        omdb_since: lookup
            .has_omdb_key()
            .then_some(req.omdb_key_added_unix_secs),
        tvdb_since: req.tvdb.is_set().then_some(req.tvdb_key_added_unix_secs),
        tmdb_since: req.tmdb.is_set().then_some(req.tmdb_token_added_unix_secs),
    };
    let total = files.len();

    // A changed season or series folder can change the lookup even when the
    // filename stays the same. An explicit choice always travels with the file.
    let movie_service = lookup.movie_usable();
    let keep_reading = |from: &str, old: &SnapshotEntry, path: &Path| {
        // A folder move must not postpone a first lookup or a retry due
        // on this scan. A TVDb key alone cannot identify a movie.
        if !old.has_match && (old.is_episode || movie_service) && looked_up_again(old, true, asking)
        {
            return false;
        }
        old.manual
            || (old.raw_filename == file_name_of(path)
                && parse_video_path(&models::library_path(&req.folder, from), Some(&req.folder))
                    == parse_video_path(path, Some(&req.folder)))
    };

    // An alias can appear while an earlier video is being checked without
    // changing the file number or stamp. Capture the link counts for every
    // move before provider work. Only candidate moves enter these batches.
    let move_stamp = |key: &str| {
        survivor_fingerprints
            .get(key)
            .or_else(|| new_fingerprints.get(key))
            .copied()
            .flatten()
            .filter(|fp| fp.object.is_some())
    };
    let mut destinations = exchanges
        .keys()
        .chain(move_sources.keys())
        .copied()
        .peekable();
    let mut pace = Pace::for_batches(workers);
    let mut batch = Vec::new();
    while destinations.peek().is_some() {
        for key in destinations.by_ref().take(WALK_PROGRESS_EVERY) {
            if req.cancel.load(Ordering::Relaxed) {
                result.cancelled = true;
                return result;
            }
            if !blocked.contains(key)
                && let Some(fp) = move_stamp(key)
            {
                batch.push((key, fp));
            }
        }
        let Some(counts) = read_scan_batch(&batch, &mut pace, &req.cancel, |&(key, fp)| {
            let path = models::library_path(&req.folder, key);
            if queued_fingerprint(&req.folder, &path, result.linked_targets.get(key)) != Some(fp) {
                return None;
            }
            media_identity::video_links(&path, fp.object)
        }) else {
            result.cancelled = true;
            return result;
        };
        for ((key, _), count) in batch.drain(..).zip(counts) {
            if let Some(count) = count {
                result.move_link_counts.insert(key.to_owned(), count);
            } else {
                result.walk_incomplete = true;
            }
        }
    }

    // Give a never-checked episode a turn before retrying an old negative. A
    // weekly scan of a large library must not spend every batch on its first files.
    let mut native_candidates = Vec::new();
    let mut needs_preparation = false;
    for file in &files {
        let (key, path) = (&file.key, &file.path);
        if req.cancel.load(Ordering::Relaxed) {
            result.cancelled = true;
            return result;
        }
        if blocked.contains(key.as_str()) {
            continue;
        }
        // Include verified moves in the same bounded batch. When names are
        // exchanged, the old occupant of the destination is a different file.
        let source = exchanges
            .get(key.as_str())
            .or_else(|| move_sources.get(key.as_str()))
            .copied();
        if source.is_some()
            && move_stamp(key).is_some()
            && !result.move_link_counts.contains_key(key)
        {
            continue;
        }
        let Some(entry) = source.map_or(file.saved, |from| req.snapshot.get(from)) else {
            needs_preparation = true;
            continue;
        };
        // Fully retained rescans already read their stamps during the move
        // pass. Avoid another set of helpers just to retrieve cached values.
        needs_preparation |= source.is_some()
            || (!entry.manual && (!entry.has_match || looked_up_again(entry, true, asking)));
        if let Some(episode) = &entry.native_episode
            && episode.due(req.now)
            && lookup.native_episode_usable(episode)
            && match source {
                Some(from) => !blocked.contains(from.as_str()) && keep_reading(from, entry, path),
                None => !looked_up_again(entry, true, asking),
            }
        {
            native_candidates.push(Reverse((episode.last_checked(), key, path, source)));
        }
    }
    let native_keys = native_batch(native_candidates, &req.cancel, |(_, key, path, source)| {
        let old = req.snapshot[source.unwrap_or(key)].fingerprint;
        let fp = entry_fingerprint(&req.folder, path, result.linked_targets.get(key))?;
        let same = match source {
            Some(_) => old.can_move_to(fp),
            None => cached_file(old, fp),
        };
        same.then_some(key.as_str())
    });

    // Wait for other files before deciding which season listings are missing.
    let mut pending_scores = Vec::new();
    let mut absolute_pages = HashMap::new();
    // First imports have no move pass. Read their identities here. Reuse
    // survivor observations on rescans and skip parsing a retained match.
    // Potential move destinations are always read again at their own turn,
    // even if the worker already knows the filename and the earlier stamp.
    let targets = std::mem::take(&mut result.linked_targets);
    let names = VideoNames::new(&files, &req.folder);
    let prepare = |file: &WalkFile<'_>| {
        let (key, saved) = (&file.key, file.saved);
        let observed = if let Some(entry) = saved {
            checked_survivors.then(|| {
                survivor_fingerprints
                    .get(key.as_str())
                    .copied()
                    .unwrap_or(Some(entry.fingerprint))
            })
        } else {
            new_fingerprints.get(key.as_str()).copied()
        };
        let parse = saved.is_none_or(|entry| {
            (!entry.has_match && !entry.manual)
                || looked_up_again(
                    entry,
                    observed
                        .flatten()
                        .is_some_and(|fp| cached_file(entry.fingerprint, fp)),
                    asking,
                )
        });
        (observed, parse.then(|| names.read(file)))
    };
    {
        // After a complete move pass every file already has an observation,
        // including failed reads. Otherwise time only runs of new files.
        // Retained paths without a stamp must be observed at delivery, since
        // an earlier progress callback can replace them.
        let read = |file: &WalkFile<'_>| {
            queued_fingerprint(&req.folder, &file.path, targets.get(&file.key))
        };
        // Bound the search for a run boundary even on a first scan with
        // millions of new files. Gaps never contribute to the drive timing.
        let runs = files
            .chunks(parallel::ROW_BATCH)
            .flat_map(|chunk| chunk.split(|file| file.saved.is_some()));
        let mut first_reads = parallel::ordered_runs(runs, workers, &req.cancel, &read);
        let prepared = prepare_names(&files, needs_preparation, &req.cancel, prepare);
        for (idx, (file, (observed, parsed_name))) in files.iter().zip(prepared).enumerate() {
            let (key, path) = (&file.key, &file.path);
            if req.cancel.load(Ordering::Relaxed) {
                result.cancelled = true;
                break;
            }
            let observed = if !checked_survivors && file.saved.is_none() {
                let Some(stamp) = first_reads.next() else {
                    result.cancelled = true;
                    break;
                };
                Some(stamp)
            } else {
                observed
            };
            let filename = file_name_of(path);
            let linked_target = targets.get(key);
            let fingerprint = if !missing_by_fingerprint.is_empty()
                && new_fingerprints.contains_key(key.as_str())
            {
                entry_fingerprint(&req.folder, path, linked_target)
            } else {
                observed.unwrap_or_else(|| entry_fingerprint(&req.folder, path, linked_target))
            };
            if file.classified.is_some() && file.classified != fingerprint {
                // A .ts or .dat path could now point to a non-video file.
                // Defer it rather than caching the old signature for new bytes.
                result.walk_incomplete = true;
                continue;
            }
            let file_path = path.display().to_string();
            if blocked.contains(key.as_str()) {
                continue;
            }
            let exchange = exchanges.get(key.as_str()).copied();
            let existing = file.saved.filter(|_| exchange.is_none());
            if !missing_by_fingerprint.is_empty()
                && new_fingerprints
                    .get(key.as_str())
                    .is_some_and(|old| *old != fingerprint)
            {
                // The set of potential destinations has changed. Its previously
                // unique pairings cannot justify removing any source this pass.
                result.walk_incomplete = true;
                continue;
            }
            let Some(fp) = fingerprint else {
                // Never overwrite a known identity with an all-zero fingerprint
                // just because the file disappeared or became inaccessible.
                result.unreadable_dirs.push(key.clone());
                if existing.is_none() && !missing_by_fingerprint.is_empty() {
                    result.walk_incomplete = true;
                }
                continue;
            };
            let stamp = fp.content_stamp();
            let source = exchange.or_else(|| move_sources.get(key.as_str()).copied());
            if source.is_some() && fp.object.is_some() && !result.move_link_counts.contains_key(key)
            {
                result.walk_incomplete = true;
                continue;
            }
            if source.is_some_and(|from| blocked.contains(from.as_str())) {
                // Keep ambiguous groups intact for pairing, but never apply
                // a stamp-only inference from a deferred source.
                result.deferred_renames.insert(key.to_owned());
                continue;
            }
            if fp.object.is_none()
                && (existing.is_some_and(|entry| entry.fingerprint.object.is_some())
                    || (existing.is_none() && known_stamps.contains(&stamp)))
            {
                // When the filesystem temporarily withholds the file number, a
                // weaker stamp cannot authorise a refresh or remove a move source,
                // even if several missing files share the stamp.
                result.unreadable_dirs.push(key.clone());
                if existing.is_none() {
                    result.walk_incomplete = true;
                }
                continue;
            }
            // An unavailable record with the same timestamp but a different
            // known ID cannot own a uniquely identified same-volume move.
            let exact_move = source.is_some_and(|from| req.snapshot[from].fingerprint == fp)
                && fp.object.is_some_and(|id| !unavailable_ids.contains(&id))
                && !unidentified.contains(&stamp);
            // A distinct file number rules out a rename from an inaccessible
            // path on the same volume, even when a batch shares one timestamp.
            let possible_move = uncertain_volumes.get(&stamp).is_some_and(|&volume| {
                volume.is_none()
                    || fp
                        .object
                        .is_none_or(|id| Some(id[0]) != volume || unavailable_ids.contains(&id))
            });
            if existing.is_none() && exchange.is_none() && possible_move && !exact_move {
                // Admitting a possible move as a brand new file would prevent the
                // next complete scan from ever transferring the original edits.
                if missing_by_fingerprint.contains_key(&stamp) {
                    result.walk_incomplete = true;
                }
                continue;
            }
            // When the video was added, for a file renamed: the record it was renamed from.
            let mut renamed_added = None;
            let mut pending_move = None;

            let needs_lookup = match existing {
                Some(entry) => {
                    let unchanged = cached_file(entry.fingerprint, fp);
                    looked_up_again(entry, unchanged, asking)
                }
                None => {
                    // A copy between volumes can have a new file number. On the
                    // same volume a conflicting ID rules out the proposed rename.
                    let moved_from =
                        source.filter(|from| req.snapshot[*from].fingerprint.can_move_to(fp));
                    match moved_from {
                        Some(from) => {
                            let old = &req.snapshot[from];
                            // A movie renamed to number it in its series, or back (`StarWars.4.mkv`),
                            // is the movie it was: its name orders it, it does not name it.
                            // A corrected episode name can also end in a number.
                            // The episode marker takes precedence over film order.
                            let numbered = !old.is_episode
                                && old.has_match
                                && (series_number(&filename).is_some()
                                    || series_number(&old.raw_filename).is_some())
                                && !parse_video_path(path, Some(&req.folder)).is_episode();
                            if numbered || keep_reading(from, old, path) {
                                pending_move = Some(MovedEntry {
                                    from: from.clone(),
                                    to: key.clone(),
                                    file_path: file_path.clone(),
                                    raw_filename: filename.clone(),
                                    fingerprint: fp,
                                });
                                false
                            } else {
                                // Recheck a changed name or a due lookup, keeping
                                // the source's watched flag and date added.
                                result.renamed_from.insert(key.clone(), from.clone());
                                renamed_added = Some(old.added_unix_secs);
                                true
                            }
                        }
                        None => true,
                    }
                }
            };
            // When the video was added to the catalog: as its record says, or the record of the file
            // it was renamed from; now, for a video new to it.
            let added = existing
                .map(|entry| entry.added_unix_secs)
                .or(renamed_added)
                .unwrap_or(req.now);

            // All enrichment belongs to the retained source record. The merge
            // validates its identity again at the destination key.
            let retained = if needs_lookup {
                None
            } else if let Some(moved) = &pending_move {
                Some(&req.snapshot[&moved.from])
            } else {
                existing.filter(|entry| cached_file(entry.fingerprint, fp))
            };
            // Pinning a match preserves its provider identity. It can still acquire its
            // episode IMDb ID directly from that provider without a title search.
            let native_episode = retained
                .filter(|_| native_keys.contains(key.as_str()))
                .and_then(|entry| entry.native_episode.as_ref())
                .filter(|episode| episode.due(req.now) && lookup.native_episode_usable(episode));
            let to_rate = retained
                .and_then(|entry| entry.episode_to_rate.as_ref())
                .filter(|asked| {
                    lookup.omdb_usable()
                        && (pending_move.is_none()
                            || asked.expected_id.is_some()
                            || native_episode.is_some())
                });

            // Filename-only refreshes and offline lookups share the same parse.
            let memo = std::cell::OnceCell::new();
            if let Some(value) = parsed_name {
                let _ = memo.set(value);
            }
            let read_name = || memo.get_or_init(|| names.read(file));
            let parsed = needs_lookup.then(read_name);
            let may_ask = to_rate.is_some()
                || native_episode.is_some()
                || parsed.as_ref().is_some_and(|p| {
                    if p.is_episode() {
                        lookup.any_usable()
                    } else {
                        lookup.movie_usable()
                    }
                });
            // A fully cached match that needs no write does not require a
            // second pass. Recheck every prospective update, including local
            // filename-only records and moves with no provider requests.
            let updating = may_ask
                || needs_lookup
                || linked_target.is_some()
                || existing.is_none_or(|entry| {
                    (!entry.has_match && !entry.manual)
                        || entry.fingerprint != fp
                        || entry.file_path != file_path
                });
            if updating && !media_identity::plain_parent(&req.folder, path) {
                result.walk_incomplete = true;
                result.renamed_from.remove(key);
                continue;
            }
            on_progress(ScanProgressEvent {
                current: idx + 1,
                total,
                filename: filename.clone(),
                from_cache: !may_ask,
                fetched_count: result.fetched_count,
            });

            if may_ask && req.cancel.load(Ordering::Relaxed) {
                result.cancelled = true;
                result.renamed_from.remove(key);
                break;
            }

            // A record made from the file's name alone (never matched, not chosen by hand) is read
            // from the name again whenever it is not looked up, so a name the parser now reads
            // better is corrected without a key; the merge changes it only when the reading did.
            // A file at the same path may be a replacement. For a confirmed
            // move, the source already passed can_move_to, which also handles
            // a new file number after crossing volumes.
            let previous_lookup = |entry: &SnapshotEntry| {
                if cached_file(entry.fingerprint, fp) {
                    entry.last_lookup_unix_secs
                } else {
                    0
                }
            };
            let reread = |last: u64, filename: String, file_path: String| {
                let parsed = read_name();
                let facts = FileFacts {
                    raw_filename: filename,
                    file_path,
                    fingerprint: fp,
                };
                unmatched_record(parsed, facts, last)
            };

            let mut native_result = None;
            if let Some(asked) = native_episode {
                match lookup.native_episode_id(asked) {
                    Ok(Some(imdb_id)) => {
                        native_result = Some(EpisodeIdChecked {
                            key: key.clone(),
                            fingerprint: fp,
                            asked: EpisodeIdSource::Native(asked.clone()),
                            imdb_id,
                            checked: req.now,
                        });
                    }
                    Ok(None) => {}
                    Err(_) => {
                        result.cancelled = true;
                        break;
                    }
                }
            }

            let mut rating_result = None;
            let mut numbered_id = None;
            // A move without an IMDb ID is never an invitation to guess by
            // number. The native provider must have supplied the actual ID.
            if let Some(asked) = to_rate
                && (pending_move.is_none()
                    || asked.expected_id.is_some()
                    || native_result
                        .as_ref()
                        .is_some_and(|found| found.imdb_id.is_some()))
            {
                // This same scan may just have obtained an IMDb episode ID.
                let expected_id = asked.expected_id.as_deref().or_else(|| {
                    native_result
                        .as_ref()
                        .and_then(|found| found.imdb_id.as_deref())
                });
                let answer = lookup.episode_rating_for(
                    &asked.series_imdb_id,
                    asked.season,
                    asked.episode,
                    asked.expected_title.as_deref(),
                    expected_id,
                );
                let mut queried_id = expected_id.map(str::to_owned);
                let score = match answer {
                    OwnRating::Identified(id, rating)
                        if asked.expected_title.as_deref().is_some_and(|title| {
                            let stem = lookup::episode_stem(title);
                            !scores::missing(stem) && stem.chars().any(char::is_alphabetic)
                        }) =>
                    {
                        // The verified link is useful even when the season list
                        // has no score, or the file has no native episode ID.
                        native_result = Some(EpisodeIdChecked {
                            key: key.clone(),
                            fingerprint: fp,
                            asked: EpisodeIdSource::Title(asked.clone()),
                            imdb_id: Some(id.clone()),
                            checked: req.now,
                        });
                        queried_id = Some(id);
                        Some(rating)
                    }
                    OwnRating::Numbered(id, rating) => {
                        // This ID can verify a season row, but must never become
                        // a saved link or a claimed direct lookup by page ID.
                        numbered_id = Some(id);
                        Some(rating)
                    }
                    OwnRating::Found(rating) => Some(rating),
                    OwnRating::Cancelled => {
                        result.cancelled = true;
                        break;
                    }
                    OwnRating::Identified(_, _) | OwnRating::Later => None,
                };
                if let Some(rating) = score
                    && (!rating.is_empty()
                        || queried_id.is_some()
                        || numbered_id.is_some()
                        || !scores::imdb_label(&asked.previous_rating).is_empty())
                {
                    rating_result = Some(OwnRatingFound {
                        key: key.clone(),
                        fingerprint: fp,
                        asked: asked.clone(),
                        queried_id,
                        numbered_id,
                        rating,
                        looked_up_at: req.now,
                    });
                }
            }

            let changed = || {
                updating
                    && (!media_identity::plain_parent(&req.folder, path)
                        || entry_fingerprint(&req.folder, path, linked_target) != Some(fp)
                        || result.move_link_counts.get(key).is_some_and(|&links| {
                            media_identity::video_links(path, fp.object) != Some(links)
                        })
                        || (file.classified.is_some()
                            && linked_target.is_none()
                            && !matches!(read_video_signature(path), Ok(true))))
            };
            if !needs_lookup {
                if changed() {
                    result.walk_incomplete = true;
                    continue;
                }
                if let Some((series, id, number)) = retained.and_then(|e| e.absolute_page) {
                    // Do not choose between two conflicting saved numbers.
                    let prior = absolute_pages.entry((series, id)).or_insert(Some(number));
                    if *prior != Some(number) {
                        *prior = None;
                    }
                }
                if let Some(moved) = pending_move {
                    let old = &req.snapshot[&moved.from];
                    if old.is_episode && !old.has_match && !old.manual {
                        // Both paths can parse identically today even if the saved
                        // record predates folder-year recognition. Refresh the
                        // local details on this move without repeating a recent
                        // online search. Merge still rechecks the source and
                        // carries the viewer's choices to the verified file.
                        let fresh = reread(
                            old.last_lookup_unix_secs,
                            moved.raw_filename,
                            moved.file_path,
                        );
                        result.renamed_from.insert(moved.to, moved.from);
                        resolved(&mut result, key, fresh, old.added_unix_secs);
                    } else {
                        result.moved.push(moved);
                    }
                }
                // A title match can carry a season score before another copy
                // supplies the episode's own page. Settle both orders together.
                if let Some(found) = rating_result.take_if(|r| {
                    (r.rating.is_empty() && (r.queried_id.is_some() || r.numbered_id.is_some()))
                        || native_result
                            .as_ref()
                            .is_some_and(EpisodeIdChecked::by_title)
                }) {
                    pending_scores.push((
                        found,
                        native_result.as_ref().map(EpisodeIdChecked::by_title),
                    ));
                }
                if native_result.is_some() || rating_result.is_some() {
                    result.fetched_count += 1;
                    result.episode_ids.extend(native_result);
                    result.ratings.extend(rating_result);
                } else {
                    result.cached_count += 1;
                }
                if let Some(entry) = existing {
                    if entry.has_match || entry.manual {
                        refresh_cached(&mut result, key, entry, &file_path, fp);
                    } else {
                        resolved(
                            &mut result,
                            key,
                            reread(previous_lookup(entry), filename, file_path),
                            added,
                        );
                    }
                }
                continue;
            }

            let Some(parsed) = parsed else {
                continue;
            };
            let facts = FileFacts {
                raw_filename: filename.clone(),
                file_path: file_path.clone(),
                fingerprint: fp,
            };

            let answer = lookup.resolve(parsed, facts.clone(), req.now);
            if !matches!(&answer, Looked::Cancelled) && changed() {
                // A provider can take much longer than the initial directory walk.
                // Preserve the original record until a new scan sees a stable file.
                result.walk_incomplete = true;
                result.renamed_from.remove(key);
                continue;
            }
            match answer {
                Looked::Found(record, info) => {
                    result.fetched_count += 1;
                    // A provider can answer successfully without recognising a
                    // changed file. Clearing an earlier match still needs the
                    // replacement review, just as when that provider was offline.
                    if !record.has_match()
                        && let Some(entry) = existing
                        && entry.has_match
                        && !cached_file(entry.fingerprint, fp)
                    {
                        refresh_cached(&mut result, key, entry, &file_path, fp);
                        continue;
                    }
                    result.imdb_pending += usize::from(record.is_omdb_pending());
                    if let Some((group, series_info)) = info {
                        result.series_info.insert(group, series_info);
                    }
                    resolved(&mut result, key, *record, added);
                }
                Looked::Cancelled => {
                    result.cancelled = true;
                    break;
                }
                Looked::Later => {
                    // No key for this kind of file, or the services it needs failed earlier in this
                    // scan: new files get a filename-only record (retried next scan); existing
                    // records keep what was learned about them, and a filename-only one is read
                    // from the name again (see `reread`).
                    let configured_for_kind = if parsed.is_episode() {
                        has_key
                    } else {
                        asking.omdb_key || req.tmdb.is_set()
                    };
                    result.pending_lookups += usize::from(configured_for_kind);
                    match existing {
                        Some(entry) => {
                            result.cached_count += 1;
                            if !entry.has_match && !entry.manual {
                                resolved(
                                    &mut result,
                                    key,
                                    reread(previous_lookup(entry), filename, file_path),
                                    added,
                                );
                            } else {
                                refresh_cached(&mut result, key, entry, &file_path, fp);
                            }
                        }
                        None => {
                            resolved(&mut result, key, unmatched_record(parsed, facts, 0), added)
                        }
                    }
                }
            }
        }
    }
    result.linked_targets = targets;
    // Cancel prevents further requests. Reconcile completed replies, including
    // the pending score paired with an episode ID already in this result.
    result.cancelled |= req.cancel.load(Ordering::Relaxed);

    // A rescan may have only one unrated episode left, so a later file
    // cannot be relied upon to trigger a season lookup. Page lookups must
    // follow the provider's numbering. A title match already used its list.
    let mut seasons = BTreeSet::new();
    // Reconcile only this scan's replies. In particular, never copy a
    // rating from an existing catalogue entry or use file order as proof.
    for found in result
        .ratings
        .iter_mut()
        .chain(pending_scores.iter_mut().map(|(r, _)| r))
    {
        let asked = &found.asked;
        if let (Some(id), Some(season)) = (found.numbered_id.as_deref(), asked.season)
            && let Some(score) =
                lookup.cached_page_score_at(&asked.series_imdb_id, season, asked.episode, id)
        {
            found.rating = score;
        }
    }
    for (found, by_title) in &pending_scores {
        if !found.rating.is_empty() {
            continue;
        }
        let asked = &found.asked;
        let series = &asked.series_imdb_id;
        if series.is_empty() {
            continue;
        }
        let season = if found.numbered_id.is_some() {
            asked.season
        } else if *by_title != Some(true) {
            found
                .queried_id
                .as_deref()
                .and_then(|id| lookup.cached_episode_season(series, id))
        } else {
            None
        };
        if let Some(season) = season {
            seasons.insert((series.clone(), season));
        }
    }
    // Newly matched files bypass the cached-record queue. Only consider
    // records with a verified series and episode ID and an explicit slot.
    let mut new_scores = Vec::new();
    for (_, row) in &mut result.resolved {
        if let Some((Some(season), number)) = row.episode_numbers()
            && let Some((Some(series), Some(id))) = rating_identities(row)
        {
            let series = imdb_data::title_id(series);
            let id = imdb_data::title_id(id);
            if let Some(score) = lookup.cached_page_score_at(&series, season, number, &id) {
                row.set_title_imdb_rating(&score);
            } else if row.missing_episode_rating() {
                seasons.insert((series.clone(), season));
                new_scores.push((row, series, season, number, id));
            }
        }
    }
    // Check all listings before applying any deferred scores. A second
    // season can expose a conflicting ID and invalidate the first list.
    for (series, season) in seasons {
        if result.cancelled || req.cancel.load(Ordering::Relaxed) || !lookup.omdb_usable() {
            break;
        }
        if lookup.load_score_season(&series, season).is_err() {
            result.cancelled = true;
            break;
        }
    }
    // The linked copy may use absolute numbering and already have a
    // score. Only request extra boundaries if the other copy has just
    // matched that same series and page by season. Respect normal quotas.
    if !absolute_pages.is_empty() {
        for found in result
            .ratings
            .iter()
            .chain(pending_scores.iter().map(|(r, _)| r))
        {
            if result.cancelled || req.cancel.load(Ordering::Relaxed) || !lookup.omdb_usable() {
                break;
            }
            let asked = &found.asked;
            let series = &asked.series_imdb_id;
            if asked.expected_id.is_none()
                && let Some(season) = asked.season
                && let Some(id) = found.numbered_id.as_deref().or(found.queried_id.as_deref())
                && let Some(Some(parent)) = imdb_data::verified_identity(series, "")
                && let Some(Some(page)) = imdb_data::verified_identity(id, "")
                && let Some(&Some(absolute)) = absolute_pages.get(&(parent, page))
                && lookup
                    .load_numbering(series, season, asked.episode, id, absolute)
                    .is_err()
            {
                result.cancelled = true;
                break;
            }
        }
    }
    for (row, series, season, number, id) in new_scores {
        if let Some(score) = lookup.listed_episode_score(&series, season, number, &id) {
            row.set_title_imdb_rating(score);
        }
    }

    // Numbering evidence must come from the final cache. A later request
    // can invalidate an earlier listing. Never borrow an existing file's
    // score, and never change the local numbers used by either copy.
    for (_, row) in &mut result.resolved {
        if let Some((None, number)) = row.episode_numbers()
            && let Some((Some(series), Some(id))) = rating_identities(row)
        {
            let series = imdb_data::title_id(series);
            let page = imdb_data::title_id(id);
            if let Some(proof) = lookup.cached_numbering(&series, None, number, &page) {
                if let Some(score) =
                    lookup.cached_page_score_at(&series, proof.season, proof.episode, &page)
                {
                    row.set_title_imdb_rating(&score);
                }
                result.numbering.insert(id, proof);
            }
        }
    }
    for found in result
        .ratings
        .iter_mut()
        .chain(pending_scores.iter_mut().map(|(r, _)| r))
    {
        let asked = &found.asked;
        if asked.expected_id.is_some() {
            continue;
        }
        let Some(id) = found.numbered_id.as_deref().or(found.queried_id.as_deref()) else {
            continue;
        };
        let series = &asked.series_imdb_id;
        if let Some(proof) = lookup.cached_numbering(series, asked.season, asked.episode, id)
            && let Some(Some(number)) = imdb_data::verified_identity(id, "")
        {
            if asked.season.is_none() {
                let score = if let Some(title) = asked.expected_title.as_deref() {
                    lookup.cached_episode_rating(series, id, Some((proof.season, title)))
                } else {
                    lookup.cached_page_score_at(series, proof.season, proof.episode, id)
                };
                if let Some(score) = score {
                    found.rating = score;
                }
            }
            result.numbering.insert(number, proof);
        }
    }
    // Only use answers already received for this scan. An accepted title
    // lookup must also agree with the name, even for duplicate files.
    for (mut found, link_by_title) in pending_scores {
        let asked = &found.asked;
        let title_match = if link_by_title == Some(true) {
            asked.season.zip(asked.expected_title.as_deref())
        } else {
            None
        };
        if found.rating.is_empty()
            && let (Some(id), Some(season)) = (found.numbered_id.as_deref(), asked.season)
            && let Some(score) =
                lookup.listed_episode_score(&asked.series_imdb_id, season, asked.episode, id)
        {
            found.rating = score.to_owned();
        } else if let Some(id) = found.queried_id.as_deref()
            && !asked.series_imdb_id.is_empty()
            && (link_by_title != Some(true) || title_match.is_some())
            && let Some(score) =
                lookup.cached_episode_rating(&asked.series_imdb_id, id, title_match)
        {
            found.rating = score;
        }
        if found.rating.is_empty() && scores::imdb_label(&asked.previous_rating).is_empty() {
            continue;
        }
        // A link and its rating still count as one fetched file.
        if link_by_title.is_none() {
            result.cached_count -= 1;
            result.fetched_count += 1;
        }
        result.ratings.push(found);
    }
    result.cancelled |= req.cancel.load(Ordering::Relaxed);
    result.omdb_problem = lookup.omdb_problem().map(str::to_string);
    result.tvdb_problem = lookup.tvdb_problem().map(str::to_string);
    result.tmdb_problem = lookup.tmdb_problem().map(str::to_string);
    result
}
