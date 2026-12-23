//! The live catalogue: one AXON Next document per library, laid out for people to read, in the
//! `catalogue` folder of the data folder (`data/catalogue`).
//!
//! A library's document holds the library's folder (`path`), the identity of the drive it was
//! last scanned on (`root_identity`) and a `movie` or `episode` node for every video, named by
//! the video's path inside the library (`file`). Times are AXON date-times in UTC. The document
//! is read whole when the library opens and replaced whole, through a temporary file that is
//! read back before it takes the document's place, whenever the library is saved. A save never
//! touches another library's document.
//!
//! A document is named after its library's folder and a hash of the folder's normalised path
//! (`videos-0123456789abcdef.axn2`), and it repeats the folder inside, so it is only ever read as
//! the library it was written for. The spellings Windows treats as one folder share one
//! document. A document that cannot be read is never replaced: the library reports why until
//! the file is corrected or moved out of the folder.
mod document;
mod files;
pub(crate) mod records;
#[cfg(test)]
pub(crate) mod tests;

use crate::Core::{
    axon_store::{
        self, DOCUMENT_HEADER, catalog_folder_key, new_line, spelled, write_attributes, write_node,
    },
    models::{
        AxonCatalogRecord, AxonDirectoryCatalog, FileFingerprint, PosterKind, valid_library_key,
    },
    parallel,
};
#[cfg(test)]
use document::document_options;
use document::{FormattedLibrary, LIVE_COMMENT, read_whole_document};
pub(crate) use document::{LibraryDocument, library_text, read_document, verify_save};
#[cfg(test)]
pub(crate) use files::verbatim;
#[cfg(windows)]
pub(crate) use files::wide_path;
pub(crate) use files::{NO_DOCUMENT, verify_bytes};
use files::{Stamp, read_text, replace_file, stamp_of, temp_owner, unreadable, unsaveable};
use serde::Deserialize;
use serde_axon::Value;
use serde_axon::value::{Node, NodeStyle, Temporal};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs::{self, File};
use std::io::{self, Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

/// The folder in `data` that holds the library documents.
pub const CATALOGUE_FOLDER: &str = "catalogue";

/// A library document's node: the document's type, namespaced to the app.
pub(crate) const LIBRARY_NODE: &str = "kinochest/library";

/// The layout of the library documents this release writes. A document with a newer number
/// is left alone.
const SCHEMA: u32 = 1;

const EXTENSION: &str = "axn2";

const INVALID_KEY: &str = "Invalid or duplicate video path";

const CHANGED_FILE: &str = "The video changed before its edits could be saved.";

/// The largest library document read: far beyond any real library, small enough to read whole.
const LARGEST_FILE: u64 = 1 << 30;

/// Bound temporary record buffers during conversion, even for very large libraries.
pub(crate) const RECORD_BATCH: usize = 256;

#[derive(Debug)]
pub struct LoadedCatalog {
    pub catalog: AxonDirectoryCatalog,
    pub on_disk: bool,
}

/// The worker and the retry queue share the same immutable set of edits.
type Records = BTreeMap<String, AxonCatalogRecord>;

/// Both trees have the same ordering. An amendment can only replace an
/// existing video. Read each tree once without making a merged copy.
fn snapshot_rows<'a>(
    entries: &'a Records,
    amendments: Option<&'a Records>,
) -> impl ExactSizeIterator<Item = (&'a String, &'a AxonCatalogRecord)> + Clone {
    let mut edits = amendments.into_iter().flatten().peekable();
    entries.iter().map(move |(key, record)| {
        // Poster cleanup also examines failed saves. An invalid early key
        // must not hide a later poster that a retry still needs.
        while edits.next_if(|(edited, _)| *edited < key).is_some() {}
        let current = edits
            .next_if(|(edited, _)| *edited == key)
            .map_or(record, |(_, changed)| changed);
        (key, current)
    })
}

/// A newer job includes all earlier, unacknowledged edits in its lane.
#[derive(Clone)]
pub struct CatalogUpdate {
    pub library_root: String,
    pub root_identity: String,
    pub entries: Arc<Records>,
    /// Only complete snapshots can have amendments. Consecutive edits share
    /// the immutable scan result, even while the disk worker writes it.
    pub amendments: Option<Arc<Records>>,
    pub complete: bool,
}

impl CatalogUpdate {
    pub fn full(catalog: AxonDirectoryCatalog) -> Self {
        Self {
            library_root: catalog.library_root,
            root_identity: catalog.root_identity,
            entries: Arc::new(catalog.entries),
            amendments: None,
            complete: true,
        }
    }

    pub(crate) fn same_snapshot(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.entries, &other.entries)
            && match (&self.amendments, &other.amendments) {
                (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                (None, None) => true,
                _ => false,
            }
    }

    pub(crate) fn rows(&self) -> impl ExactSizeIterator<Item = (&String, &AxonCatalogRecord)> {
        snapshot_rows(&self.entries, self.amendments.as_deref())
    }

    /// An amendment must preserve all the fields used by check_record.
    /// Never admit an insertion, a rename or a different physical file.
    pub(crate) fn check_amendments(&self) -> Result<(), String> {
        if let Some(edits) = &self.amendments {
            if !self.complete {
                return Err(CHANGED_FILE.into());
            }
            validate_edits(&self.entries, edits, false)?;
        }
        Ok(())
    }

    pub(crate) fn checked_key(&self) -> Result<String, String> {
        let folder = Path::new(&self.library_root);
        let normalized = key(folder)?;
        self.check_amendments()?;
        let mut paths = HashSet::new();
        // Fold each path and validate the stored filename together. One
        // ordered set of decisions covers aliases on opposite batch edges.
        parallel::try_project(
            self.rows(),
            128,
            |(file, record)| {
                (
                    catalog_folder_key(Path::new(file)),
                    check_record(folder, file, record),
                )
            },
            |(path, check)| {
                if !paths.insert(path) {
                    return Err(INVALID_KEY.into());
                }
                check
            },
        )?;
        Ok(normalized)
    }

    /// A failed save can still be pending when the library is reopened.
    /// Validate the entire batch before changing any of the loaded records.
    pub fn overlay(&self, catalog: &mut AxonDirectoryCatalog) -> Result<(), String> {
        if self.checked_key()? != key(Path::new(&catalog.library_root))? {
            return Err("The pending changes belong to a different library.".into());
        }
        if self.complete {
            // A completed scan can establish a new drive identity.
            catalog.entries.clone_from(&self.entries);
            if let Some(edits) = &self.amendments {
                for (key, record) in edits.iter() {
                    catalog
                        .entries
                        .get_mut(key)
                        .expect("validated amendment")
                        .clone_from(record);
                }
            }
            catalog.root_identity.clone_from(&self.root_identity);
        } else {
            if self.root_identity != catalog.root_identity {
                return Err("The library identity changed. Rescan before saving.".into());
            }
            validate_edits(&catalog.entries, &self.entries, false)?;
            catalog
                .entries
                .extend(self.entries.iter().map(|(k, v)| (k.clone(), v.clone())));
        }
        catalog.reindex_series();
        Ok(())
    }
}

/// Validate the entire patch before overlaying it. Only the writer needs
/// a count, so queued amendments can skip comparing the metadata itself.
fn validate_edits(
    entries: &Records,
    edits: &Records,
    count_changes: bool,
) -> Result<usize, String> {
    let mut count = 0;
    parallel::try_project(
        edits.iter(),
        128,
        |(key, row)| {
            let previous = entries.get(key);
            check_edit(previous, row).map(|()| count_changes && previous != Some(row))
        },
        |changed| {
            count += usize::from(changed?);
            Ok::<(), String>(())
        },
    )?;
    Ok(count)
}

/// A valid relative key by itself cannot identify a video. Verify its stored
/// path and filename too, without requiring a disconnected drive to be online.
fn check_record(folder: &Path, file: &str, record: &AxonCatalogRecord) -> Result<(), String> {
    let expected = crate::Core::models::library_path(folder, file);
    // library_path validates every component and returns an empty path
    // for an invalid key. Avoid validating those components a second time.
    if expected.as_os_str().is_empty() {
        return Err(INVALID_KEY.into());
    }
    // Path equality ignores a trailing separator or "/.". Both require
    // the last component to be a directory when the OS opens this path.
    let leaf = record.file_path().rsplit(std::path::is_separator).next();
    if matches!(leaf, None | Some("" | "." | ".."))
        || expected.file_name().and_then(|s| s.to_str()) != Some(record.raw_filename())
        || (expected.to_str() != Some(record.file_path())
            && catalog_folder_key(&expected) != catalog_folder_key(Path::new(record.file_path())))
    {
        return Err("The stored video path or filename does not match its library key.".into());
    }
    if record.fingerprint().modified_subsec_nanos >= 1_000_000_000 {
        return Err("Invalid file modification time in catalogue".into());
    }
    Ok(())
}

pub(crate) fn check_edit(
    previous: Option<&AxonCatalogRecord>,
    record: &AxonCatalogRecord,
) -> Result<(), String> {
    // Different files can have identical size and modification time. Only a
    // full scan may change the path or filename that belongs to a stored key.
    if previous.is_none_or(|old| {
        old.fingerprint() != record.fingerprint()
            || old.file_path() != record.file_path()
            || old.raw_filename() != record.raw_filename()
    }) {
        return Err(CHANGED_FILE.into());
    }
    Ok(())
}

/// A library's folder as the catalogue knows it. Path equality ignores redundant separators and
/// trailing slashes; the same spelling names the document, checks it, and keys pending saves.
fn key(folder: &Path) -> Result<String, String> {
    let normalized: PathBuf = catalog_folder_key(folder).components().collect();
    let path = normalized
        .to_str()
        .ok_or("The library path must be UTF-8")?;
    if path.is_empty() || path.contains('\0') {
        return Err("Missing or invalid library path".into());
    }
    Ok(path.to_owned())
}

/// Windows opens .AXN2 and .axn2 under the same name. Transfers and poster
/// cleanup must agree about which documents can still belong to a library.
pub(crate) fn document_name(name: &str) -> bool {
    !name.starts_with('.')
        && name
            .rsplit_once('.')
            .is_some_and(|(_, ext)| ext.eq_ignore_ascii_case(EXTENSION))
}

/// The name of the document for the library whose folder is `normalized` (see [`key`]): the
/// folder's own name, kept to its letters and digits, and a hash of the whole path.
fn file_name(normalized: &str) -> String {
    let leaf = Path::new(normalized)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default();
    let mut name = String::new();
    for c in leaf.chars().take(48) {
        if c.is_alphanumeric() {
            name.push(c);
        } else if !name.is_empty() && !name.ends_with('-') {
            name.push('-');
        }
    }
    let name = name.trim_end_matches('-');
    let name = if name.is_empty() { "library" } else { name };
    format!(
        "{name}-{:016x}.{EXTENSION}",
        crate::Core::posters::fnv1a64(normalized)
    )
}

/// The posters a library's videos show: each one's kind and URL.
fn posters_of<'a>(
    entries: impl Iterator<Item = (&'a String, &'a AxonCatalogRecord)>,
) -> BTreeSet<(PosterKind, String)> {
    let mut posters = BTreeSet::new();
    let mut previous = None;
    // Adjacent episodes often use one image across several seasons.
    // Retain that borrowed URL across windows and copy it only once per run.
    parallel::select(
        entries,
        512,
        |(_, record)| {
            let url = record.poster_url().trim();
            (!url.is_empty()).then(|| (record.poster_kind(), url))
        },
        |poster| {
            if previous != Some(poster) {
                posters.insert((poster.0, poster.1.to_owned()));
                previous = Some(poster);
            }
        },
    );
    posters
}

type Posters = Arc<BTreeSet<(PosterKind, String)>>;

/// Walk both maps once in key order. Only matching keys need a comparison
/// of the (potentially large) video records. A row removed from one end
/// and added at the other still counts as two changes.
pub(crate) fn changed_entries<'a>(
    previous: &'a Records,
    next: impl ExactSizeIterator<Item = (&'a String, &'a AxonCatalogRecord)>,
) -> usize {
    let mut old = previous.iter().peekable();
    let mut removed = 0;
    let mut written = 0;
    let pairs = next.map(|(file, record)| {
        while old.next_if(|(key, _)| *key < file).is_some() {
            removed += 1;
        }
        let prior = old.next_if(|(key, _)| *key == file).map(|(_, row)| row);
        (prior, record)
    });
    parallel::project(
        pairs,
        256,
        |(prior, record)| prior != Some(record),
        |different| written += usize::from(different),
    );
    written + removed + old.len()
}

pub struct Catalogue {
    folder: PathBuf,
    /// One lock per document: a save reads, merges and replaces its document as one step.
    locks: Mutex<HashMap<PathBuf, Arc<Mutex<()>>>>,
    /// The posters each document's videos show, as the document was last read or written.
    posters: Mutex<HashMap<PathBuf, (Stamp, Posters)>>,
}

fn guard<T>(lock: &Mutex<T>) -> MutexGuard<'_, T> {
    // Nothing is half-done under these locks when a panic unwinds: a document is replaced
    // whole and the poster sets are only ever swapped in.
    lock.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Catalogue {
    /// Opens the catalogue folder at `folder`, making it if it is not there yet, and deletes the
    /// temporary files a save cut short in an earlier session left in it.
    pub fn open(folder: &Path) -> Result<Self, String> {
        let failed = |err: io::Error| {
            format!(
                "Could not open the catalogue folder {}. {err}",
                folder.display()
            )
        };
        if !crate::Core::update::present(folder, true).map_err(failed)? {
            match fs::create_dir(folder) {
                Ok(()) => {}
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
                Err(err) => return Err(failed(err)),
            }
            crate::Core::update::present(folder, true).map_err(failed)?;
        }
        for entry in fs::read_dir(folder).map_err(failed)? {
            let entry = entry.map_err(failed)?;
            let ours = entry
                .file_name()
                .to_str()
                .and_then(temp_owner)
                .is_some_and(|pid| pid != std::process::id());
            if ours && entry.file_type().is_ok_and(|kind| kind.is_file()) {
                let _ = fs::remove_file(entry.path());
            }
        }
        Ok(Self {
            folder: folder.to_owned(),
            locks: Mutex::default(),
            posters: Mutex::default(),
        })
    }

    pub fn path(&self) -> &Path {
        &self.folder
    }

    /// The document for the library whose folder is `normalized` (see [`key`]).
    fn file_for(&self, normalized: &str) -> PathBuf {
        self.folder.join(file_name(normalized))
    }

    /// The document of the library at `folder`, whether or not it exists yet.
    #[cfg(test)]
    pub(crate) fn library_file(&self, folder: &Path) -> Result<PathBuf, String> {
        Ok(self.file_for(&key(folder)?))
    }

    fn lock_for(&self, path: &Path) -> Arc<Mutex<()>> {
        guard(&self.locks)
            .entry(path.to_owned())
            .or_default()
            .clone()
    }

    fn remember_posters(&self, path: &Path, stamp: Stamp, posters: Posters) {
        guard(&self.posters).insert(path.to_owned(), (stamp, posters));
    }

    /// Read and validate an existing library before opening or patching it.
    fn read_library(
        &self,
        path: &Path,
        normalized: &str,
        folder: &Path,
    ) -> Result<Option<LibraryDocument>, String> {
        let Some(text) = read_text(path)? else {
            return Ok(None);
        };
        self.parse_library(path, normalized, folder, text).map(Some)
    }

    fn parse_library(
        &self,
        path: &Path,
        normalized: &str,
        folder: &Path,
        text: String,
    ) -> Result<LibraryDocument, String> {
        let (document, checked) =
            match FormattedLibrary::open(&text).and_then(|doc| doc.read_for(Some(folder))) {
                Some(result) => result,
                None => (read_whole_document(&text)?, false),
            };
        let stamp = stamp_of(&text);
        drop(text);
        if key(Path::new(&document.path)).ok().as_deref() != Some(normalized) {
            return Err("It belongs to the library in another folder.".into());
        }
        // On edited layouts or an invalid record, report the first error
        // in key order even when the nodes appeared in a different order.
        if !checked {
            document.check_records(folder)?;
        }
        self.remember_posters(path, stamp, Arc::new(posters_of(document.entries.iter())));
        Ok(document)
    }

    /// A complete rescan only needs the header comparison and a count.
    /// Let each reader compare and release its decoded records immediately.
    /// On an unusual layout or a failed check, keep the original diagnostics
    /// by parsing the very same bytes as a regular load.
    fn compare_snapshot(
        &self,
        path: &Path,
        normalized: &str,
        update: &CatalogUpdate,
    ) -> Result<(bool, usize), String> {
        let Some(text) = read_text(path)? else {
            return Ok((true, update.entries.len()));
        };
        if let Some(doc) = FormattedLibrary::open(&text)
            && key(Path::new(&doc.path)).ok().as_deref() == Some(normalized)
            && let Some(count) = doc.changes_since(update)
        {
            let changed = doc.path != update.library_root || doc.identity != update.root_identity;
            return Ok((changed, count));
        }
        let doc = self.parse_library(path, normalized, Path::new(&update.library_root), text)?;
        let changed = doc.path != update.library_root || doc.root_identity != update.root_identity;
        Ok((changed, changed_entries(&doc.entries, update.rows())))
    }

    pub fn load(&self, folder: &Path) -> Result<LoadedCatalog, String> {
        let normalized = key(folder)?;
        let mut catalog = AxonDirectoryCatalog {
            library_root: folder.to_str().ok_or("Invalid library path")?.to_owned(),
            ..Default::default()
        };
        let path = self.file_for(&normalized);
        let Some(document) = self
            .read_library(&path, &normalized, folder)
            .map_err(|reason| unreadable(&path, &reason))?
        else {
            return Ok(LoadedCatalog {
                catalog,
                on_disk: false,
            });
        };
        catalog.root_identity = document.root_identity;
        catalog.entries = document.entries;
        catalog.reindex_series();
        Ok(LoadedCatalog {
            catalog,
            on_disk: true,
        })
    }

    /// Saves `update` to its library's document. Returns the number of videos added, changed
    /// or taken out. A complete update replaces the library's videos; a partial one changes only
    /// the videos it holds, which must already be in the document as the same files.
    pub fn save(&self, update: &CatalogUpdate) -> Result<usize, String> {
        let normalized = update.checked_key()?;
        let path = self.file_for(&normalized);
        let lock = self.lock_for(&path);
        let _held = guard(&lock);
        let (library_path, root_identity, entries, edits, changed, written) = if update.complete {
            let (changed, written) = self
                .compare_snapshot(&path, &normalized, update)
                .map_err(|reason| unsaveable(&path, &reason))?;
            (
                update.library_root.clone(),
                update.root_identity.clone(),
                Cow::Borrowed(&*update.entries),
                update.amendments.as_deref(),
                changed,
                written,
            )
        } else {
            let Some(existing) = self
                .read_library(&path, &normalized, Path::new(&update.library_root))
                .map_err(|reason| unsaveable(&path, &reason))?
            else {
                return Err(NO_DOCUMENT.into());
            };
            if existing.root_identity != update.root_identity {
                return Err("The library identity changed. Rescan before saving.".into());
            }
            // The same ordered overlay drives encoding, verification and
            // poster retention. A metadata patch neither inserts a video
            // nor needs a second owned copy of every modified record.
            let written = validate_edits(&existing.entries, &update.entries, true)?;
            (
                existing.path,
                existing.root_identity,
                Cow::Owned(existing.entries),
                Some(update.entries.as_ref()),
                false,
                written,
            )
        };
        if written == 0 && !changed {
            return Ok(0);
        }
        let rows = || snapshot_rows(&entries, edits);
        let text = library_text(&library_path, &root_identity, rows(), &LIVE_COMMENT)?;
        verify_save(&text, &library_path, &root_identity, rows())?;
        replace_file(&self.folder, &path, text.as_bytes()).map_err(|err| {
            format!(
                "The catalogue file {} could not be written. {err}",
                path.display()
            )
        })?;
        self.remember_posters(&path, stamp_of(&text), Arc::new(posters_of(rows())));
        Ok(written)
    }

    /// The library documents in the catalogue folder.
    fn library_files(&self) -> io::Result<Vec<PathBuf>> {
        let mut files = Vec::new();
        for entry in fs::read_dir(&self.folder)? {
            let entry = entry?;
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            if !document_name(name) {
                continue;
            }
            let kind = entry.file_type()?;
            if kind.is_dir() {
                continue;
            }
            if !kind.is_file() {
                return Err(io::Error::other(format!(
                    "The catalogue document {} is not a regular file.",
                    entry.path().display()
                )));
            }
            files.push(entry.path());
        }
        parallel::sort_by(&mut files, Ord::cmp);
        Ok(files)
    }

    /// The posters the videos in the document at `path` show, worked out again only if the
    /// document changed since it was last read or written.
    fn document_posters(&self, path: &Path) -> Result<Posters, String> {
        let text = read_text(path)?.ok_or("The catalogue file is gone.")?;
        let stamp = stamp_of(&text);
        if let Some((seen, posters)) = guard(&self.posters).get(path)
            && *seen == stamp
        {
            return Ok(posters.clone());
        }
        let posters = Arc::new(
            match FormattedLibrary::open(&text).and_then(|doc| doc.posters()) {
                Some(posters) => posters,
                None => posters_of(read_whole_document(&text)?.entries.iter()),
            },
        );
        self.remember_posters(path, stamp, posters.clone());
        Ok(posters)
    }

    /// Which of `candidates` (each a poster's kind and URL) a video in any library still shows.
    /// `None` when a library's document cannot be read: then no poster can be known unwanted.
    pub fn referenced_posters(
        &self,
        candidates: &[(PosterKind, String)],
    ) -> Option<BTreeSet<(PosterKind, String)>> {
        let candidates: BTreeSet<(PosterKind, String)> = candidates
            .iter()
            .map(|(kind, url)| (*kind, url.trim().to_owned()))
            .filter(|(_, url)| !url.is_empty())
            .collect();
        let mut referenced = BTreeSet::new();
        if candidates.is_empty() {
            return Some(referenced);
        }
        for path in self.library_files().ok()? {
            let posters = self.document_posters(&path).ok()?;
            referenced.extend(candidates.intersection(&posters).cloned());
        }
        Some(referenced)
    }

    /// Checks every library document in `folder`, as an installation's first launch does before
    /// it takes in another copy's catalogue. Returns how many there are.
    pub(crate) fn check_folder(folder: &Path) -> Result<usize, String> {
        let catalogue = Self {
            folder: folder.to_owned(),
            locks: Mutex::default(),
            posters: Mutex::default(),
        };
        let files = catalogue
            .library_files()
            .map_err(|err| format!("The catalogue folder could not be read. {err}"))?;
        for path in &files {
            let text = read_text(path)
                .map_err(|reason| unreadable(path, &reason))?
                .ok_or_else(|| unreadable(path, "It is gone."))?;
            if FormattedLibrary::open(&text).is_some_and(|doc| doc.records_in_place()) {
                continue;
            }
            // Preserve the original key-ordered error for an invalid record.
            let document =
                read_whole_document(&text).map_err(|reason| unreadable(path, &reason))?;
            document
                .check_records(Path::new(&document.path))
                .map_err(|reason| unreadable(path, &reason))?;
        }
        Ok(files.len())
    }

    /// Every poster any library's videos show.
    #[cfg(test)]
    pub fn poster_urls(&self) -> Option<BTreeSet<(PosterKind, String)>> {
        let mut all = BTreeSet::new();
        for path in self.library_files().ok()? {
            all.extend(self.document_posters(&path).ok()?.iter().cloned());
        }
        Some(all)
    }
}
