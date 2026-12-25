//! A catalogue export is an AXON Next library document with an explanatory
//! comment. Import validates the entire document and its library identity
//! before handing any rows to the caller. Neither operation writes to the
//! catalogue folder.

use crate::Core::{
    axon_store::{self, catalog_folder_key},
    catalogue::{
        CATALOGUE_FOLDER, LibraryDocument, RECORD_BATCH, library_text,
        read_document as read_library, verify_bytes, verify_save,
    },
    imdb_data, media_identity,
    models::{AxonCatalogRecord, AxonDirectoryCatalog, library_path, valid_library_key},
    parallel, scores,
};
use std::collections::{BTreeMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// The largest export read whole: as large as the catalogue reads a library's document.
const LARGEST_EXPORT: u64 = 1 << 30;

/// The comment at the top of an export.
const EXPORT_COMMENT: [&str; 4] = [
    "A KinoChest catalogue export of the library in the folder below (path): every video in",
    "it, what each was found to be, and which have been watched. Times are in UTC.",
    "Open that library and choose Library → Import Catalogue… to restore them, for the",
    "videos whose files are still the same.",
];

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct TransferCounts {
    pub movies: usize,
    pub episodes: usize,
    pub watched: usize,
}

impl TransferCounts {
    fn include(&mut self, record: &AxonCatalogRecord) {
        match record {
            AxonCatalogRecord::Movie { .. } => self.movies += 1,
            AxonCatalogRecord::TvSeriesEpisode { .. } => self.episodes += 1,
        }
        self.watched += usize::from(record.is_watched());
    }
}

#[derive(Debug, Default)]
pub(crate) struct ExportReport {
    pub counts: TransferCounts,
    pub unverified: usize,
    pub unverified_watched: usize,
}
impl ExportReport {
    // This warning is limited to a known gap in the saved timestamp.
    // Availability of the original file is checked only at import.
    fn check_timestamp(&mut self, record: &AxonCatalogRecord) {
        if !eligible(record) {
            self.unverified += 1;
            self.unverified_watched += usize::from(record.is_watched());
        }
    }
}

pub(crate) fn import_skips(
    skipped: usize,
    absent: usize,
    conflicts: usize,
    watched: usize,
) -> String {
    let reasons = skipped_summary(skipped, absent, conflicts);
    match watched {
        0 => reasons,
        1 => format!("1 saved watched mark skipped. {reasons}"),
        n => format!("{n} saved watched marks skipped. {reasons}"),
    }
}

// Ordered record comparison alone cannot detect invalid keys or two different
// spellings of the same Windows path. Check those first, releasing the index
// before allocating the document.
fn check_export_keys(catalog: &AxonDirectoryCatalog) -> Result<ExportReport, String> {
    let mut report = ExportReport::default();
    let mut seen = HashSet::new();
    parallel::try_project(
        catalog.entries.iter(),
        128,
        |(file, record)| {
            (
                file,
                record,
                valid_library_key(file).then(|| catalog_folder_key(Path::new(file))),
            )
        },
        |(file, record, path)| {
            if path.is_some_and(|path| seen.insert(path)) {
                report.counts.include(record);
                report.check_timestamp(record);
                Ok(())
            } else {
                Err(format!(
                    "The video “{file}” has an invalid path or is listed more than once."
                ))
            }
        },
    )?;
    Ok(report)
}

fn write_document(
    file: &mut File,
    catalog: &AxonDirectoryCatalog,
) -> io::Result<(String, ExportReport)> {
    let report = check_export_keys(catalog).map_err(io::Error::other)?;
    let text = library_text(
        &catalog.library_root,
        &catalog.root_identity,
        catalog.entries.iter(),
        &EXPORT_COMMENT,
    )
    .map_err(io::Error::other)?;
    if text.len() as u64 > LARGEST_EXPORT {
        return Err(io::Error::other(
            "The catalogue export is larger than 1 GiB.",
        ));
    }
    // Check every decoded record against the immutable source in key order.
    // The staged bytes are verified separately, through the same open handle.
    verify_save(
        &text,
        &catalog.library_root,
        &catalog.root_identity,
        catalog.entries.iter(),
    )
    .map_err(io::Error::other)?;
    file.write_all(text.as_bytes())?;
    file.flush()?;
    Ok((text, report))
}

/// The export must be of this library, on the same drive.
fn check_library(
    path: &str,
    root_identity: &str,
    catalog: &AxonDirectoryCatalog,
) -> Result<(), String> {
    if path.is_empty()
        || path.contains('\0')
        || catalog_folder_key(Path::new(path))
            != catalog_folder_key(Path::new(&catalog.library_root))
        || !media_identity::same_root(root_identity, &catalog.root_identity)
    {
        return Err("This export belongs to a different library or drive.".into());
    }
    Ok(())
}

/// Reads an export of the current library, handing over bounded groups of videos in order.
/// Returns how many videos it holds. Nothing is handed over from an export of another library.
fn read_batches(
    file: impl Read,
    catalog: &AxonDirectoryCatalog,
    mut visit: impl FnMut(Vec<(String, AxonCatalogRecord)>) -> Result<(), String>,
) -> Result<usize, String> {
    let mut bytes = Vec::new();
    file.take(LARGEST_EXPORT + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("Cannot read the catalogue export. {e}"))?;
    if bytes.len() as u64 > LARGEST_EXPORT {
        return Err("The catalogue export is larger than 1 GiB.".into());
    }
    let text = String::from_utf8(bytes)
        .map_err(|_| "The catalogue export is not UTF-8 text.".to_string())?;
    let LibraryDocument {
        path,
        root_identity,
        entries,
    } = read_library(&text)
        .map_err(|reason| format!("The catalogue export cannot be read. {reason}"))?;
    drop(text);
    check_library(&path, &root_identity, catalog)?;
    let videos = entries.len();
    let mut entries = entries.into_iter();
    while entries.len() != 0 {
        visit(entries.by_ref().take(RECORD_BATCH).collect())?;
    }
    Ok(videos)
}

/// The picker returns a path, which can be renamed or replaced while the
/// worker is streaming a large file. Also detect edits to the original file.
#[derive(PartialEq, Eq)]
struct Revision {
    object: [u64; 2],
    len: u64,
    modified: std::time::SystemTime,
    #[cfg(unix)]
    changed: (i64, i64),
}

impl Revision {
    fn capture(path: &Path) -> io::Result<Self> {
        // A rename between two path lookups could pair one file's stamp
        // with another's identity. Use a single stat or an open handle.
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let meta = fs::metadata(path)?;
            let object = [meta.dev(), meta.ino()];
            Self::from_metadata(meta, object)
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            let file = File::options().access_mode(0).open(path)?;
            Self::from_file(&file)
        }
        #[cfg(not(any(unix, windows)))]
        Self::from_metadata(fs::metadata(path)?, media_identity::object_key(path)?)
    }

    fn from_file(file: &File) -> io::Result<Self> {
        Self::from_metadata(file.metadata()?, media_identity::file_key(file)?)
    }

    fn from_metadata(meta: fs::Metadata, object: [u64; 2]) -> io::Result<Self> {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        if !meta.is_file() {
            return Err(io::Error::other("Select a regular catalogue file."));
        }
        Ok(Self {
            object,
            len: meta.len(),
            modified: meta.modified()?,
            #[cfg(unix)]
            changed: (meta.ctime(), meta.ctime_nsec()),
        })
    }

    fn unchanged(&self, path: &Path) -> bool {
        Self::capture(path).is_ok_and(|current| current == *self)
    }

    /// Bind the stream to the object we verified. Checking only the name at
    /// the end would miss a temporary substitution followed by restoration.
    fn open_document(&self, path: &Path) -> io::Result<File> {
        let file = open_export(path)?;
        if Self::from_file(&file)? != *self {
            return Err(io::Error::other(
                "The selected export changed before it could be read.",
            ));
        }
        Ok(file)
    }

    fn video(root: &Path, key: &str, record: &AxonCatalogRecord) -> Option<(PathBuf, Self)> {
        let target = media_identity::playable(root, &library_path(root, key)).ok()?;
        // Metadata alone can be queried even when read access is denied.
        // Verify the actual readable object on both passes through the import.
        let file = media_identity::read_options().open(&target).ok()?;
        let revision = Self::from_file(&file).ok()?;
        let fingerprint =
            crate::Core::models::FileFingerprint::from_metadata(revision.len, revision.modified);
        let expected = record.fingerprint();
        (fingerprint == expected.content_stamp()
            && !media_identity::is_another_file(&target, &file, expected.object))
        .then_some((target, revision))
    }
}

/// Opens an export for reading. Windows allows other readers and renames meanwhile, but blocks
/// in-place writes, including edits which restore the last-write time.
fn open_export(path: &Path) -> io::Result<File> {
    let options = &mut media_identity::read_options();
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.share_mode(0x1 | 0x4);
    }
    options.open(path)
}

struct Stage {
    path: PathBuf,
    id: String,
}

impl Stage {
    fn owns_path(&self) -> bool {
        fs::symlink_metadata(&self.path).is_ok_and(|meta| meta.is_file())
            && media_identity::object_id(&self.path).is_ok_and(|id| id == self.id)
    }

    /// Gives the export its final name, once the handle that wrote it is closed. The file is read
    /// back before and after. Only what it holds counts: its number can change with its name,
    /// and its time is settled when the last handle that wrote to it closes. Never remove a
    /// disputed destination.
    fn publish_verified(
        &self,
        path: &Path,
        text: &[u8],
        install: impl FnOnce(&Path, &Path) -> io::Result<()>,
    ) -> io::Result<()> {
        // No other program can write to the file from here until it has its name.
        let held = open_export(&self.path)?;
        verify_bytes(&held, text)
            .map_err(|_| io::Error::other("The exported catalogue failed verification."))?;
        install(&self.path, path)?;
        drop(held);
        if !fs::symlink_metadata(path)?.is_file()
            || open_export(path)
                .and_then(|saved| verify_bytes(saved, text))
                .is_err()
        {
            return Err(io::Error::other(
                "The saved file changed during export. Verify it before using it as a backup.",
            ));
        }
        Ok(())
    }
}

impl Drop for Stage {
    fn drop(&mut self) {
        if self.owns_path() {
            let _ = fs::remove_file(&self.path);
        }
    }
}

/// Reserves a temporary file beside `path`, and opens it for writing.
fn stage(path: &Path) -> io::Result<(Stage, File)> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let mut options = OpenOptions::new();
    options.read(true).write(true).create_new(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // Exclude other writers.
        options.share_mode(0x1 | 0x4);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    for _ in 0..100 {
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let tmp = path.with_file_name(format!(".kinochest-export-{}-{id}.tmp", std::process::id()));
        match options.open(&tmp) {
            Ok(file) => {
                // Derive ownership from the exclusive create handle. If it
                // cannot be established, do not unlink a possible replacement.
                let id = media_identity::file_id(&file)?;
                return Ok((Stage { path: tmp, id }, file));
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::other(
        "Could not reserve a temporary export file.",
    ))
}

// Publish a verified export without overwriting any existing file.
#[cfg(not(windows))]
pub(crate) fn publish(tmp: &Path, path: &Path) -> io::Result<()> {
    fs::hard_link(tmp, path)
}

#[cfg(windows)]
pub(crate) fn publish(tmp: &Path, path: &Path) -> io::Result<()> {
    crate::Core::catalogue::move_file(tmp, path, false)
}

fn check_extension(path: &Path) -> Result<(), String> {
    if path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("axn2"))
    {
        Ok(())
    } else {
        Err("Choose a filename ending in .axn2.".into())
    }
}

fn same_settings_folder(parent: &Path, app: &Path) -> io::Result<bool> {
    // Canonical paths can still differ for two mounts of the same directory.
    Ok(catalog_folder_key(parent) == catalog_folder_key(app)
        || media_identity::object_key(parent)? == media_identity::object_key(app)?)
}

fn destination(path: &Path) -> Result<PathBuf, String> {
    let app = axon_store::app_dir().and_then(|dir| dir.canonicalize());
    allowed_destination(path, app)
}

/// Resolve the parent once so a directory link changing during a long export
/// cannot redirect the staged file, the final destination or cleanup. `app` is the
/// folder with KinoChest's settings and its `data` folder.
fn allowed_destination(path: &Path, app: io::Result<PathBuf>) -> Result<PathBuf, String> {
    check_extension(path)?;
    let Some(name) = path.file_name().filter(|name| {
        path.as_os_str()
            .as_encoded_bytes()
            .ends_with(name.as_encoded_bytes())
    }) else {
        return Err("Select a file name ending in .axn2.".into());
    };
    #[cfg(windows)]
    if name.to_str().is_none_or(|name| !valid_library_key(name)) {
        return Err("Choose a valid Windows filename for the catalogue export.".into());
    }
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
        .canonicalize()
        .map_err(|err| format!("Cannot open the selected export folder. {err}"))?;
    // Every document in there counts as a library, whatever its name. A folder that cannot be
    // told apart is on another drive than KinoChest's own files.
    if let Ok(app) = &app
        && same_settings_folder(&parent, &app.join("data").join(CATALOGUE_FOLDER)).unwrap_or(false)
    {
        return Err(
            "KinoChest keeps its libraries in that folder. Choose a different folder for the export.".into(),
        );
    }
    if [axon_store::CONFIG_AXN2_FILE, axon_store::KEYS_AXN2_FILE]
        .iter()
        .any(|reserved| name.eq_ignore_ascii_case(reserved))
    {
        let reserved = app
            .and_then(|app| {
                let data = app.join("data");
                Ok(same_settings_folder(&parent, &app)?
                    || (data.try_exists()? && same_settings_folder(&parent, &data)?))
            })
            .map_err(|err| format!("Cannot verify KinoChest’s settings folder. {err}"))?;
        if reserved {
            return Err(
                "KinoChest uses that filename for settings or keys. Choose a different name for the export.".into(),
            );
        }
    }
    Ok(parent.join(name))
}

/// The scanner uses zero seconds when the modification time is unavailable.
/// Size alone cannot identify a video.
fn eligible(record: &AxonCatalogRecord) -> bool {
    let fp = record.fingerprint();
    // The document stores unsigned seconds. Some values cannot be produced
    // by any local file and would otherwise count as restorable on export.
    fp.modified_unix_secs != 0
        && fp.modified_subsec_nanos < 1_000_000_000
        && std::time::UNIX_EPOCH
            .checked_add(std::time::Duration::new(
                fp.modified_unix_secs,
                fp.modified_subsec_nanos,
            ))
            .is_some()
}

pub(crate) fn export(path: &Path, catalog: &AxonDirectoryCatalog) -> Result<ExportReport, String> {
    let destination = destination(path)?;
    let path = destination.as_path();
    if catalog.root_identity.is_empty() {
        return Err("Rescan the library to verify its drive before exporting.".into());
    }
    if !catalog.entries.values().any(eligible) {
        return Err(
            "No videos have a verified modification time. Scan a library with readable videos before exporting."
                .into(),
        );
    }
    let failed = |e: io::Error| {
        if e.kind() == io::ErrorKind::AlreadyExists {
            "That file already exists. Choose a new filename for the export.".to_string()
        } else {
            format!("Could not save the catalogue export. {e}")
        }
    };
    match fs::symlink_metadata(path) {
        Ok(_) => return Err(failed(io::ErrorKind::AlreadyExists.into())),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(failed(e)),
    }
    #[cfg(unix)]
    let parent = File::open(path.parent().unwrap_or(Path::new("."))).map_err(failed)?;
    let (staged, mut file) = stage(path).map_err(failed)?;
    let (text, report) = write_document(&mut file, catalog).map_err(failed)?;
    file.sync_all().map_err(failed)?;
    drop(file);
    staged
        .publish_verified(path, text.as_bytes(), publish)
        .map_err(failed)?;
    drop(staged);
    #[cfg(unix)]
    parent.sync_all().map_err(|e| {
        format!(
            "The export was created, but the folder could not be synced. Verify the file before disconnecting the drive. {e}"
        )
    })?;
    Ok(report)
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Imported {
    pub counts: TransferCounts,
    pub matched: BTreeMap<String, AxonCatalogRecord>,
    pub direct_matches: usize,
    pub skipped: usize,
    pub skipped_watched: usize,
    pub absent: usize,
    pub conflicts: usize,
    pub added: usize,
    pub cleared: usize,
}

/// Show the first reason each row was excluded. Do not expose private paths.
pub(crate) fn skipped_summary(skipped: usize, absent: usize, conflicts: usize) -> String {
    let unverified = skipped - absent - conflicts;
    if conflicts == 0 {
        return match (absent, unverified) {
            (0, 0) => "0 skipped.".to_owned(),
            (0, n) => format!("{n} skipped (unverified)."),
            (n, 0) => format!("{n} skipped (not in library)."),
            (a, u) => format!("{skipped} skipped ({a} not in library, {u} unverified)."),
        };
    }
    let mut reasons = Vec::new();
    if absent > 0 {
        reasons.push(format!("{absent} not in library"));
    }
    reasons.push(if conflicts == 1 {
        "1 path conflict".to_owned()
    } else {
        format!("{conflicts} path conflicts")
    });
    if unverified > 0 {
        reasons.push(format!("{unverified} unverified"));
    }
    format!("{skipped} skipped ({}).", reasons.join(", "))
}

/// A provider's title ID is authoritative. Retain other provider links,
/// but never offer the series page as an episode's own page.
fn restore_imdb_links(record: &mut AxonCatalogRecord) {
    // The ID in a pasted note or a referral parameter is not a title page.
    fn title_page(url: &str) -> Option<u64> {
        let page = url.split(['?', '#']).next()?;
        imdb_data::verified_identity("", page)?
    }
    fn restore(id: &mut String, url: &mut String) {
        if let Some(valid) = crate::Core::omdb::provider_imdb_id(id) {
            *url = crate::Core::omdb::imdb_title_url(&valid);
            *id = valid;
        }
    }
    match record {
        AxonCatalogRecord::Movie {
            imdb_id, imdb_url, ..
        } => {
            // Some exports contain a title page but no separate ID. The
            // shelf recognises that match, while score and artwork lookups
            // need a bare ID. Never guess from the title or unrelated text.
            if scores::missing(imdb_id)
                && let Some(id) = title_page(imdb_url)
            {
                *imdb_id = imdb_data::title_id(id);
            }
            restore(imdb_id, imdb_url);
        }
        AxonCatalogRecord::TvSeriesEpisode {
            series_imdb_id,
            series_imdb_url,
            episode_imdb_id,
            episode_imdb_url,
            details,
            imdb_rated_unix_secs,
            imdb_listed_unix_secs,
            ..
        } => {
            // A title page can reunite a series split across two covers.
            // Check the child's original references before repairing either URL.
            if scores::missing(series_imdb_id)
                && let Some(parent) = title_page(series_imdb_url)
                && let Some(child) = imdb_data::verified_identity(episode_imdb_id, episode_imdb_url)
                && child != Some(parent)
            {
                *series_imdb_id = imdb_data::title_id(parent);
            }
            // A saved episode page can spare another TVDb or TMDB lookup.
            // Require an independently identified show, before repairing a
            // conflicting series link could hide a copy of the same page.
            if scores::missing(episode_imdb_id)
                && let Some(child) = title_page(episode_imdb_url)
                && !scores::missing(series_imdb_id)
                && let Some(Some(parent)) =
                    imdb_data::verified_identity(series_imdb_id, series_imdb_url)
                && parent != child
            {
                *episode_imdb_id = imdb_data::title_id(child);
            }
            restore(series_imdb_id, series_imdb_url);
            restore(episode_imdb_id, episode_imdb_url);
            // Identical placeholders (N/A, for example) are not evidence
            // that a score belongs to the show. Require a verified page.
            if let Some(parent) = title_page(series_imdb_url)
                && title_page(episode_imdb_url) == Some(parent)
            {
                if imdb_data::valid_title_id(episode_imdb_id)
                    && !imdb_data::valid_title_id(series_imdb_id)
                {
                    // Only the episode has a confirmed ID, so its link wins.
                    series_imdb_url.clear();
                } else {
                    // A copied parent page cannot supply the episode score.
                    // Leave the series score in place and allow a fresh lookup.
                    episode_imdb_id.clear();
                    episode_imdb_url.clear();
                    details.imdb_rating.clear();
                    *imdb_rated_unix_secs = 0;
                    // A listing that supplied the parent ID proves nothing
                    // about the episode. Do not defer its lookup for a week.
                    *imdb_listed_unix_secs = 0;
                }
            }
        }
    }
}

/// Windows can have case-sensitive directories. A folded match alone does
/// not establish that the two spellings still refer to the same video.
#[cfg(any(windows, test))]
fn same_video(root: &Path, old: &str, live: &str) -> bool {
    let identify = |key| {
        media_identity::playable(root, &library_path(root, key))
            .and_then(|target| media_identity::object_id(&target))
    };
    matches!((identify(old), identify(live)), (Ok(a), Ok(b)) if a == b)
}

/// Only actual file probes enter the drive timer. Keep their results in
/// lockstep with the selected rows, even when a file cannot be opened.
fn read_candidates<T: Sync, U: Send>(
    pace: &mut parallel::Pace,
    rows: Vec<T>,
    read: impl Fn(&T) -> Option<U> + Sync,
) -> impl Iterator<Item = (T, U)> {
    let results: Vec<_> = pace
        .ordered(&rows, &AtomicBool::new(false), &read)
        .collect();
    rows.into_iter()
        .zip(results)
        .filter_map(|(row, result)| result.map(|value| (row, value)))
}

/// Restore a series choice against the groups that will exist after import.
/// The snapshot includes hidden episodes. A shared display card alone
/// does not authorise writing a genre to another episode.
fn restore_series_shelves(
    current: &AxonDirectoryCatalog,
    exported: &HashSet<&str>,
    pace: &mut parallel::Pace,
    matched: &mut BTreeMap<String, AxonCatalogRecord>,
) {
    if !matched.values().any(|row| row.episode_numbers().is_some()) {
        return;
    }
    let root = Path::new(&current.library_root);
    let rows = current
        .entries
        .iter()
        .map(|(key, live)| matched.get(key).unwrap_or(live));
    let links = crate::Core::models::SeriesLinks::build(rows, root);
    // The same dated/undated local pair shares a manual override on
    // rescan. Restore Automatic across that pair as well, without ever
    // following a display-only link from a local file to a provider.
    let paired: BTreeMap<_, _> = links.local_year_pairs().collect();
    let genre_key = |row: &AxonCatalogRecord| -> Option<String> {
        // A series page can be the only saved IMDb identifier. A provider
        // cross-reference or a common cover alone is insufficient evidence.
        if let Some(id) = crate::Core::scanner::series_identity(row)? {
            return Some(format!("id:tt{id}"));
        }
        let group = row.series_group_key()?;
        Some(
            paired
                .get(group.as_str())
                .map_or(group, |dated| (*dated).to_owned()),
        )
    };
    let mut choices = BTreeMap::new();
    for (key, row) in matched.iter() {
        let (Some(group), Some((season, episode))) = (genre_key(row), row.episode_numbers()) else {
            continue;
        };
        // Extras retain their own imported data and receive series-wide
        // choices below. Even an earlier trailer cannot choose the shelf
        // for regular episodes or undo a reset to Automatic.
        if crate::Core::shelf::series_extra(key) {
            continue;
        }
        // Older backups can contain conflicting choices. As in the series
        // panel, prefer the first explicit choice in episode order. An all-
        // automatic backup restores Automatic across the series.
        let genre = row.shelf_genre().trim();
        let rank = (
            genre.is_empty(),
            crate::Core::shelf::episode_order(season, episode),
        );
        let choice = choices
            .entry(group)
            .or_insert_with(|| (rank, genre.to_owned()));
        if rank < choice.0 {
            *choice = (rank, genre.to_owned());
        }
    }
    if choices.is_empty() {
        return;
    }
    let mut pending = Vec::new();
    for (key, live) in &current.entries {
        let row = matched.get(key).unwrap_or(live);
        let Some((_, genre)) = genre_key(row).and_then(|group| choices.get(&group)) else {
            continue;
        };
        if row.shelf_genre() == genre.as_str() {
            continue;
        }
        if let Some(restored) = matched.get_mut(key) {
            restored.set_shelf_genre(genre.clone());
        } else if eligible(live) && !exported.contains(key.as_str()) {
            // Only a new sibling may inherit the genre. Never reopen an export
            // row rejected during verification, even if its file has returned.
            pending.push((key, live, genre));
        }
    }

    // Recheck each candidate after its neighbours. Hold only borrowed
    // records between batches. Never copy watched marks or provider data.
    for window in pending.chunks(RECORD_BATCH) {
        let revisions = read_candidates(pace, window.to_vec(), |&(key, live, _)| {
            Revision::video(root, key, live)
        })
        .collect();
        let verified = read_candidates(pace, revisions, |&((key, live, _), ref prior)| {
            (Revision::video(root, key, live).as_ref() == Some(prior)).then_some(())
        });
        for (((key, live, genre), _), ()) in verified {
            let mut sibling = live.clone();
            sibling.set_shelf_genre(genre.clone());
            matched.insert(key.clone(), sibling);
        }
    }
}

/// A shortened backup may keep a basename in either field. Resolve that
/// name only within the video's folder. A filename that contains a folder
/// is instead an explicit path, just like the saved file_path field.
/// Use these strings for conflict detection only, never to open a file.
fn sibling_conflict(
    key: &str,
    record: &AxonCatalogRecord,
    root_key: &Path,
    conflicts: impl Fn(&Path) -> bool,
) -> bool {
    use std::path::Component;
    let key = Path::new(key);
    let own = key.file_name();
    let basename_conflict = |path: &Path, filename: bool| {
        let mut parts = path.components().filter(|part| *part != Component::CurDir);
        match (parts.next(), parts.next()) {
            (None, _) => false,
            (Some(Component::Normal(name)), None) => {
                Some(name) != own && conflicts(&catalog_folder_key(&key.with_file_name(name)))
            }
            // The caller has already checked the full file_path against
            // the library. A path in raw_filename needs the same check.
            _ => {
                filename
                    && embedded_video_key(path, root_key)
                        .is_none_or(|relative| conflicts(&relative))
            }
        }
    };
    basename_conflict(Path::new(record.raw_filename()), true)
        || basename_conflict(Path::new(record.file_path()), false)
}

/// Treat the embedded filename only as evidence of a conflicting key.
/// Never open it. A parent step could cross a link, so skip ambiguous rows
/// instead of resolving it against either the library or the working folder.
fn embedded_video_key(path: &Path, root_key: &Path) -> Option<PathBuf> {
    use std::path::Component;

    #[cfg(windows)]
    let path = &catalog_folder_key(path);
    let path = path.strip_prefix(".").unwrap_or(path);
    let root_key = root_key.strip_prefix(".").unwrap_or(root_key);
    let relative = path.strip_prefix(root_key).unwrap_or(path);
    // Path components fold repeated separators and interior dots.
    let mut key = PathBuf::with_capacity(relative.as_os_str().len());
    for part in relative.components() {
        match part {
            Component::CurDir => continue,
            Component::ParentDir => return None,
            _ => key.push(part),
        }
    }
    Some(key)
}

/// A confirmation may stay open while the backup, drive or individual videos
/// change. Verify again on the worker and compare the entire proposed edit,
/// including the exact keys. Equal totals alone cannot authorise a different edit.
pub(crate) fn recheck_import(
    path: &Path,
    current: &AxonDirectoryCatalog,
    approved: Imported,
) -> Result<Imported, String> {
    let checked = import(path, current)?;
    if checked != approved {
        return Err("The proposed import changed during confirmation. Nothing was applied. Select the backup again.".into());
    }
    Ok(checked)
}

/// Return just the verified matches. Neither partial reads nor an error in the
/// last record can change the live library.
pub(crate) fn import(path: &Path, current: &AxonDirectoryCatalog) -> Result<Imported, String> {
    check_extension(path)?;
    let source = Revision::capture(path)
        .map_err(|err| format!("Cannot verify the selected catalogue export. {err}"))?;
    let root = Path::new(&current.library_root);
    let verify_root = || {
        if current.root_identity.is_empty() {
            return Err("Rescan the library to verify its drive before importing.".to_owned());
        }
        media_identity::check_root(root, &current.root_identity).map_err(|e| e.to_string())
    };
    verify_root()?;
    #[cfg(windows)]
    let live_keys = {
        let mut index = std::collections::HashMap::with_capacity(current.entries.len());
        parallel::try_project(
            current.entries.iter(),
            128,
            |(key, live)| (catalog_folder_key(Path::new(key)), (key, live)),
            |(folded, row)| {
                if index.insert(folded, row).is_some() {
                    return Err(
                        "The library has ambiguous video paths. Resolve names that differ only by case and rescan.",
                    );
                }
                Ok(())
            },
        )?;
        index
    };
    let file = source
        .open_document(path)
        .map_err(|e| format!("Cannot open the catalogue export. {e}"))?;
    // A live key can occur only once. Both readers reject duplicate paths
    // and Windows rejects ambiguous live names above. Keep one allocation
    // per selected record and order just the handles for the second pass.
    // This avoids a second tree of large records, including its empty slots.
    struct Candidate<'a> {
        key: &'a String,
        record: AxonCatalogRecord,
        live: &'a AxonCatalogRecord,
        original: (PathBuf, Revision),
        #[cfg(windows)]
        alias: Option<String>,
        ready: bool,
    }
    let mut candidates = Vec::new();
    // Before version 1.1.0, exports from a FAT32 or exFAT drive had file numbers that do not
    // last there (see `media_identity`). Size and time decide about such a backup.
    let without_numbers = media_identity::numbers_change(root);
    let root_key = catalog_folder_key(root);
    // A row missing from today's scan can still identify a different
    // video in the backup. Keep its key even if it occurs after a match.
    let mut export_only = HashSet::new();
    let mut exported = HashSet::new();
    // The first pass borrows live records from one immutable snapshot. Keep
    // the revision of each readable file to compare again after the last row.
    enum Probe<'a> {
        Missing(PathBuf),
        Skip(&'a String),
        Selected(&'a String, &'a AxonCatalogRecord),
    }
    let probe = |(file, imported): &(String, AxonCatalogRecord)| {
        #[cfg(windows)]
        let folded = catalog_folder_key(Path::new(file));
        #[cfg(windows)]
        let row = live_keys.get(&folded).copied();
        #[cfg(not(windows))]
        let row = current.entries.get_key_value(file);
        let Some((key, live)) = row else {
            #[cfg(not(windows))]
            let folded = catalog_folder_key(Path::new(file));
            return Probe::Missing(folded);
        };
        // A rescan can learn a file number the drive did not supply at
        // export. Require a complete timestamp on both sides before using
        // the scanner's rule, which also accepts an unknown stored stamp.
        // Revision::video verifies the current number on both disk reads.
        let mut saved = *imported.fingerprint();
        if without_numbers {
            saved = saved.content_stamp();
        }
        if !eligible(live)
            || !eligible(imported)
            || !crate::Core::scanner::cached_file(saved, *live.fingerprint())
        {
            return Probe::Skip(key);
        }
        Probe::Selected(key, live)
    };
    let workers = if current.entries.len() < 32 {
        1
    } else {
        crate::Core::resources::io_limit(root)
    };
    let mut pace = parallel::Pace::for_batches(workers);
    let mut saved_watched = 0usize;
    let total = read_batches(&file, current, |rows| {
        let probes = parallel::map(&rows, probe);
        let pending = rows
            .into_iter()
            .zip(probes)
            .inspect(|((_, record), _)| saved_watched += usize::from(record.is_watched()))
            .filter_map(|((file, record), probe)| match probe {
                Probe::Missing(path) => {
                    export_only.insert(path);
                    None
                }
                Probe::Selected(key, live) => {
                    exported.insert(key.as_str());
                    Some((file, record, key, live))
                }
                Probe::Skip(key) => {
                    exported.insert(key.as_str());
                    None
                }
            })
            .collect::<Vec<_>>();
        let checked = read_candidates(&mut pace, pending, |&(_, _, key, live)| {
            Revision::video(root, key, live)
        });
        for ((file, record, key, live), original) in checked {
            #[cfg(not(windows))]
            debug_assert_eq!(file, *key);
            candidates.push(Box::new(Candidate {
                key,
                record,
                live,
                original,
                #[cfg(windows)]
                alias: (file != *key).then_some(file),
                ready: false,
            }));
        }
        Ok(())
    })?;

    // Reading a large export can take long enough for a file to be replaced
    // or a link to change targets, even with identical size and timestamp.
    verify_root()?;
    // Only after the complete export has been read do we know every
    // competing path. Verify independent candidates in key order without
    // cloning their records or staging a second copy of the catalogue.
    // A case change can place a live key in a different batch.
    parallel::sort_by(&mut candidates, |a, b| a.key.cmp(b.key));
    let mut matched = BTreeMap::new();
    let mut candidates = candidates.into_iter();
    let mut counts = TransferCounts::default();
    let (mut conflicts, mut added, mut cleared) = (0, 0, 0);
    // This pass reads in live key order and may need additional Windows
    // alias checks. Measure it independently of the initial probes.
    let mut recheck = parallel::Pace::for_batches(workers);
    while candidates.len() > 0 {
        let mut batch: Vec<_> = candidates.by_ref().take(RECORD_BATCH).collect();
        parallel::for_each_mut(&mut batch, 64, |row| {
            let (key, record, live) = (row.key, &mut row.record, row.live);
            // A stale path is harmless unless it identifies another video in
            // either catalogue. Never swap watched history between such files,
            // even if their file size and timestamp are identical.
            let Some(relative) = embedded_video_key(Path::new(record.file_path()), &root_key)
            else {
                return;
            };
            let points_elsewhere = |path: &Path| {
                #[cfg(windows)]
                let different = live_keys.get(path).is_some_and(|(other, _)| *other != key);
                #[cfg(not(windows))]
                let different = path != Path::new(key)
                    && path
                        .to_str()
                        .is_some_and(|other| current.entries.contains_key(other));
                different || export_only.contains(path)
            };
            if points_elsewhere(&relative)
                || sibling_conflict(key, record, &root_key, points_elsewhere)
            {
                return;
            }
            restore_imdb_links(record);
            // An absent date means unknown. Restoring a watched mark or a
            // match must not remove a video from Recently Added.
            if record.added_unix_secs() == 0 {
                record.set_added_unix_secs(live.added_unix_secs());
            }
            // Usually both strings are already correct. Only replace
            // stale values, after ruling out a conflicting video above.
            if record.raw_filename() != live.raw_filename() {
                record.set_raw_filename(live.raw_filename().to_owned());
            }
            if record.file_path() != live.file_path() {
                record.set_file_path(live.file_path().to_owned());
            }
            record.set_fingerprint(*live.fingerprint());
            row.ready = true;
        });
        let checked_paths = batch.len();
        batch.retain(|row| row.ready);
        conflicts += checked_paths - batch.len();
        let checked = read_candidates(&mut recheck, batch, |row| {
            #[cfg(windows)]
            if row
                .alias
                .as_deref()
                .is_some_and(|old| !same_video(root, old, row.key))
            {
                return None;
            }
            (Revision::video(root, row.key, &row.record).as_ref() == Some(&row.original))
                .then_some(())
        });
        for (row, ()) in checked {
            counts.include(&row.record);
            match (row.live.is_watched(), row.record.is_watched()) {
                (false, true) => added += 1,
                (true, false) => cleared += 1,
                _ => (),
            }
            matched.insert(row.key.clone(), row.record);
        }
    }
    let direct_matches = matched.len();
    restore_series_shelves(current, &exported, &mut recheck, &mut matched);
    if !source.unchanged(path) || !Revision::from_file(&file).is_ok_and(|now| now == source) {
        return Err(
            "The selected export changed during import. Nothing was applied. Select a stable copy and try again."
                .into(),
        );
    }
    verify_root()?;
    if matched.is_empty() {
        if total == 0 {
            return Err("This catalogue contains no videos. Nothing changed.".into());
        }
        return Err(format!(
            "No video on disk matched its relative path and file fingerprint. {} Nothing changed.",
            import_skips(total, export_only.len(), conflicts, saved_watched)
        ));
    }
    Ok(Imported {
        counts,
        direct_matches,
        skipped: total - direct_matches,
        skipped_watched: saved_watched - counts.watched,
        absent: export_only.len(),
        conflicts,
        added,
        cleared,
        matched,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Core::{
        models::{self, FileFingerprint},
        omdb,
        scanner::compute_fingerprint,
    };

    fn read_document(
        file: impl Read,
        catalog: &AxonDirectoryCatalog,
        mut visit: impl FnMut(String, AxonCatalogRecord) -> Result<(), String>,
    ) -> Result<usize, String> {
        read_batches(file, catalog, |rows| {
            rows.into_iter()
                .try_for_each(|(file, record)| visit(file, record))
        })
    }

    const SAMPLE: &str = include_str!("../../../examples/sample_media_catalog.axn2");
    const HEADER: &str = r#"axon{edition:"2026"}"#;
    const MOVIE: &str = "Arc Light.mkv";
    const SHOW: &str = "Fern/Fern.S01E01.mkv";

    // An editor can reorder entire nodes and omit the export comment.
    // Keep these imports independent of the normal writer's key order.
    fn reversed_document(catalog: &AxonDirectoryCatalog) -> String {
        library_text(
            &catalog.library_root,
            &catalog.root_identity,
            catalog.entries.iter().rev(),
            &[],
        )
        .unwrap()
    }

    struct Scratch(PathBuf);
    impl Scratch {
        fn new() -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let dir = std::env::temp_dir().join(format!(
                "kinochest-exchange-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&dir).unwrap();
            Self(dir)
        }

        fn path(&self) -> PathBuf {
            self.0.join("export.axn2")
        }

        fn live_library(&self) -> AxonDirectoryCatalog {
            let root = self.0.join("Archive");
            fs::create_dir_all(root.join("Fern")).unwrap();
            let mut current = library();
            current.library_root = root.to_str().unwrap().to_owned();
            current.root_identity = media_identity::root_id(&root).unwrap();
            for (key, record) in &mut current.entries {
                let path = library_path(&root, key);
                fs::write(&path, key.as_bytes()).unwrap();
                record.set_file_path(path.to_str().unwrap().to_owned());
                record.set_fingerprint(compute_fingerprint(&path).unwrap());
            }
            current
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn library() -> AxonDirectoryCatalog {
        let doc = read_library(SAMPLE).unwrap();
        assert_eq!(doc.path, "Archive");
        assert_eq!(doc.root_identity, "example");
        assert_eq!(doc.entries.len(), 2);
        assert!(doc.entries[MOVIE].is_watched());
        assert!(!doc.entries[SHOW].is_watched());
        let mut library = AxonDirectoryCatalog {
            library_root: doc.path,
            root_identity: doc.root_identity,
            entries: doc.entries,
            ..Default::default()
        };
        library.reindex_series();
        library
    }

    #[test]
    fn the_example_is_a_complete_reproducible_axon_document() {
        serde_axon::from_str_value(SAMPLE).unwrap();
        let scratch = Scratch::new();
        let path = scratch.path();
        let catalog = library();
        export(&path, &catalog).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), SAMPLE);
        let mut decoded = BTreeMap::new();
        read_document(File::open(path).unwrap(), &catalog, |key, record| {
            decoded.insert(key, record);
            Ok(())
        })
        .unwrap();
        assert_eq!(decoded, catalog.entries);
    }

    #[test]
    fn unrelated_or_incomplete_document_cannot_publish_a_valid_prefix() {
        let catalog = library();
        for text in [
            SAMPLE.replace("Archive", "Other"),
            SAMPLE.replace("example", "another drive"),
            SAMPLE.trim_end_matches("}\n").to_owned(),
            format!("{SAMPLE}unexpected"),
        ] {
            let mut delivered = 0;
            let result = read_document(text.as_bytes(), &catalog, |_, _| {
                delivered += 1;
                Ok(())
            });
            assert!(result.is_err());
            assert_eq!(delivered, 0);
        }
    }

    #[test]
    fn batched_catalogues_keep_exact_bytes_and_visit_order_after_reordering() {
        let mut catalog = library();
        let template = catalog.entries[MOVIE].clone();
        catalog.entries.clear();
        let start = SAMPLE.find("\n  movie{").unwrap();
        let end = SAMPLE.find("\n  episode{").unwrap();
        let mut expected = SAMPLE[..start].to_owned();
        for index in 0..(2 * RECORD_BATCH + 3) {
            let key = format!("Film {index:04}.mkv");
            let mut movie = template.clone();
            movie.set_raw_filename(key.clone());
            movie.set_file_path(format!("Archive/{key}"));
            expected.push_str(&SAMPLE[start..end].replace(MOVIE, &key));
            catalog.entries.insert(key, movie);
        }
        expected.push_str("}\n");
        let readable = library_text(
            "Archive",
            "example",
            catalog.entries.iter(),
            &EXPORT_COMMENT,
        )
        .unwrap();
        assert_eq!(readable, expected);
        for text in [readable, reversed_document(&catalog)] {
            let mut rows = catalog.entries.iter();
            let count = read_document(text.as_bytes(), &catalog, |key, row| {
                assert_eq!(rows.next(), Some((&key, &row)));
                Ok(())
            })
            .unwrap();
            assert_eq!(count, catalog.entries.len());
            assert!(rows.next().is_none());

            // The first entry of the next batch cannot reuse an earlier key.
            let duplicate = text.replace(&format!("Film {RECORD_BATCH:04}.mkv"), "Film 0000.mkv");
            let err = read_document(duplicate.as_bytes(), &catalog, |_, _| Ok(())).unwrap_err();
            assert!(err.contains("listed more than once"), "{err}");
        }
    }

    #[test]
    fn delivery_stops_immediately_on_a_consumer_error() {
        let catalog = library();
        let mut visited = Vec::new();
        let error = read_document(SAMPLE.as_bytes(), &catalog, |key, _| {
            visited.push(key);
            Err("stop".into())
        })
        .unwrap_err();
        assert_eq!(error, "stop");
        assert_eq!(visited, [MOVIE]);
    }

    #[test]
    fn long_records_round_trip_and_reject_a_truncated_final_node() {
        let mut catalog = library();
        let mut movie = catalog.entries.remove(MOVIE).unwrap();
        let AxonCatalogRecord::Movie { details, .. } = &mut movie else {
            panic!()
        };
        details.plot = "a".repeat(64 * 1024);
        catalog.entries.clear();
        for i in 0..17 {
            let key = format!("{i:02}.mkv");
            movie.set_raw_filename(key.clone());
            movie.set_file_path(format!("Archive/{key}"));
            catalog.entries.insert(key, movie.clone());
        }
        let text = reversed_document(&catalog);
        assert!(text.len() > 1 << 20);
        let mut rows = catalog.entries.iter();
        let count = read_document(text.as_bytes(), &catalog, |key, record| {
            assert_eq!(rows.next(), Some((&key, &record)));
            Ok(())
        })
        .unwrap();
        assert_eq!(count, 17);
        assert!(rows.next().is_none());
        let short = &text[..text.rfind("fingerprint{").unwrap()];
        assert!(read_batches(short.as_bytes(), &catalog, |_| panic!("partial batch")).is_err());
    }

    #[test]
    fn export_checks_the_last_key_before_publishing_and_keeps_exact_bytes() {
        let scratch = Scratch::new();
        let path = scratch.path();
        let mut catalog = library();
        let movie = catalog.entries.remove(MOVIE).unwrap();
        for i in 0..RECORD_BATCH {
            catalog.entries.insert(format!("{i:04}.mkv"), movie.clone());
        }
        for invalid in ["ZZ/../bad.mkv", "ZZ//bad.mkv", "ZZ/\0bad.mkv"] {
            catalog.entries.insert(invalid.into(), movie.clone());
            assert!(export(&path, &catalog).is_err());
            assert!(fs::read_dir(&scratch.0).unwrap().next().is_none());
            catalog.entries.remove(invalid);
        }
        #[cfg(windows)]
        {
            catalog.entries.insert("0000.MKV".into(), movie);
            assert!(export(&path, &catalog).is_err());
            assert!(!path.exists());
            catalog.entries.remove("0000.MKV");
        }
        export(&path, &catalog).unwrap();
        let expected = library_text(
            &catalog.library_root,
            &catalog.root_identity,
            catalog.entries.iter(),
            &EXPORT_COMMENT,
        )
        .unwrap();
        assert_eq!(fs::read(&path).unwrap(), expected.as_bytes());
        let mut sizes = Vec::new();
        read_batches(File::open(path).unwrap(), &catalog, |batch| {
            sizes.push(batch.len());
            Ok(())
        })
        .unwrap();
        assert_eq!(sizes, [RECORD_BATCH, 1]);
    }

    #[test]
    fn a_readable_export_reads_in_any_axon_layout() {
        let catalog = library();
        let without_comments: String = SAMPLE
            .lines()
            .filter(|line| !line.starts_with('#'))
            .collect::<Vec<_>>()
            .join("\n");
        let one_line = without_comments
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        let no_header = without_comments.replacen(HEADER, "", 1);
        for text in [one_line, no_header] {
            let mut decoded = BTreeMap::new();
            read_document(text.as_bytes(), &catalog, |key, record| {
                decoded.insert(key, record);
                Ok(())
            })
            .unwrap();
            assert_eq!(decoded, catalog.entries);
        }
    }

    #[test]
    fn reordered_nodes_restore_each_video_in_the_live_library() {
        let scratch = Scratch::new();
        let current = scratch.live_library();
        let mut backup = current.clone();
        for row in backup.entries.values_mut() {
            row.set_watched(!row.is_watched());
            row.set_shelf_genre("Mystery".into());
        }
        let path = scratch.path();
        fs::write(&path, reversed_document(&backup)).unwrap();
        let restored = import(&path, &current).unwrap();
        assert_eq!(restored.skipped, 0);
        assert_eq!(restored.matched, backup.entries);
    }

    #[test]
    fn a_live_library_round_trips_with_escaped_text() {
        let scratch = Scratch::new();
        let catalog = scratch.live_library();
        let mut special = catalog.clone();
        special
            .entries
            .get_mut(MOVIE)
            .unwrap()
            .set_shelf_genre("Épopée\n  }\r\n\"quoted\"".into());
        let another = scratch.0.join("another.AXN2");
        export(&another, &special).unwrap();
        let imported = import(&another, &catalog).unwrap();
        assert_eq!(imported.matched, special.entries);
        assert_eq!(imported.skipped, 0);
    }

    #[test]
    fn a_new_file_number_keeps_backed_up_movie_and_tv_choices_on_import() {
        let scratch = Scratch::new();
        let current = scratch.live_library();
        let mut backup = current.clone();
        for row in backup.entries.values_mut() {
            assert!(row.fingerprint().object.is_some());
            row.set_fingerprint(row.fingerprint().content_stamp());
            row.set_watched(!row.is_watched());
            row.set_shelf_genre("Mystery".into());
            row.set_added_unix_secs(row.added_unix_secs() - 86400);
        }
        let path = scratch.path();
        export(&path, &backup).unwrap();
        let restored = import(&path, &current).unwrap();
        assert_eq!(restored.skipped, 0);
        for key in [MOVIE, SHOW] {
            let mut expected = backup.entries[key].clone();
            expected.set_fingerprint(*current.entries[key].fingerprint());
            assert_eq!(restored.matched[key], expected);
        }
    }

    #[test]
    fn a_backup_with_numbers_from_a_fat32_drive_is_restored_without_them() {
        let scratch = Scratch::new();
        let mut backup = scratch.live_library();
        let root = PathBuf::from(&backup.library_root);
        let saved_as = backup.root_identity.clone();
        for row in backup.entries.values_mut() {
            assert!(row.fingerprint().object.is_some());
            row.set_watched(true);
        }
        let path = scratch.path();
        export(&path, &backup).unwrap();
        // The library as this version sees it once the drive says that it is a FAT32 drive.
        // Moving the files into place again gave them other numbers.
        media_identity::pretend_fat(&root);
        let mut current = backup.clone();
        current.root_identity = media_identity::root_id(&root).unwrap();
        assert_ne!(current.root_identity, saved_as);
        crate::Core::models::drop_file_numbers(current.entries.values_mut());
        for (key, row) in &mut current.entries {
            row.set_watched(false);
            let file = library_path(&root, key);
            let stamp = fs::metadata(&file).unwrap().modified().unwrap();
            fs::rename(&file, root.join("elsewhere")).unwrap();
            fs::write(&file, key.as_bytes()).unwrap();
            let again = File::options().write(true).open(&file).unwrap();
            again.set_modified(stamp).unwrap();
        }
        let restored = import(&path, &current).unwrap();
        assert_eq!((restored.skipped, restored.matched.len()), (0, 2));
        for (key, row) in &restored.matched {
            assert!(row.is_watched());
            assert_eq!(row.fingerprint(), current.entries[key].fingerprint());
            assert_eq!(row.fingerprint().object, None);
        }
        // An export from now on has none.
        let again = scratch.0.join("again.axn2");
        export(&again, &current).unwrap();
        assert_eq!(import(&again, &current).unwrap().skipped, 0);
        // Another drive is still another drive.
        current.root_identity = "unix-1-0".into();
        assert!(import(&path, &current).unwrap_err().contains("drive"));
    }

    #[test]
    fn import_never_loses_a_known_file_number_or_accepts_an_unknown_stamp() {
        let scratch = Scratch::new();
        let current = scratch.live_library();
        let fp = *current.entries[MOVIE].fingerprint();
        let [drive, id] = fp.object.unwrap();
        let other = fp.with_object(Some([drive, id ^ 1]));
        for (index, (saved, live)) in [
            (fp, fp.content_stamp()),
            (other, fp),
            (fp.content_stamp(), other),
            (FileFingerprint::default(), fp),
        ]
        .into_iter()
        .enumerate()
        {
            let mut backup = current.clone();
            backup
                .entries
                .get_mut(MOVIE)
                .unwrap()
                .set_fingerprint(saved);
            let mut catalog = current.clone();
            catalog
                .entries
                .get_mut(MOVIE)
                .unwrap()
                .set_fingerprint(live);
            let path = scratch.0.join(format!("identity-{index}.axn2"));
            export(&path, &backup).unwrap();
            let restored = import(&path, &catalog).unwrap();
            assert_eq!(restored.skipped, 1, "case {index}");
            assert_eq!(restored.matched.len(), 1);
            assert_eq!(restored.matched[SHOW], current.entries[SHOW]);
        }
    }

    #[test]
    fn missing_export_dates_keep_live_dates_while_restoring_watched_marks() {
        let scratch = Scratch::new();
        let current = scratch.live_library();
        let mut backup = current.clone();
        for record in backup.entries.values_mut() {
            record.set_watched(!record.is_watched());
            record.set_added_unix_secs(0);
        }
        let path = scratch.path();
        export(&path, &backup).unwrap();
        let document = fs::read_to_string(&path).unwrap();
        assert!(!document.contains("\n    added:"));
        let imported = import(&path, &current).unwrap();
        for key in [MOVIE, SHOW] {
            let live = &current.entries[key];
            let restored = &imported.matched[key];
            assert_ne!(live.added_unix_secs(), 0);
            assert_eq!(restored.added_unix_secs(), live.added_unix_secs());
            assert_ne!(restored.is_watched(), live.is_watched());
        }
    }

    #[test]
    fn known_export_dates_restore_the_original_date_after_a_new_scan() {
        let scratch = Scratch::new();
        let mut current = scratch.live_library();
        let original = current.clone();
        let path = scratch.path();
        export(&path, &original).unwrap();
        for record in current.entries.values_mut() {
            record.set_added_unix_secs(record.added_unix_secs() + 86400);
        }
        let imported = import(&path, &current).unwrap();
        assert_eq!(imported.matched, original.entries);
    }

    #[test]
    fn placeholder_links_cannot_erase_an_imported_episode_rating() {
        let scratch = Scratch::new();
        let current = scratch.live_library();
        for (index, unavailable) in [
            "N/A",
            " n/a ",
            "https://example.invalid/unavailable",
            "Unknown",
        ]
        .iter()
        .enumerate()
        {
            let mut backup = current.clone();
            let episode = backup.entries.get_mut(SHOW).unwrap();
            episode.set_title_imdb_rating("8.1");
            episode.set_series_imdb_rating("7.5");
            episode.set_imdb_rated_unix_secs(1760000000);
            let AxonCatalogRecord::TvSeriesEpisode {
                series_imdb_url,
                episode_imdb_url,
                ..
            } = episode
            else {
                panic!()
            };
            *series_imdb_url = (*unavailable).to_owned();
            *episode_imdb_url = (*unavailable).to_owned();
            let path = scratch.0.join(format!("unavailable-{index}.axn2"));
            export(&path, &backup).unwrap();
            let restored = import(&path, &current).unwrap();
            let row = &restored.matched[SHOW];
            assert_eq!(row.details().imdb_rating, "8.1", "{unavailable}");
            assert_eq!(row.series_imdb_rating(), "7.5");
            assert_eq!(row.imdb_rated_unix_secs(), 1760000000);
            assert!(!row.missing_episode_rating());
        }
    }

    #[test]
    fn a_discarded_series_id_does_not_delay_the_first_real_episode_lookup() {
        const CHECKED: u64 = 1_760_000_000;
        let scratch = Scratch::new();
        let current = scratch.live_library();
        let mut backup = current.clone();
        let row = backup.entries.get_mut(SHOW).unwrap();
        let AxonCatalogRecord::TvSeriesEpisode {
            episode_name,
            series_imdb_id,
            episode_imdb_id,
            ..
        } = row
        else {
            panic!()
        };
        *episode_name = "Episode 1".into();
        *series_imdb_id = "tt1000001".into();
        *episode_imdb_id = series_imdb_id.clone();
        row.set_series_imdb_rating("8.1");
        row.set_title_imdb_rating("8.1");
        row.set_imdb_rated_unix_secs(CHECKED);
        row.set_imdb_listed_unix_secs(CHECKED);
        row.set_watched(true);
        row.set_shelf_genre("Drama".into());
        let readable = scratch.path();
        let reversed = scratch.0.join("reversed.axn2");
        export(&readable, &backup).unwrap();
        fs::write(&reversed, reversed_document(&backup)).unwrap();
        for path in [&readable, &reversed] {
            let mut restored = current.clone();
            restored
                .entries
                .extend(import(path, &current).unwrap().matched);
            restored.reindex_series();
            let episode = &restored.entries[SHOW];
            assert_eq!(episode.imdb_listed_unix_secs(), 0);
            assert!(episode.missing_episode_rating());
            assert_eq!(episode.series_imdb_rating(), "8.1");
            assert!(episode.is_watched());
            assert_eq!(episode.shelf_genre(), "Drama");
            assert_eq!(
                imdb_data::wanted(&restored, CHECKED + 1).episodes,
                vec![("tt1000001".to_owned(), Some(1), 1)]
            );
        }
    }

    #[test]
    fn an_exported_parent_as_episode_cannot_hide_a_missing_score() {
        for same in [false, true] {
            let scratch = Scratch::new();
            let current = scratch.live_library();
            let mut backup = current.clone();
            let row = backup.entries.get_mut(SHOW).unwrap();
            if let AxonCatalogRecord::TvSeriesEpisode {
                series_imdb_id,
                series_imdb_url,
                episode_imdb_id,
                episode_imdb_url,
                ..
            } = row
            {
                *series_imdb_id = "tt1000001".into();
                *series_imdb_url = omdb::imdb_title_url(series_imdb_id);
                *episode_imdb_id = if same { "tt1000001" } else { "tt1000002" }.into();
                *episode_imdb_url = omdb::imdb_title_url(episode_imdb_id);
            }
            row.set_series_imdb_rating("8.5");
            row.set_title_imdb_rating("8.5");
            row.set_imdb_rated_unix_secs(1760000000);
            row.set_imdb_listed_unix_secs(1759999999);
            export(&scratch.path(), &backup).unwrap();
            let imported = import(&scratch.path(), &current).unwrap();
            let restored = &imported.matched[SHOW];
            assert_eq!(restored.series_imdb_rating(), "8.5");
            assert_eq!(restored.episode_imdb_url_effective().is_empty(), same);
            assert_eq!(restored.missing_episode_rating(), same);
            assert_eq!(
                restored.imdb_rated_unix_secs(),
                if same { 0 } else { 1760000000 }
            );
            assert_eq!(
                restored.imdb_listed_unix_secs(),
                if same { 0 } else { 1759999999 }
            );
        }
    }

    #[test]
    fn importing_a_page_only_series_id_keeps_both_episodes_under_one_cover() {
        let scratch = Scratch::new();
        let mut current = scratch.live_library();
        let second_file = "Fern/Fern.S01E02.mkv";
        let second_path = library_path(Path::new(&current.library_root), second_file);
        fs::write(&second_path, second_file.as_bytes()).unwrap();
        let mut second = current.entries[SHOW].clone();
        second.set_file_path(second_path.to_str().unwrap().to_owned());
        second.set_raw_filename("Fern.S01E02.mkv".into());
        second.set_fingerprint(compute_fingerprint(&second_path).unwrap());
        current.entries.insert(second_file.into(), second);
        for (key, number, id) in [(SHOW, 1, "tt1000002"), (second_file, 2, "tt1000003")] {
            let AxonCatalogRecord::TvSeriesEpisode {
                series_imdb_id,
                series_imdb_url,
                episode_number,
                episode_imdb_id,
                episode_imdb_url,
                ..
            } = current.entries.get_mut(key).unwrap()
            else {
                panic!()
            };
            *series_imdb_id = "tt1000001".into();
            *series_imdb_url = omdb::imdb_title_url(series_imdb_id);
            *episode_number = number;
            *episode_imdb_id = id.into();
            *episode_imdb_url = omdb::imdb_title_url(id);
        }
        current.reindex_series();
        let groups = |catalog: &AxonDirectoryCatalog| {
            [SHOW, second_file].map(|key| catalog.series_links.key(&catalog.entries[key]).unwrap())
        };
        let original = groups(&current);
        assert_eq!(original[0], original[1]);
        let mut partial = current.clone();
        let AxonCatalogRecord::TvSeriesEpisode {
            series_imdb_id,
            series_imdb_url,
            ..
        } = partial.entries.get_mut(SHOW).unwrap()
        else {
            panic!()
        };
        series_imdb_id.clear();
        series_imdb_url.push_str("?ref_=tt1000002");
        let path = scratch.path();
        export(&path, &partial).unwrap();
        let imported = import(&path, &current).unwrap();
        assert_eq!(imported.matched[SHOW].series_imdb_id(), "tt1000001");
        assert_eq!(imported.matched[SHOW].title_imdb_id(), "tt1000002");
        current.entries.extend(imported.matched);
        current.reindex_series();
        assert_eq!(groups(&current), original);
    }

    #[test]
    fn distinct_saved_pages_restore_the_episode_match_without_another_provider_lookup() {
        let scratch = Scratch::new();
        let current = scratch.live_library();
        let mut backup = current.clone();
        let episode = backup.entries.get_mut(SHOW).unwrap();
        let AxonCatalogRecord::TvSeriesEpisode {
            series_imdb_url,
            episode_imdb_id,
            episode_imdb_url,
            episode_tvdb_id,
            ..
        } = episode
        else {
            panic!()
        };
        *series_imdb_url = "https://www.imdb.com/title/tt1000001/".into();
        *episode_imdb_id = "N/A".into();
        *episode_imdb_url = "https://www.imdb.com/title/tt1000002/?ref_=tt1000001".into();
        *episode_tvdb_id = "12345".into();
        episode.set_watched(true);
        episode.set_title_imdb_rating("8.1");
        episode.set_series_imdb_rating("7.5");
        episode.set_imdb_rated_unix_secs(1760000000);
        episode.set_imdb_listed_unix_secs(1759999999);
        assert!(crate::Core::lookup::NativeEpisode::from_record(episode).is_some());
        let readable = scratch.path();
        let reversed = scratch.0.join("reversed.axn2");
        export(&readable, &backup).unwrap();
        fs::write(&reversed, reversed_document(&backup)).unwrap();
        for path in [&readable, &reversed] {
            let restored = import(path, &current).unwrap();
            let row = &restored.matched[SHOW];
            assert_eq!(row.series_imdb_id(), "tt1000001");
            assert_eq!(row.title_imdb_id(), "tt1000002");
            assert_eq!(row.primary_link().0, crate::Core::tvdb::episode_url(12345));
            assert_eq!(
                row.episode_imdb_url_effective(),
                omdb::imdb_title_url("tt1000002")
            );
            assert!(crate::Core::lookup::NativeEpisode::from_record(row).is_none());
            assert!(row.is_watched());
            assert_eq!(row.details().imdb_rating, "8.1");
            assert_eq!(row.series_imdb_rating(), "7.5");
            assert_eq!(row.imdb_rated_unix_secs(), 1760000000);
            assert_eq!(row.imdb_listed_unix_secs(), 1759999999);
        }
    }

    #[test]
    fn only_an_unambiguous_episode_page_and_a_distinct_show_can_supply_an_id() {
        let parent = "https://www.imdb.com/title/tt1000001/";
        let child = "https://www.imdb.com/title/tt1000002/";
        for (series_id, series_url, episode_url) in [
            ("", "", child),
            ("malformed", parent, child),
            ("tt1000001", child, child),
            ("tt1000001", parent, parent),
            ("tt1000001", parent, "Notes tt1000002?/"),
            (
                "tt1000001",
                parent,
                "https://other.example/title/tt1000002/",
            ),
        ] {
            let mut catalog = library();
            let record = catalog.entries.get_mut(SHOW).unwrap();
            let AxonCatalogRecord::TvSeriesEpisode {
                series_imdb_id,
                series_imdb_url,
                episode_imdb_url,
                ..
            } = record
            else {
                panic!()
            };
            *series_imdb_id = series_id.into();
            *series_imdb_url = series_url.into();
            *episode_imdb_url = episode_url.into();
            restore_imdb_links(record);
            assert!(
                record.title_imdb_id().is_empty(),
                "{series_url} {episode_url}"
            );
        }
    }

    #[test]
    fn ambiguous_or_invalid_imported_links_cannot_supply_a_series_id() {
        let parent = "https://www.imdb.com/title/tt1000001/";
        let child = "https://www.imdb.com/title/tt1000002/";
        for (series_id, series_url, episode_id, episode_url) in [
            ("", parent, "tt1000001", ""),
            ("", parent, "", parent),
            ("", parent, "tt1000002", parent),
            ("", parent, "not an ID", child),
            ("malformed", parent, "tt1000002", child),
            ("", "Notes tt1000001?/", "", child),
            ("", "https://other.example/title/tt1000001/", "", child),
            ("", "https://www.imdb.com/name/tt1000001/", "", child),
            (
                "",
                "https://www.imdb.com/title/tt1000001/tt1000002/",
                "",
                child,
            ),
        ] {
            let mut catalog = library();
            let record = catalog.entries.get_mut(SHOW).unwrap();
            let AxonCatalogRecord::TvSeriesEpisode {
                series_imdb_id,
                series_imdb_url,
                episode_imdb_id,
                episode_imdb_url,
                ..
            } = record
            else {
                panic!()
            };
            *series_imdb_id = series_id.into();
            *series_imdb_url = series_url.into();
            *episode_imdb_id = episode_id.into();
            *episode_imdb_url = episode_url.into();
            restore_imdb_links(record);
            assert_eq!(record.series_imdb_id(), series_id, "{series_url}");
        }
    }

    #[test]
    fn a_series_page_in_the_episode_field_drops_the_wrong_rating_only() {
        let scratch = Scratch::new();
        let mut backup = scratch.live_library();
        let episode = backup.entries.get_mut(SHOW).unwrap();
        episode.set_series_imdb_rating("7.8");
        episode.set_title_imdb_rating("7.8");
        episode.set_imdb_rated_unix_secs(1760000000);
        let AxonCatalogRecord::TvSeriesEpisode {
            series_imdb_id,
            episode_imdb_url,
            ..
        } = episode
        else {
            panic!()
        };
        *series_imdb_id = "tt1000001".into();
        *episode_imdb_url = "https://www.imdb.com/title/tt1000001/?ref_=episode".into();
        let path = scratch.path();
        export(&path, &backup).unwrap();
        let restored = import(&path, &backup).unwrap();
        let row = &restored.matched[SHOW];
        assert!(row.missing_episode_rating());
        assert_eq!(row.series_imdb_rating(), "7.8");
        assert_eq!(row.imdb_rated_unix_secs(), 0);
        assert_eq!(row.series_imdb_id(), "tt1000001");
        assert!(row.episode_imdb_url_effective().is_empty());
    }

    #[test]
    fn imported_movie_series_and_episode_links_follow_their_own_imdb_ids() {
        let scratch = Scratch::new();
        let current = scratch.live_library();
        let mut backup = current.clone();
        let AxonCatalogRecord::Movie {
            imdb_id, imdb_url, ..
        } = backup.entries.get_mut(MOVIE).unwrap()
        else {
            panic!()
        };
        *imdb_id = "TT1000001".into();
        *imdb_url = omdb::imdb_title_url("tt0000001");
        let AxonCatalogRecord::TvSeriesEpisode {
            series_imdb_id,
            series_imdb_url,
            episode_imdb_id,
            episode_imdb_url,
            ..
        } = backup.entries.get_mut(SHOW).unwrap()
        else {
            panic!()
        };
        *series_imdb_id = "tt1000002".into();
        *series_imdb_url = omdb::imdb_title_url("tt1000003");
        *episode_imdb_id = "tt1000003".into();
        *episode_imdb_url = omdb::imdb_title_url("tt1000002");
        let path = scratch.path();
        export(&path, &backup).unwrap();
        let imported = import(&path, &current).unwrap();
        assert_eq!(imported.matched[MOVIE].title_imdb_id(), "tt1000001");
        assert_eq!(
            imported.matched[MOVIE].primary_link().0,
            omdb::imdb_title_url("tt1000001")
        );
        let episode = &imported.matched[SHOW];
        assert_eq!(
            models::series_info_link([episode]).0,
            omdb::imdb_title_url("tt1000002")
        );
        assert_eq!(episode.primary_link().0, omdb::imdb_title_url("tt1000003"));
    }

    #[test]
    fn an_imported_episode_without_an_id_cannot_open_the_series_page() {
        let scratch = Scratch::new();
        let mut current = scratch.live_library();
        let AxonCatalogRecord::TvSeriesEpisode {
            series_imdb_id,
            series_imdb_url,
            episode_imdb_url,
            ..
        } = current.entries.get_mut(SHOW).unwrap()
        else {
            panic!()
        };
        *series_imdb_id = "tt1000001".into();
        *series_imdb_url = omdb::imdb_title_url(series_imdb_id);
        *episode_imdb_url = format!("{series_imdb_url}?ref_=episode");
        let path = scratch.path();
        export(&path, &current).unwrap();
        let imported = import(&path, &current).unwrap();
        let episode = &imported.matched[SHOW];
        assert_eq!(
            models::series_info_link([episode]).0,
            omdb::imdb_title_url("tt1000001")
        );
        assert!(episode.primary_link().0.is_empty());
        assert!(episode.info_link().0.is_empty());
    }

    #[test]
    fn an_import_without_a_series_id_keeps_each_page_on_the_right_title() {
        for (episode_id, series_page, episode_page) in [
            ("", "tt1000001", "tt1000001"),
            ("tt1000001", "tt1000001", "tt1000001"),
            ("", "tt1000001", "tt1000002"),
        ] {
            let scratch = Scratch::new();
            let mut catalog = scratch.live_library();
            let AxonCatalogRecord::TvSeriesEpisode {
                series_imdb_url,
                episode_imdb_id,
                episode_imdb_url,
                ..
            } = catalog.entries.get_mut(SHOW).unwrap()
            else {
                panic!()
            };
            *series_imdb_url = format!("https://www.imdb.com/title/{series_page}/?ref_=series");
            *episode_imdb_id = episode_id.into();
            *episode_imdb_url = format!("https://www.imdb.com/title/{episode_page}/#episode");
            let path = scratch.path();
            export(&path, &catalog).unwrap();
            let imported = import(&path, &catalog).unwrap();
            let episode = &imported.matched[SHOW];
            let series = models::series_info_link([episode]).0;
            let same = series_page == episode_page;
            assert_eq!(series.is_empty(), same && !episode_id.is_empty());
            assert_eq!(
                episode.primary_link().0.is_empty(),
                same && episode_id.is_empty()
            );
        }
    }

    #[test]
    fn imported_movie_links_restore_an_absent_id_only_from_an_imdb_title_page() {
        for (link, expected) in [
            (
                "https://www.imdb.com/title/tt1000001/?ref_=tt1000002",
                "tt1000001",
            ),
            ("https://other.example/title/tt1000001/", ""),
            ("https://www.imdb.com/name/tt1000001/", ""),
            ("https://www.imdb.com/title/tt1000001/tt1000002/", ""),
            ("Notes tt1000001", ""),
            ("Notes tt1000001?/", ""),
        ] {
            let scratch = Scratch::new();
            let catalog = scratch.live_library();
            let path = scratch.path();
            let mut backup = catalog.clone();
            let Some(AxonCatalogRecord::Movie {
                imdb_id, imdb_url, ..
            }) = backup.entries.get_mut(MOVIE)
            else {
                panic!()
            };
            imdb_id.clear();
            *imdb_url = link.into();
            export(&path, &backup).unwrap();
            let imported = import(&path, &catalog).unwrap();
            assert_eq!(imported.matched[MOVIE].title_imdb_id(), expected);
        }
    }

    #[test]
    fn an_absent_imdb_id_leaves_other_provider_links_alone() {
        let mut current = library();
        let movie = current.entries.get_mut(MOVIE).unwrap();
        let AxonCatalogRecord::Movie {
            imdb_url, tmdb_id, ..
        } = movie
        else {
            panic!()
        };
        *tmdb_id = "12345".into();
        *imdb_url = crate::Core::tmdb::movie_url(12345);
        let previous = movie.clone();
        restore_imdb_links(movie);
        assert_eq!(*movie, previous);
    }

    #[test]
    fn impossible_file_times_do_not_count_as_restorable_videos() {
        let scratch = Scratch::new();
        let current = scratch.live_library();
        let mut backup = current.clone();
        let movie = backup.entries.get_mut(MOVIE).unwrap();
        let mut fp = *movie.fingerprint();
        fp.modified_unix_secs = u64::MAX;
        movie.set_fingerprint(fp);
        let path = scratch.path();
        let report = export(&path, &backup).unwrap();
        assert_eq!((report.unverified, report.unverified_watched), (1, 1));
        let restored = import(&path, &current).unwrap();
        assert_eq!((restored.skipped, restored.skipped_watched), (1, 1));
        assert_eq!(restored.matched[SHOW], current.entries[SHOW]);
        fs::remove_file(&path).unwrap();
        backup.entries.remove(SHOW);
        assert!(export(&path, &backup).is_err());
        assert!(!path.exists());
    }

    #[test]
    fn export_requires_at_least_one_video_with_a_usable_modification_time() {
        let scratch = Scratch::new();
        let path = scratch.path();
        let mut current = scratch.live_library();
        let mut empty = current.clone();
        empty.entries.clear();
        assert!(export(&path, &empty).is_err());
        assert!(!path.exists());
        for row in current.entries.values_mut() {
            let mut fp = *row.fingerprint();
            assert_ne!(fp.size_bytes, 0);
            fp.modified_unix_secs = 0;
            fp.modified_subsec_nanos = 0;
            row.set_fingerprint(fp);
            assert!(!eligible(row));
        }
        assert!(export(&path, &current).is_err());
        assert!(!path.exists());
        for row in current.entries.values_mut() {
            row.set_fingerprint(FileFingerprint::default());
        }
        assert!(export(&path, &current).is_err());
        assert!(!path.exists());
    }

    #[test]
    fn confirming_one_cleared_mark_does_not_approve_another_with_equal_totals() {
        let scratch = Scratch::new();
        let mut live = scratch.live_library();
        for row in live.entries.values_mut() {
            row.set_watched(true);
        }
        let path = scratch.path();
        let mut backup = live.clone();
        backup.entries.get_mut(MOVIE).unwrap().set_watched(false);
        export(&path, &backup).unwrap();
        let first = import(&path, &live).unwrap();
        let verified = recheck_import(&path, &live, first).unwrap();
        assert!(!verified.matched[MOVIE].is_watched());
        assert!(verified.matched[SHOW].is_watched());
        backup.entries.get_mut(MOVIE).unwrap().set_watched(true);
        backup.entries.get_mut(SHOW).unwrap().set_watched(false);
        fs::remove_file(&path).unwrap();
        export(&path, &backup).unwrap();
        let other = import(&path, &live).unwrap();
        assert_eq!(verified.counts, other.counts);
        assert!(
            recheck_import(&path, &live, verified)
                .unwrap_err()
                .contains("Nothing was applied")
        );
        fs::remove_file(library_path(Path::new(&live.library_root), SHOW)).unwrap();
        assert!(recheck_import(&path, &live, other).is_err());
        assert!(live.entries.values().all(|row| row.is_watched()));
    }

    #[test]
    fn mixed_backup_counts_unusable_marks_without_omitting_the_records() {
        let scratch = Scratch::new();
        let mut current = scratch.live_library();
        current.entries.get_mut(MOVIE).unwrap().set_watched(false);
        let mut backup = current.clone();
        let movie = backup.entries.get_mut(MOVIE).unwrap();
        movie.set_watched(true);
        movie.set_fingerprint(FileFingerprint::default());
        backup.entries.get_mut(SHOW).unwrap().set_watched(false);
        let path = scratch.path();
        let report = export(&path, &backup).unwrap();
        assert_eq!(
            report.counts,
            TransferCounts {
                movies: 1,
                episodes: 1,
                watched: 1
            }
        );
        assert_eq!((report.unverified, report.unverified_watched), (1, 1));
        let result = import(&path, &current).unwrap();
        assert_eq!(
            result.counts,
            TransferCounts {
                movies: 0,
                episodes: 1,
                watched: 0
            }
        );
        assert_eq!((result.skipped, result.skipped_watched), (1, 1));
        assert!(!result.matched.contains_key(MOVIE));
        assert!(!current.entries[MOVIE].is_watched());
        assert!(result.matched.contains_key(SHOW));
    }

    #[test]
    fn skipped_watched_totals_cover_missing_and_unverified_videos_without_paths() {
        let scratch = Scratch::new();
        let mut live = scratch.live_library();
        for row in live.entries.values_mut() {
            row.set_watched(true);
        }
        let path = scratch.path();
        let report = export(&path, &live).unwrap();
        assert_eq!((report.unverified, report.unverified_watched), (0, 0));
        let all = import(&path, &live).unwrap();
        assert_eq!((all.skipped_watched, all.counts.watched), (0, 2));
        live.entries.remove(MOVIE);
        let one = import(&path, &live).unwrap();
        assert_eq!(
            (one.skipped_watched, one.absent, one.counts.watched),
            (1, 1, 1)
        );
        let label = import_skips(one.skipped, one.absent, one.conflicts, one.skipped_watched);
        assert_eq!(
            label,
            "1 saved watched mark skipped. 1 skipped (not in library)."
        );
        fs::remove_file(library_path(Path::new(&live.library_root), SHOW)).unwrap();
        let reason = import(&path, &live).unwrap_err();
        assert!(
            reason.contains("2 saved watched marks skipped."),
            "{reason}"
        );
        assert!(
            reason.contains("1 not in library, 1 unverified"),
            "{reason}"
        );
        assert!(!reason.contains(MOVIE) && !reason.contains(SHOW));
    }

    #[test]
    fn mixed_exports_keep_all_rows_but_import_requires_the_complete_timestamp() {
        let scratch = Scratch::new();
        let current = scratch.live_library();
        let mut backup = current.clone();
        let movie = backup.entries.get_mut(MOVIE).unwrap();
        let mut fp = *movie.fingerprint();
        fp.modified_subsec_nanos = (fp.modified_subsec_nanos + 1) % 1_000_000_000;
        movie.set_fingerprint(fp);
        let path = scratch.path();
        export(&path, &backup).unwrap();
        let imported = import(&path, &current).unwrap();
        assert_eq!(imported.skipped, 1);
        assert_eq!(imported.matched.len(), 1);
        assert!(imported.matched.contains_key(SHOW));
        fp.modified_unix_secs = 0;
        backup.entries.get_mut(MOVIE).unwrap().set_fingerprint(fp);
        let other = scratch.0.join("mixed.axn2");
        export(&other, &backup).unwrap();
        let imported = import(&other, &backup).unwrap();
        assert_eq!(imported.skipped, 1);
        assert!(imported.matched.contains_key(SHOW));
    }

    #[test]
    fn case_only_matches_use_the_current_key_on_windows_only() {
        let scratch = Scratch::new();
        let mut current = scratch.live_library();
        let mut backup = current.clone();
        let old = "ARC LIGHT.mkv";
        let movie = backup.entries.remove(MOVIE).unwrap();
        backup.entries.insert(old.into(), movie);
        let path = scratch.path();
        export(&path, &backup).unwrap();
        current.entries.get_mut(MOVIE).unwrap().set_watched(false);
        #[cfg(windows)]
        {
            let root = Path::new(&current.library_root);
            if !root.join(old).exists() {
                fs::hard_link(root.join(MOVIE), root.join(old)).unwrap();
            }
        }
        let imported = import(&path, &current).unwrap();
        assert!(!imported.matched.contains_key(old));
        #[cfg(windows)]
        {
            assert_eq!(imported.skipped, 0);
            assert!(imported.matched[MOVIE].is_watched());
            current
                .entries
                .insert(old.into(), current.entries[MOVIE].clone());
            assert!(import(&path, &current).unwrap_err().contains("ambiguous"));
        }
        #[cfg(not(windows))]
        {
            assert_eq!(imported.skipped, 1);
            assert!(!imported.matched.contains_key(MOVIE));
        }
    }

    #[test]
    fn an_alias_requires_identical_file_objects_and_two_resolvable_names() {
        let scratch = Scratch::new();
        let current = scratch.live_library();
        let root = Path::new(&current.library_root);
        let alias = "alias.mkv";
        assert!(!same_video(root, alias, MOVIE));
        assert!(!same_video(root, alias, "unknown.mkv"));
        fs::copy(root.join(MOVIE), root.join(alias)).unwrap();
        assert!(!same_video(root, alias, MOVIE));
        fs::remove_file(root.join(alias)).unwrap();
        fs::hard_link(root.join(MOVIE), root.join(alias)).unwrap();
        assert!(same_video(root, alias, MOVIE));
    }

    #[test]
    fn imports_only_current_matches_and_keeps_live_file_facts() {
        let scratch = Scratch::new();
        let path = scratch.path();
        let mut current = scratch.live_library();
        let mut backup = current.clone();
        let movie = backup.entries.get_mut(MOVIE).unwrap();
        movie.set_file_path("other/file.mkv".into());
        movie.set_raw_filename("other.mkv".into());
        let mut extra = movie.clone();
        extra.set_raw_filename("extra.mkv".into());
        backup.entries.insert("extra.mkv".into(), extra);
        export(&path, &backup).unwrap();
        let movie = current.entries.get_mut(MOVIE).unwrap();
        movie.set_watched(false);
        current
            .entries
            .insert("new.mkv".into(), current.entries[SHOW].clone());
        let changed = current.entries.get_mut(SHOW).unwrap();
        changed.set_watched(true);
        changed.set_fingerprint(FileFingerprint {
            size_bytes: 32,
            modified_unix_secs: 42,
            modified_subsec_nanos: 0,
            object: None,
        });
        current.reindex_series();
        let imported = import(&path, &current).unwrap();
        assert!(!current.entries[MOVIE].is_watched());
        current.entries.get_mut(MOVIE).unwrap().set_watched(true);
        assert_eq!(imported.matched.len(), 1);
        assert_eq!(imported.matched[MOVIE], current.entries[MOVIE]);
        assert_eq!(imported.skipped, 2);
        current
            .entries
            .get_mut(MOVIE)
            .unwrap()
            .set_fingerprint(FileFingerprint::default());
        assert!(import(&path, &current).is_err());
    }

    #[test]
    fn failed_import_probes_never_move_a_revision_to_the_next_candidate() {
        for workers in [1, 2, crate::Core::resources::MAX_WORKERS] {
            let mut pace = parallel::Pace::for_batches(workers);
            for n in [0, 1, 31, 32, 47, 48, RECORD_BATCH, 9] {
                let probes = (0..n).map(|_| AtomicBool::new(false)).collect::<Vec<_>>();
                let rows = (0..n).rev().collect::<Vec<_>>();
                let checked = read_candidates(&mut pace, rows, |&i| {
                    assert!(!probes[i].swap(true, Ordering::Relaxed));
                    (i % 4 != 0).then_some(i + 100)
                });
                let expected = (0..n).rev().filter(|i| i % 4 != 0).map(|i| (i, i + 100));
                assert!(checked.eq(expected));
                assert!(probes.iter().all(|p| p.load(Ordering::Relaxed)));
            }
        }
    }

    #[test]
    fn import_rechecks_sparse_matches_after_an_entire_batch_of_skipped_rows() {
        let scratch = Scratch::new();
        let mut current = scratch.live_library();
        let mut backup = current.clone();
        let mut stale = backup.entries[MOVIE].clone();
        stale.set_fingerprint(FileFingerprint::default());
        for i in 0..RECORD_BATCH {
            let key = format!("00 {i:04}.mkv");
            backup.entries.insert(key.clone(), stale.clone());
            if i % 2 == 0 {
                current.entries.insert(key, stale.clone());
            }
        }
        let reversed = scratch.0.join("reversed.axn2");
        fs::write(&reversed, reversed_document(&backup)).unwrap();
        let readable = scratch.path();
        export(&readable, &backup).unwrap();
        current.entries.get_mut(MOVIE).unwrap().set_watched(false);
        for path in [readable, reversed] {
            let result = import(&path, &current).unwrap();
            assert_eq!(result.skipped, RECORD_BATCH);
            assert_eq!(result.matched.len(), 2);
            assert_eq!(result.matched[MOVIE], backup.entries[MOVIE]);
            assert_eq!(result.matched[SHOW], backup.entries[SHOW]);
        }
    }

    #[test]
    fn import_checks_conflicts_across_batches_and_preserves_other_rows() {
        let scratch = Scratch::new();
        let mut current = scratch.live_library();
        let root = Path::new(&current.library_root);
        let template = current.entries[MOVIE].clone();
        current.entries.clear();
        for index in 0..(RECORD_BATCH + 3) {
            let key = format!("Film {index:04}.mkv");
            let path = root.join(&key);
            fs::write(&path, key.as_bytes()).unwrap();
            let mut movie = template.clone();
            movie.set_raw_filename(key.clone());
            movie.set_file_path(path.to_str().unwrap().to_owned());
            movie.set_fingerprint(compute_fingerprint(&path).unwrap());
            movie.set_watched(index % 2 == 0);
            current.entries.insert(key, movie);
        }
        let mut backup = current.clone();
        let mut expected = current.entries.clone();
        for row in current.entries.values_mut() {
            row.set_watched(false);
        }
        // The first candidate points at a sibling listed only at the end
        // of the export. A later candidate points back into the first batch.
        let first = "Film 0000.mkv";
        let last = format!("Film {RECORD_BATCH:04}.mkv");
        let extra = "Zebra.mkv";
        let mut other = template;
        other.set_raw_filename(extra.into());
        other.set_file_path(root.join(extra).to_str().unwrap().to_owned());
        backup.entries.insert(extra.into(), other);
        backup
            .entries
            .get_mut(first)
            .unwrap()
            .set_raw_filename(extra.into());
        backup
            .entries
            .get_mut(&last)
            .unwrap()
            .set_file_path(root.join("Film 0001.mkv").to_str().unwrap().to_owned());
        expected.remove(first);
        expected.remove(&last);
        let readable = scratch.path();
        export(&readable, &backup).unwrap();
        let reversed = scratch.0.join("reversed.axn2");
        fs::write(&reversed, reversed_document(&backup)).unwrap();
        for path in [readable, reversed] {
            let imported = import(&path, &current).unwrap();
            assert_eq!(imported.skipped, 3);
            assert_eq!(imported.matched, expected);
        }
    }

    #[test]
    fn shuffled_import_keeps_live_paths_and_watched_marks_together_across_batches() {
        let scratch = Scratch::new();
        let mut current = scratch.live_library();
        let root = Path::new(&current.library_root);
        let template = current.entries.remove(MOVIE).unwrap();
        current.entries.clear();
        for i in 0..RECORD_BATCH + 7 {
            let key = format!("Video {i:04}.mkv");
            let path = root.join(&key);
            fs::write(&path, key.as_bytes()).unwrap();
            let mut row = template.clone();
            row.set_raw_filename(key.clone());
            row.set_file_path(path.to_str().unwrap().to_owned());
            row.set_fingerprint(compute_fingerprint(&path).unwrap());
            row.set_watched(i % 3 == 1);
            current.entries.insert(key, row);
        }
        let expected = current.entries.clone();
        let mut backup = current.clone();
        for (i, row) in backup.entries.values_mut().enumerate() {
            if i % 2 == 0 {
                row.set_raw_filename(format!("Old {i}.mkv"));
                row.set_file_path(format!("old/Old {i}.mkv"));
            }
        }
        for row in current.entries.values_mut() {
            row.set_watched(false);
        }
        let mut videos: Vec<_> = backup.entries.iter().rev().collect();
        videos.rotate_left(13);
        let text = library_text(
            &backup.library_root,
            &backup.root_identity,
            videos.into_iter(),
            &EXPORT_COMMENT,
        )
        .unwrap();
        let path = scratch.path();
        fs::write(&path, text).unwrap();
        let restored = import(&path, &current).unwrap();
        assert_eq!(restored.skipped, 0);
        assert_eq!(restored.matched, expected);
        assert!(current.entries.values().all(|row| !row.is_watched()));
    }

    #[test]
    fn each_import_batch_keeps_live_identity_and_dates_and_skips_stale_files() {
        let scratch = Scratch::new();
        let mut current = scratch.live_library();
        let root = Path::new(&current.library_root);
        let template = current.entries.remove(MOVIE).unwrap();
        current.entries.clear();
        let mut backup = current.clone();
        let mut expected = BTreeMap::new();
        for i in 0..=RECORD_BATCH + 16 {
            let key = format!("Été {i:04}.mkv");
            let video = root.join(&key);
            fs::write(&video, key.as_bytes()).unwrap();
            let mut live = template.clone();
            live.set_raw_filename(key.clone());
            live.set_file_path(video.to_str().unwrap().to_owned());
            live.set_fingerprint(compute_fingerprint(&video).unwrap());
            live.set_watched(false);
            live.set_added_unix_secs(template.added_unix_secs() + i as u64);
            current.entries.insert(key.clone(), live.clone());
            live.set_watched(true);
            let mut exported = live.clone();
            exported.set_added_unix_secs(0);
            let mut stamp = *live.fingerprint();
            stamp.object = None;
            exported.set_fingerprint(stamp);
            backup.entries.insert(key.clone(), exported);
            if i == 0 || i == RECORD_BATCH || i == RECORD_BATCH + 16 {
                fs::remove_file(&video).unwrap();
            } else if i == 31 || i == RECORD_BATCH - 1 {
                fs::write(&video, b"replacement").unwrap();
            } else {
                expected.insert(key, live);
            }
        }
        let readable = scratch.path();
        export(&readable, &backup).unwrap();
        let reversed = scratch.0.join("reversed.axn2");
        fs::write(&reversed, reversed_document(&backup)).unwrap();
        for path in [readable, reversed] {
            let result = import(&path, &current).unwrap();
            assert_eq!(result.skipped, 5);
            assert_eq!(result.matched, expected);
            assert!(current.entries.values().all(|record| !record.is_watched()));
        }
    }

    #[test]
    fn embedded_video_keys_keep_platform_spelling_and_reject_parent_steps() {
        let root = catalog_folder_key(Path::new("Archive"));
        let key = |name: &str| embedded_video_key(Path::new(name), &root);
        let expected = Some(catalog_folder_key(Path::new("Fern/A.mkv")));
        assert_eq!(key("Archive/Fern//./A.mkv"), expected);
        assert_eq!(key("./Archive/Fern/A.mkv"), expected);
        assert_eq!(key("./Fern/A.mkv"), expected);
        assert_eq!(key("Archive/Fern/../A.mkv"), None);
        #[cfg(windows)]
        assert_eq!(key(r"ARCHIVE\.\fern\A.MKV"), key("Fern/a.mkv"));
        #[cfg(not(windows))]
        {
            assert_ne!(key(r"Fern\A.mkv"), key("Fern/A.mkv"));
            assert_ne!(key("fern/a.mkv"), key("Fern/A.mkv"));
        }
    }

    fn add_episode(catalog: &mut AxonDirectoryCatalog, key: &str, number: u32) {
        let path = library_path(Path::new(&catalog.library_root), key);
        fs::write(&path, key.as_bytes()).unwrap();
        let mut row = catalog.entries[SHOW].clone();
        row.set_file_path(path.to_str().unwrap().into());
        row.set_raw_filename(path.file_name().unwrap().to_str().unwrap().into());
        row.set_fingerprint(compute_fingerprint(&path).unwrap());
        row.set_watched(true);
        let AxonCatalogRecord::TvSeriesEpisode { episode_number, .. } = &mut row else {
            panic!()
        };
        *episode_number = number;
        catalog.entries.insert(key.into(), row);
    }

    #[test]
    fn conflicting_old_shelves_resolve_in_episode_order_and_rejected_rows_stay_skipped() {
        let scratch = Scratch::new();
        let mut current = scratch.live_library();
        let second = "Fern/Another copy.mkv";
        let third = "Fern/Fern.S01E03.mkv";
        add_episode(&mut current, second, 2);
        add_episode(&mut current, third, 3);
        let mut backup = current.clone();
        backup
            .entries
            .get_mut(SHOW)
            .unwrap()
            .set_shelf_genre("Mystery".into());
        backup
            .entries
            .get_mut(second)
            .unwrap()
            .set_shelf_genre("Drama".into());
        backup
            .entries
            .get_mut(third)
            .unwrap()
            .set_fingerprint(FileFingerprint::default());
        export(&scratch.path(), &backup).unwrap();
        let remake = "Fern/Fern.2026.S01E01.mkv";
        add_episode(&mut current, remake, 1);
        if let AxonCatalogRecord::TvSeriesEpisode { year_display, .. } =
            current.entries.get_mut(remake).unwrap()
        {
            *year_display = "2026".into();
        }
        let restored = import(&scratch.path(), &current).unwrap();
        assert_eq!((restored.direct_matches, restored.skipped), (3, 1));
        assert_eq!(restored.matched[SHOW].shelf_genre(), "Mystery");
        assert_eq!(restored.matched[second].shelf_genre(), "Mystery");
        assert!(!restored.matched.contains_key(third));
        assert!(!restored.matched.contains_key(remake));
    }

    #[test]
    fn an_automatic_shelf_reset_follows_only_readable_new_siblings() {
        let scratch = Scratch::new();
        let mut current = scratch.live_library();
        export(&scratch.path(), &current).unwrap();
        let next = "Fern/Fern.S01E02.mkv";
        let missing = "Fern/Fern.S01E03.mkv";
        add_episode(&mut current, next, 2);
        add_episode(&mut current, missing, 3);
        fs::remove_file(library_path(Path::new(&current.library_root), missing)).unwrap();
        for key in [SHOW, next, missing] {
            current
                .entries
                .get_mut(key)
                .unwrap()
                .set_shelf_genre("Drama".into());
        }
        let restored = import(&scratch.path(), &current).unwrap();
        assert_eq!((restored.direct_matches, restored.skipped), (2, 0));
        assert!(restored.matched[SHOW].shelf_genre().is_empty());
        assert!(restored.matched[next].shelf_genre().is_empty());
        assert!(!restored.matched.contains_key(missing));
    }

    #[test]
    fn imported_genre_only_changes_the_shelf_of_a_new_episode() {
        let scratch = Scratch::new();
        let mut live = scratch.live_library();
        let mut backup = live.clone();
        backup.entries.retain(|k, _| k == SHOW);
        backup
            .entries
            .get_mut(SHOW)
            .unwrap()
            .set_shelf_genre("Mystery".into());
        export(&scratch.path(), &backup).unwrap();
        let next = "Fern/Fern.S01E02.mkv";
        let extra = "Fern/Fern.S01E03-trailer.mkv";
        add_episode(&mut live, next, 2);
        add_episode(&mut live, extra, 3);
        let result = import(&scratch.path(), &live).unwrap();
        assert_eq!(
            (
                result.direct_matches,
                result.skipped,
                result.added,
                result.cleared
            ),
            (1, 0, 0, 0)
        );
        for key in [next, extra] {
            let mut expected = live.entries[key].clone();
            expected.set_shelf_genre("Mystery".into());
            assert_eq!(result.matched[key], expected);
        }
        live.entries.extend(result.matched);
        let repeated = import(&scratch.path(), &live).unwrap();
        assert_eq!(repeated.matched.len(), 1);
    }

    #[test]
    fn inherited_shelves_exclude_replaced_files_and_rejected_paths() {
        let scratch = Scratch::new();
        let mut live = scratch.live_library();
        let rejected = "Fern/Fern.S01E02.mkv";
        let replaced = "Fern/Fern.S01E03.mkv";
        let verified = "Fern/Fern.S01E04.mkv";
        add_episode(&mut live, rejected, 2);
        let mut backup = live.clone();
        backup.entries.remove(MOVIE);
        backup
            .entries
            .get_mut(SHOW)
            .unwrap()
            .set_shelf_genre("Mystery".into());
        backup
            .entries
            .get_mut(rejected)
            .unwrap()
            .set_file_path(SHOW.into());
        export(&scratch.path(), &backup).unwrap();
        add_episode(&mut live, replaced, 3);
        add_episode(&mut live, verified, 4);
        fs::write(
            library_path(Path::new(&live.library_root), replaced),
            b"replacement",
        )
        .unwrap();
        let restored = import(&scratch.path(), &live).unwrap();
        assert_eq!(
            (
                restored.direct_matches,
                restored.skipped,
                restored.conflicts
            ),
            (1, 1, 1)
        );
        assert_eq!(restored.matched.len(), 2);
        assert_eq!(restored.matched[verified].shelf_genre(), "Mystery");
        assert!(restored.matched[verified].is_watched());
        assert!(!restored.matched.contains_key(rejected));
        assert!(!restored.matched.contains_key(replaced));
    }
    #[test]
    fn conflicting_paths_are_counted_without_disclosing_filenames() {
        let scratch = Scratch::new();
        let live = scratch.live_library();
        let mut backup = live.clone();
        backup
            .entries
            .get_mut(MOVIE)
            .unwrap()
            .set_file_path(SHOW.into());
        backup
            .entries
            .get_mut(SHOW)
            .unwrap()
            .set_file_path(MOVIE.into());
        let path = scratch.path();
        export(&path, &backup).unwrap();
        let reason = import(&path, &live).unwrap_err();
        assert!(reason.contains("2 skipped (2 path conflicts)."), "{reason}");
        assert!(!reason.contains(SHOW) && !reason.contains(MOVIE));
        assert_eq!(
            skipped_summary(6, 2, 1),
            "6 skipped (2 not in library, 1 path conflict, 3 unverified)."
        );
    }

    #[test]
    fn import_counts_only_verified_watched_transitions() {
        let scratch = Scratch::new();
        let mut live = scratch.live_library();
        let mut backup = live.clone();
        backup.entries.get_mut(MOVIE).unwrap().set_watched(false);
        backup.entries.get_mut(SHOW).unwrap().set_watched(true);
        let path = scratch.path();
        export(&path, &backup).unwrap();
        let first = import(&path, &live).unwrap();
        assert_eq!((first.added, first.cleared, first.skipped), (1, 1, 0));
        live.entries = first.matched;
        let repeat = import(&path, &live).unwrap();
        assert_eq!((repeat.added, repeat.cleared, repeat.skipped), (0, 0, 0));
        live.entries.remove(MOVIE);
        fs::remove_file(library_path(Path::new(&live.library_root), SHOW)).unwrap();
        let msg = import(&path, &live).unwrap_err();
        assert!(
            msg.contains("2 skipped (1 not in library, 1 unverified)."),
            "{msg}"
        );
    }
    #[test]
    fn parent_steps_cannot_reassign_an_episodes_watched_mark() {
        let scratch = Scratch::new();
        let live = scratch.live_library();
        let mut backup = live.clone();
        let episode = backup.entries.get_mut(SHOW).unwrap();
        episode.set_watched(true);
        episode.set_file_path("Fern/Season/../Fern.S01E01.mkv".into());
        let path = scratch.path();
        export(&path, &backup).unwrap();
        let restored = import(&path, &live).unwrap();
        assert_eq!(
            (restored.skipped, restored.absent, restored.conflicts),
            (1, 0, 1)
        );
        assert!(restored.matched.contains_key(MOVIE));
        assert!(!restored.matched.contains_key(SHOW));
        assert!(!live.entries[SHOW].is_watched());
    }

    #[test]
    fn a_path_in_the_filename_field_cannot_redirect_watched_history() {
        let scratch = Scratch::new();
        let mut live = scratch.live_library();
        let next = "Fern/Fern.S01E02.mkv";
        add_episode(&mut live, next, 2);
        let full = live.entries[next].file_path().to_owned();
        for (i, name) in [
            next,
            &full,
            "./Fern//./Fern.S01E02.mkv",
            "Fern/../Fern/Fern.S01E02.mkv",
        ]
        .into_iter()
        .enumerate()
        {
            let mut backup = live.clone();
            backup.entries.remove(next);
            let episode = backup.entries.get_mut(SHOW).unwrap();
            episode.set_raw_filename(name.into());
            episode.set_file_path(String::new());
            episode.set_watched(true);
            let path = scratch.0.join(format!("saved-name-{i}.axn2"));
            export(&path, &backup).unwrap();
            let restored = import(&path, &live).unwrap();
            assert_eq!(
                (
                    restored.direct_matches,
                    restored.skipped,
                    restored.conflicts
                ),
                (1, 1, 1),
                "{name}"
            );
            assert!(restored.matched.contains_key(MOVIE));
            assert!(!restored.matched.contains_key(SHOW));
            assert!(!live.entries[SHOW].is_watched());
        }
    }

    #[test]
    fn an_explicit_filename_path_checks_the_entire_backup_and_keeps_legitimate_names() {
        let scratch = Scratch::new();
        let live = scratch.live_library();
        let absent = "Another Season/Fern.S01E01.mkv";
        let mut backup = live.clone();
        let mut other = live.entries[SHOW].clone();
        other.set_file_path(absent.into());
        backup.entries.insert(absent.into(), other);
        for (i, name) in [
            SHOW,
            live.entries[SHOW].file_path(),
            "./Fern.S01E01.mkv",
            "Missing Season/Fern.S01E01.mkv",
            absent,
        ]
        .into_iter()
        .enumerate()
        {
            let row = backup.entries.get_mut(SHOW).unwrap();
            row.set_raw_filename(name.into());
            row.set_watched(true);
            let path = scratch.0.join(format!("other-season-{i}.axn2"));
            export(&path, &backup).unwrap();
            let restored = import(&path, &live).unwrap();
            assert_eq!(restored.absent, 1);
            if name == absent {
                assert_eq!((restored.conflicts, restored.skipped), (1, 2));
                assert!(!restored.matched.contains_key(SHOW));
            } else {
                assert_eq!((restored.conflicts, restored.skipped), (0, 1));
                assert!(restored.matched[SHOW].is_watched());
                assert_eq!(
                    restored.matched[SHOW].raw_filename(),
                    live.entries[SHOW].raw_filename()
                );
            }
        }
    }

    #[test]
    fn a_shortened_backup_name_cannot_link_unrelated_episode_folders() {
        let scratch = Scratch::new();
        let live = scratch.live_library();
        let mut backup = live.clone();
        let episode = backup.entries.get_mut(SHOW).unwrap();
        episode.set_watched(true);
        episode.set_file_path("./Episode.mkv".into());
        episode.set_raw_filename(String::new());
        let mut other = episode.clone();
        other.set_file_path("Another Season/Episode.mkv".into());
        backup
            .entries
            .insert("Another Season/Episode.mkv".into(), other);
        let path = scratch.path();
        export(&path, &backup).unwrap();
        let restored = import(&path, &live).unwrap();
        assert_eq!(restored.skipped, 1);
        assert!(restored.matched[SHOW].is_watched());
        assert_eq!(
            restored.matched[SHOW].file_path(),
            live.entries[SHOW].file_path()
        );
    }

    #[test]
    fn transposed_export_keys_cannot_swap_watched_history_between_equal_content_stamps() {
        let scratch = Scratch::new();
        let mut live = scratch.live_library();
        let second = "Fern/Fern.S01E02.mkv";
        let second_path = library_path(Path::new(&live.library_root), second);
        fs::write(&second_path, second.as_bytes()).unwrap();
        let mut row = live.entries[SHOW].clone();
        row.set_file_path(second_path.to_str().unwrap().to_owned());
        row.set_raw_filename("Fern.S01E02.mkv".into());
        row.set_watched(true);
        let AxonCatalogRecord::TvSeriesEpisode { episode_number, .. } = &mut row else {
            panic!()
        };
        *episode_number = 2;
        live.entries.insert(second.into(), row);
        let fixed = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1760000000);
        for key in [SHOW, second] {
            let file = library_path(Path::new(&live.library_root), key);
            File::options()
                .write(true)
                .open(&file)
                .unwrap()
                .set_modified(fixed)
                .unwrap();
            live.entries
                .get_mut(key)
                .unwrap()
                .set_fingerprint(compute_fingerprint(&file).unwrap());
        }
        let mut backup = live.clone();
        for row in backup.entries.values_mut() {
            row.set_fingerprint(row.fingerprint().content_stamp());
        }
        assert_eq!(
            backup.entries[SHOW].fingerprint(),
            backup.entries[second].fingerprint()
        );
        let intact = scratch.path();
        export(&intact, &backup).unwrap();
        let restored = import(&intact, &live).unwrap();
        assert!(!restored.matched[SHOW].is_watched());
        assert!(restored.matched[second].is_watched());
        let first = backup.entries.remove(SHOW).unwrap();
        let other = backup.entries.insert(second.into(), first).unwrap();
        backup.entries.insert(SHOW.into(), other);
        let crossed = scratch.0.join("crossed.axn2");
        export(&crossed, &backup).unwrap();
        let reversed = scratch.0.join("reversed.axn2");
        fs::write(&reversed, reversed_document(&backup)).unwrap();
        // A missing filename leaves the saved path as the only evidence.
        // It still identifies the other row when written with ./ or //.
        let mut aliases = backup.clone();
        for (key, other) in [(SHOW, second), (second, SHOW)] {
            let row = aliases.entries.get_mut(key).unwrap();
            row.set_raw_filename(String::new());
            row.set_file_path(format!("./{}", other.replace('/', "//./")));
        }
        // A shortened path may carry just the other episode's basename,
        // even when the separate filename field is empty.
        let mut leaves = aliases.clone();
        let mut dotted = aliases.clone();
        for (key, other) in [(SHOW, second), (second, SHOW)] {
            let name = other.rsplit('/').next().unwrap();
            leaves
                .entries
                .get_mut(key)
                .unwrap()
                .set_file_path(format!("./{name}"));
            let row = dotted.entries.get_mut(key).unwrap();
            row.set_file_path(String::new());
            row.set_raw_filename(format!("./{name}"));
        }
        let leaf_paths = scratch.0.join("crossed-leaves.axn2");
        export(&leaf_paths, &leaves).unwrap();
        let dotted_names = scratch.0.join("crossed-dotted.axn2");
        export(&dotted_names, &dotted).unwrap();
        let alias_paths = scratch.0.join("crossed-paths.axn2");
        export(&alias_paths, &aliases).unwrap();
        let reversed_paths = scratch.0.join("reversed-paths.axn2");
        fs::write(&reversed_paths, reversed_document(&aliases)).unwrap();
        // Even when an editor removes the absolute paths, the saved leaf
        // names still identify the other episode in this folder.
        for key in [SHOW, second] {
            backup
                .entries
                .get_mut(key)
                .unwrap()
                .set_file_path(String::new());
        }
        let names_only = scratch.0.join("crossed-names.axn2");
        export(&names_only, &backup).unwrap();
        let reversed_names = scratch.0.join("reversed-names.axn2");
        fs::write(&reversed_names, reversed_document(&backup)).unwrap();
        for path in [
            &crossed,
            &reversed,
            &alias_paths,
            &reversed_paths,
            &names_only,
            &reversed_names,
            &leaf_paths,
            &dotted_names,
        ] {
            let restored = import(path, &live).unwrap();
            assert_eq!(restored.skipped, 2);
            assert!(restored.matched.contains_key(MOVIE));
            assert_eq!(restored.matched.len(), 1);
            // The other episode may have disappeared before the rescan.
            // Check both orders in the export, including a later missing row.
            for removed in [SHOW, second] {
                let mut remaining = live.clone();
                remaining.entries.remove(removed);
                let valid = import(&intact, &remaining).unwrap();
                assert_eq!(valid.skipped, 1);
                assert_eq!(valid.matched, remaining.entries);
                let restored = import(path, &remaining).unwrap();
                assert_eq!(restored.skipped, 2, "{removed}");
                assert_eq!(restored.matched.len(), 1);
                assert!(restored.matched.contains_key(MOVIE));
            }
        }
    }

    #[test]
    fn stale_rows_are_skipped_even_if_the_export_and_catalogue_still_agree() {
        let scratch = Scratch::new();
        let current = scratch.live_library();
        let root = Path::new(&current.library_root);
        let path = scratch.path();
        export(&path, &current).unwrap();
        fs::rename(root.join(MOVIE), scratch.0.join("original.mkv")).unwrap();
        fs::write(root.join(MOVIE), b"different length").unwrap();
        let imported = import(&path, &current).unwrap();
        assert_eq!(imported.skipped, 1);
        assert_eq!(imported.matched.len(), 1);
        assert_eq!(imported.matched[SHOW], current.entries[SHOW]);
        fs::remove_file(root.join(SHOW)).unwrap();
        assert!(import(&path, &current).is_err());
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn readable_metadata_alone_does_not_qualify_a_video_for_import() {
        let scratch = Scratch::new();
        let current = scratch.live_library();
        let path = scratch.path();
        export(&path, &current).unwrap();
        let movie = Path::new(&current.library_root).join(MOVIE);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&movie, fs::Permissions::from_mode(0o000)).unwrap();
            // A privileged process may still be allowed to read the file.
            if File::open(&movie).is_ok() {
                return;
            }
        }
        #[cfg(windows)]
        let _exclusive = {
            use std::os::windows::fs::OpenOptionsExt;
            File::options()
                .read(true)
                .share_mode(0)
                .open(&movie)
                .unwrap()
        };
        assert!(movie.metadata().is_ok());
        assert!(File::open(&movie).is_err());
        let imported = import(&path, &current).unwrap();
        assert_eq!(imported.skipped, 1);
        assert_eq!(imported.matched.len(), 1);
        assert_eq!(imported.matched[SHOW], current.entries[SHOW]);
    }

    #[test]
    fn an_unverified_offline_or_replaced_root_cannot_receive_an_import() {
        let scratch = Scratch::new();
        let mut current = scratch.live_library();
        let path = scratch.path();
        let identity = std::mem::take(&mut current.root_identity);
        let unverified = scratch.0.join("unverified.axn2");
        assert!(
            export(&unverified, &current)
                .unwrap_err()
                .contains("Rescan")
        );
        assert!(!unverified.exists());
        // Even a hand-written document with the same empty identity must fail.
        write_document(&mut File::create(&unverified).unwrap(), &current).unwrap();
        assert!(
            import(&unverified, &current)
                .unwrap_err()
                .contains("Rescan")
        );
        current.root_identity = identity;
        export(&path, &current).unwrap();
        let root = Path::new(&current.library_root);
        let old_root = scratch.0.join("previous");
        fs::rename(root, &old_root).unwrap();
        assert!(import(&path, &current).is_err());
        fs::create_dir(root).unwrap();
        // Moving the same objects back keeps every file fingerprint intact.
        for item in [MOVIE, "Fern"] {
            fs::rename(old_root.join(item), root.join(item)).unwrap();
        }
        assert_ne!(
            media_identity::root_id(root).unwrap(),
            current.root_identity
        );
        assert!(import(&path, &current).is_err());
    }

    #[test]
    fn repeated_document_headers_cannot_precede_video_nodes() {
        let current = library();
        for child in ["movie{", "episode{"] {
            let edited = SAMPLE.replacen(child, &format!("{HEADER} {child}"), 1);
            assert!(read_document(edited.as_bytes(), &current, |_, _| Ok(())).is_err());
        }
    }

    #[test]
    fn exchange_accepts_one_initial_bom_and_only_axon_whitespace() {
        let scratch = Scratch::new();
        let current = scratch.live_library();
        let path = scratch.path();
        export(&path, &current).unwrap();
        let readable = fs::read_to_string(&path).unwrap();
        fs::write(&path, format!("\u{feff}{}", readable.replace('\n', "\r\n"))).unwrap();
        assert_eq!(import(&path, &current).unwrap().matched.len(), 2);
        for malformed in [
            format!("\u{feff}\u{feff}{readable}"),
            format!(" \u{feff}{readable}"),
            readable.replacen("  movie{", "\u{a0}movie{", 1),
            format!("{}\u{b}\n", readable.trim_end()),
        ] {
            fs::write(&path, malformed).unwrap();
            assert!(import(&path, &current).is_err());
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_link_cannot_redirect_a_match_outside_the_library() {
        let scratch = Scratch::new();
        let current = scratch.live_library();
        let path = scratch.path();
        export(&path, &current).unwrap();
        let movie = Path::new(&current.library_root).join(MOVIE);
        let outside = scratch.0.join(MOVIE);
        fs::rename(&movie, &outside).unwrap();
        std::os::unix::fs::symlink(&outside, &movie).unwrap();
        assert_eq!(
            compute_fingerprint(&movie).as_ref(),
            Some(current.entries[MOVIE].fingerprint())
        );
        let imported = import(&path, &current).unwrap();
        assert_eq!(imported.skipped, 1);
        assert!(!imported.matched.contains_key(MOVIE));
    }

    #[test]
    fn an_invalid_or_unrelated_export_is_rejected_as_a_whole() {
        let scratch = Scratch::new();
        let path = scratch.path();
        let current = library();
        for text in [
            SAMPLE.replace("schema:        1", "schema:        2"),
            SAMPLE.replace("path:          \"Archive\"", "path:          \"Other\""),
            SAMPLE.replace("root_identity: \"example\"", "root_identity: \"other\""),
            SAMPLE.replace(SHOW, MOVIE),
            SAMPLE.replace(SHOW, "../other.mkv"),
            SAMPLE.replace("watched:          false", "watched:          \"no\""),
            SAMPLE.replace("episode_number:   1", "episode_number:   1\n    extra: 42"),
            SAMPLE.replace("modified:   ^2026-10-01T08:00:00Z", "modified:   \"2026\""),
            SAMPLE.replace(
                "modified:   ^2026-10-01T08:00:00Z",
                "modified:   1790841600\n      modified_subsec_nanos: 1000000000",
            ),
            SAMPLE.replace("    details{", "    notes{ text: \"\" }\n    details{"),
            SAMPLE.replace("kinochest/library{", "kinochest/catalog{"),
            SAMPLE.trim_end_matches("}\n").to_owned(),
            format!("{SAMPLE}unexpected\n"),
            "axon{edition:\"2026\"}\nkinochest/catalog{schema:3}\n".into(),
        ] {
            fs::write(&path, text).unwrap();
            assert!(read_document(File::open(&path).unwrap(), &current, |_, _| Ok(())).is_err());
        }
        assert_eq!(current, library());
    }

    #[test]
    fn a_replaced_source_or_video_is_detected_even_with_the_same_timestamp() {
        fn replace(path: &Path) {
            let old = path.with_extension("previous");
            let stamp = fs::metadata(path).unwrap().modified().unwrap();
            fs::rename(path, &old).unwrap();
            fs::copy(&old, path).unwrap();
            File::options()
                .write(true)
                .open(path)
                .unwrap()
                .set_modified(stamp)
                .unwrap();
        }
        let scratch = Scratch::new();
        let current = scratch.live_library();
        let path = scratch.path();
        export(&path, &current).unwrap();
        let source = Revision::capture(&path).unwrap();
        replace(&path);
        assert!(!source.unchanged(&path));
        let root = Path::new(&current.library_root);
        let record = &current.entries[MOVIE];
        let before = Revision::video(root, MOVIE, record).unwrap();
        replace(&root.join(MOVIE));
        let after = Revision::video(root, MOVIE, record);
        assert!(after.as_ref() != Some(&before));
    }

    #[test]
    fn import_refuses_a_different_stream_even_when_size_and_timestamp_match() {
        let scratch = Scratch::new();
        let current = scratch.live_library();
        let path = scratch.path();
        export(&path, &current).unwrap();
        let original = Revision::capture(&path).unwrap();
        let other = scratch.0.join("other.axn2");
        fs::copy(&path, &other).unwrap();
        File::options()
            .write(true)
            .open(&other)
            .unwrap()
            .set_modified(original.modified)
            .unwrap();
        let replacement = Revision::capture(&other).unwrap();
        assert_eq!(original.modified, replacement.modified);
        assert_eq!(original.len, replacement.len);
        assert!(original.open_document(&other).is_err());
        assert!(original.open_document(&path).is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn a_fifo_substituted_after_selection_does_not_wait_for_a_writer() {
        use std::os::unix::ffi::OsStrExt;
        use std::time::Duration;
        let scratch = Scratch::new();
        let path = scratch.path();
        export(&path, &library()).unwrap();
        let original = Revision::capture(&path).unwrap();
        fs::remove_file(&path).unwrap();
        let name = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
        // SAFETY: name is a live, NUL-terminated path in the test directory.
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        let (send, receive) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            let rejected = original.open_document(&path).is_err()
                && crate::Core::signature::read_video_signature(&path).is_err();
            let _ = send.send(rejected);
        });
        assert_eq!(receive.recv_timeout(Duration::from_secs(5)), Ok(true));
        worker.join().unwrap();
    }

    #[test]
    fn restoring_a_backup_skips_a_replacement_even_before_the_next_rescan() {
        let scratch = Scratch::new();
        let mut current = scratch.live_library();
        let root = Path::new(&current.library_root);
        let path = root.join(MOVIE);
        let old = root.join("old.mkv");
        let stamp = fs::metadata(&path).unwrap().modified().unwrap();
        let fp = current.entries[MOVIE]
            .fingerprint()
            .with_object(Some(media_identity::object_key(&path).unwrap()));
        current.entries.get_mut(MOVIE).unwrap().set_fingerprint(fp);
        export(&scratch.path(), &current).unwrap();
        fs::rename(&path, &old).unwrap();
        fs::write(&path, vec![7; fp.size_bytes as usize]).unwrap();
        File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(stamp)
            .unwrap();
        assert_eq!(
            compute_fingerprint(&path).unwrap().content_stamp(),
            fp.content_stamp()
        );
        let imported = import(&scratch.path(), &current).unwrap();
        assert_eq!(imported.skipped, 1);
        assert_eq!(imported.matched.len(), 1);
        assert_eq!(imported.matched[SHOW], current.entries[SHOW]);
    }

    #[test]
    fn a_substituted_publication_is_rejected_and_left_untouched() {
        let scratch = Scratch::new();
        let path = scratch.path();
        let (staged, mut file) = stage(&path).unwrap();
        file.write_all(b"original").unwrap();
        let modified = file.metadata().unwrap().modified().unwrap();
        drop(file);
        let moved = scratch.0.join("original.tmp");
        let result = staged.publish_verified(&path, b"original", |tmp, destination| {
            publish(tmp, destination).unwrap();
            fs::rename(destination, &moved).unwrap();
            let mut other = File::create_new(destination).unwrap();
            other.write_all(b"switched").unwrap();
            other.set_modified(modified).unwrap();
            Ok(())
        });
        assert!(result.is_err());
        drop(staged);
        assert_eq!(fs::read(&path).unwrap(), b"switched");
        assert_eq!(fs::read(&moved).unwrap(), b"original");
    }

    #[test]
    fn only_the_content_of_a_finished_export_counts() {
        let scratch = Scratch::new();
        let path = scratch.path();
        let (staged, mut file) = stage(&path).unwrap();
        file.write_all(b"original").unwrap();
        drop(file);
        // A new name can change the number of a file on a FAT32 drive, and a network drive can
        // settle its time late. A copy has the same content, with neither.
        staged
            .publish_verified(&path, b"original", |tmp, destination| {
                fs::copy(tmp, destination).map(|_| ())
            })
            .unwrap();
        drop(staged);
        assert_eq!(fs::read(&path).unwrap(), b"original");
        assert_eq!(fs::read_dir(&scratch.0).unwrap().count(), 1);

        let (staged, mut file) = stage(&scratch.0.join("second.axn2")).unwrap();
        file.write_all(b"cut sho").unwrap();
        drop(file);
        let refused = staged.publish_verified(&path, b"cut short", |_, _| {
            panic!("an incomplete file must not get its final name")
        });
        assert!(refused.is_err());
    }

    #[test]
    fn a_destination_created_after_staging_is_never_overwritten() {
        let scratch = Scratch::new();
        let path = scratch.path();
        let (staged, file) = stage(&path).unwrap();
        drop(file);
        fs::write(&path, b"existing").unwrap();
        assert_eq!(
            staged
                .publish_verified(&path, b"", publish)
                .unwrap_err()
                .kind(),
            io::ErrorKind::AlreadyExists,
        );
        drop(staged);
        assert_eq!(fs::read(&path).unwrap(), b"existing");
        assert_eq!(fs::read_dir(&scratch.0).unwrap().count(), 1);
    }

    #[test]
    fn cleanup_does_not_delete_a_replacement_at_the_staged_path() {
        let scratch = Scratch::new();
        let (staged, _file) = stage(&scratch.path()).unwrap();
        let path = staged.path.clone();
        fs::rename(&path, scratch.0.join("moved.tmp")).unwrap();
        fs::write(&path, "unrelated").unwrap();
        assert!(!staged.owns_path());
        drop(staged);
        assert_eq!(fs::read_to_string(path).unwrap(), "unrelated");
    }

    #[test]
    fn export_reserves_the_application_settings_paths_only_in_the_app_folder() {
        let scratch = Scratch::new();
        let app = axon_store::app_dir().unwrap();
        for name in [axon_store::CONFIG_AXN2_FILE, axon_store::KEYS_AXN2_FILE] {
            assert!(
                destination(&app.join(".").join(name))
                    .unwrap_err()
                    .contains("settings")
            );
            assert!(destination(&scratch.0.join(name)).is_ok());
        }
        assert!(destination(&scratch.path().join(".")).is_err());
    }

    #[test]
    fn an_export_cannot_become_a_library_of_the_catalogue() {
        let scratch = Scratch::new();
        let app = scratch.0.canonicalize().unwrap();
        let data = app.join("data");
        let libraries = data.join(CATALOGUE_FOLDER);
        fs::create_dir_all(libraries.join("older")).unwrap();
        let chosen = |path: PathBuf| allowed_destination(&path, Ok(app.clone()));
        for folder in [
            libraries.clone(),
            libraries.join("."),
            data.join("CATALOGUE"),
        ] {
            // Windows opens the same folder under either spelling.
            let Ok(folder) = folder.canonicalize() else {
                continue;
            };
            let refused = chosen(folder.join("backup.axn2")).unwrap_err();
            assert!(refused.contains("different folder"), "{refused}");
        }
        for folder in [data, app.clone(), libraries.join("older")] {
            assert!(chosen(folder.join("backup.axn2")).is_ok());
        }
        // Not knowing where KinoChest is stands in the way of its own file names only.
        let lost = || Err(io::Error::other("gone"));
        assert!(allowed_destination(&app.join("backup.axn2"), lost()).is_ok());
        assert!(allowed_destination(&app.join("keys.axn2"), lost()).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn settings_folder_reservations_compare_directory_identity() {
        let scratch = Scratch::new();
        let app = axon_store::app_dir().unwrap();
        let alias = scratch.0.join("alias");
        std::os::unix::fs::symlink(&app, &alias).unwrap();
        assert_ne!(catalog_folder_key(&alias), catalog_folder_key(&app));
        assert!(same_settings_folder(&alias, &app).unwrap());
        assert!(!same_settings_folder(&scratch.0, &app).unwrap());
        fs::remove_file(&alias).unwrap();
        assert!(same_settings_folder(&alias, &app).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn a_changed_directory_link_cannot_redirect_the_destination() {
        use std::os::unix::fs::symlink;
        let scratch = Scratch::new();
        let first = scratch.0.join("first");
        let second = scratch.0.join("second");
        fs::create_dir(&first).unwrap();
        fs::create_dir(&second).unwrap();
        let selected = scratch.0.join("selected");
        symlink(&first, &selected).unwrap();
        let chosen = destination(&selected.join("catalogue.axn2")).unwrap();
        fs::remove_file(&selected).unwrap();
        symlink(&second, &selected).unwrap();
        export(&chosen, &library()).unwrap();
        assert!(first.join("catalogue.axn2").is_file());
        assert!(!second.join("catalogue.axn2").exists());
    }

    #[test]
    fn exports_leave_existing_files_and_failed_destinations_alone() {
        let scratch = Scratch::new();
        let path = scratch.path();
        let mut catalog = library();
        fs::write(&path, "untouched").unwrap();
        assert!(export(&path, &catalog).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), "untouched");
        assert!(export(&scratch.0.join("wrong.txt"), &catalog).is_err());
        fs::remove_file(&path).unwrap();
        catalog
            .entries
            .insert("../bad.mkv".into(), catalog.entries[MOVIE].clone());
        assert!(export(&path, &catalog).is_err());
        assert_eq!(fs::read_dir(&scratch.0).unwrap().count(), 0);
    }
}
