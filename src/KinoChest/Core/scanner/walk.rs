//! Walking a library's folder: which videos are there, and which paths could not be read.
use super::*;

/// A walking-phase progress event is emitted every this many files found.
pub(super) const WALK_PROGRESS_EVERY: usize = 250;

/// Retain the original names in walk order for the scan report. During a
/// partial outage, look up a video's ancestors instead of scanning the whole
/// error list for each video. Keep the index current as new failures arrive.
#[derive(Debug, Default)]
pub(crate) struct UnreadablePaths {
    names: Vec<String>,
    prefixes: HashSet<String>,
}

impl UnreadablePaths {
    pub(crate) fn push(&mut self, path: String) {
        #[cfg(windows)]
        self.prefixes.insert(path.to_lowercase());
        #[cfg(not(windows))]
        self.prefixes.insert(path.clone());
        self.names.push(path);
    }

    pub(super) fn protects(&self, key: &str) -> bool {
        if self.prefixes.is_empty() {
            return false;
        }
        #[cfg(windows)]
        let folded = key.to_lowercase();
        #[cfg(windows)]
        let key = folded.as_str();
        self.prefixes.contains("")
            || self.prefixes.contains(key)
            || key
                .match_indices('/')
                .any(|(i, _)| self.prefixes.contains(&key[..i]))
    }
}

impl std::ops::Deref for UnreadablePaths {
    type Target = [String];

    fn deref(&self) -> &Self::Target {
        &self.names
    }
}

/// Use identical traversal boundaries when counting and cataloguing a library.
pub(super) fn unavailable_directory(entry: &walkdir::DirEntry, unmounted: &[PathBuf]) -> bool {
    if entry.depth() == 0 || !entry.file_type().is_dir() {
        return false;
    }
    if unmounted.iter().any(|point| point == entry.path()) {
        return true;
    }
    #[cfg(windows)]
    {
        use walkdir::os::windows::MetadataExt;
        if !entry
            .metadata()
            .is_ok_and(|meta| meta.file_attributes() & 0x400 == 0)
        {
            return true;
        }
    }
    false
}

/// Only actual disk reads enter the timed windows. Keep at most one walk
/// batch of answers, in input order. A cancellation can truncate even the
/// last window, in which case no part of this batch is safe to apply.
pub(super) fn read_scan_batch<T: Sync, U: Send>(
    items: &[T],
    pace: &mut Pace,
    cancel: &AtomicBool,
    read: impl Fn(&T) -> U + Sync,
) -> Option<std::vec::IntoIter<U>> {
    let results: Vec<_> = pace.ordered(items, cancel, &read).collect();
    (results.len() == items.len() && !cancel.load(Ordering::Relaxed)).then(|| results.into_iter())
}

pub(super) struct WalkFile<'a> {
    pub(super) key: String,
    pub(super) path: PathBuf,
    pub(super) classified: Option<FileFingerprint>,
    // Filled once after sorting. This is the old occupant at this path,
    // never evidence that the file still exists or has the same contents.
    pub(super) saved: Option<&'a SnapshotEntry>,
}

/// Walks the library, collecting each key, path and (for a shared extension)
/// the fingerprint for which the video signature was accepted. Hidden, system
/// and trash folders are skipped. Only links to playable files inside the library are followed.
/// The `unmounted` folders in it (see [`unmounted_inside`]) are counted with those that could
/// not be read, so the videos catalogued there are kept.
pub(super) fn walk_library<'a>(
    req: &'a ScanRequest,
    unmounted: &[PathBuf],
    workers: usize,
    result: &mut ScanResult,
    on_progress: &mut impl FnMut(ScanProgressEvent),
) -> Vec<WalkFile<'a>> {
    let mut files = Vec::new();
    let covers_catalogued_path = catalogue_coverage(&req.snapshot);
    let mut walker = WalkDir::new(&req.folder)
        .follow_links(false)
        .into_iter()
        .filter_entry(|e| {
            e.depth() == 0 || !is_ignored_entry_name(&e.file_name().to_string_lossy())
        });

    // Only shared formats need another disk read here. Keep walk errors
    // and ordinary videos in their original positions as the results arrive.
    enum Header {
        Ordinary,
        Recording(FileFingerprint),
        Other,
        Unreadable,
    }
    let mut pace = Pace::for_batches(workers);
    let mut batch = Vec::new();
    loop {
        while batch.len() < WALK_PROGRESS_EVERY {
            if req.cancel.load(Ordering::Relaxed) {
                result.cancelled = true;
                result.walk_incomplete = true;
                return files;
            }
            let Some(entry) = walker.next() else { break };
            let entry = match entry {
                Ok(entry) => entry,
                Err(err) => {
                    match err.path().and_then(|p| relative_key(&req.folder, p)) {
                        Some(rel) if !rel.is_empty() => batch.push(Err(rel)),
                        _ => result.walk_incomplete = true,
                    }
                    continue;
                }
            };
            if unavailable_directory(&entry, unmounted) {
                if let Some(rel) = relative_key(&req.folder, entry.path()) {
                    batch.push(Err(rel));
                } else {
                    result.walk_incomplete = true;
                }
                walker.skip_current_dir();
                continue;
            }
            let path = entry.path();
            // A directory can be replaced by a link with no video extension. Its
            // descendants were not inspected, so they cannot be treated as missing.
            // Follow the same boundaries as Play for linked files. A link named
            // Movie.mkv can point outside the library or to a non-video target.
            let linked_target = if entry.file_type().is_symlink() {
                let Ok(target) = media_identity::playable(&req.folder, path) else {
                    if let Some(key) = relative_key(&req.folder, path)
                        && covers_catalogued_path(&key, true)
                    {
                        batch.push(Err(key));
                    }
                    continue;
                };
                Some(target)
            } else if entry.file_type().is_file() {
                None
            } else {
                // A pipe or socket can occupy a former file or directory. It
                // cannot pass the missing-path check during review. Keep its
                // records without preventing unrelated moves from being approved.
                if !entry.file_type().is_dir()
                    && let Some(key) = relative_key(&req.folder, path)
                    && covers_catalogued_path(&key, true)
                {
                    batch.push(Err(key));
                }
                continue;
            };
            let extension = video_extension(path);
            if extension == VideoExtension::No {
                continue;
            }
            let Some(key) = relative_key(&req.folder, path) else {
                result.skipped_names += 1;
                continue;
            };
            // A playable file link can take the place of a directory whose
            // name also ends in a video extension. Its former children cannot
            // be checked through the link, even when the target itself plays.
            if linked_target.is_some() && covers_catalogued_path(&key, false) {
                batch.push(Err(key));
                continue;
            }
            if req.ignore_samples && is_sample_or_extra(path, &req.folder) {
                // Retain the name only. No lookup or fingerprint is needed unless
                // a previously catalogued video has gone missing on this walk.
                if !req.snapshot.is_empty()
                    && (linked_target.is_none() || req.snapshot.contains_key(&key))
                {
                    result.filtered_keys.insert(key);
                }
                continue;
            }
            let probe = extension == VideoExtension::Shared;
            batch.push(Ok((key, entry.into_path(), linked_target, probe)));
        }
        if batch.is_empty() {
            break;
        }
        // Ordinary files never justify a helper. A copy can preserve both
        // size and modification time, so always inspect a shared extension.
        let shared: Vec<_> = batch
            .iter()
            .filter_map(|item| match item {
                Ok((_, path, target, true)) => Some((path, target)),
                _ => None,
            })
            .collect();
        let Some(mut headers) =
            read_scan_batch(&shared, &mut pace, &req.cancel, |&(path, target)| {
                let Some(fp) = queued_fingerprint(&req.folder, path, target.as_ref()) else {
                    return Header::Unreadable;
                };
                match read_video_signature(target.as_ref().unwrap_or(path)) {
                    Ok(true) => Header::Recording(fp),
                    Ok(false) => Header::Other,
                    Err(_) => Header::Unreadable,
                }
            })
        else {
            result.cancelled = true;
            result.walk_incomplete = true;
            return files;
        };
        for item in batch.drain(..) {
            if req.cancel.load(Ordering::Relaxed) {
                result.cancelled = true;
                result.walk_incomplete = true;
                return files;
            }
            let (key, path, target, probe) = match item {
                Ok(file) => file,
                Err(key) => {
                    result.unreadable_dirs.push(key);
                    continue;
                }
            };
            let header = if probe {
                headers.next().expect("one header per shared extension")
            } else {
                Header::Ordinary
            };
            let classified = match header {
                Header::Ordinary => None,
                Header::Recording(fp) => Some(fp),
                Header::Other => continue,
                Header::Unreadable => {
                    result.unreadable_dirs.push(key);
                    continue;
                }
            };
            if let Some(target) = target {
                result.linked_targets.insert(key.clone(), target);
            }
            let current = files.len() + 1;
            if current % WALK_PROGRESS_EVERY == 0 {
                on_progress(ScanProgressEvent {
                    current,
                    total: 0,
                    filename: file_name_of(&path),
                    from_cache: true,
                    fetched_count: 0,
                });
            }
            files.push(WalkFile {
                key,
                path,
                classified,
                saved: None,
            });
        }
    }
    parallel::sort_by(&mut files, |a, b| a.key.cmp(&b.key));
    files
}

/// Recognise both a downloader's suffix and its numbered fragments. A
/// torrent's hidden .<hash>.parts file can contain pieces of another video
/// with no container header. Only the folder check uses these markers.
pub(super) fn unfinished_download(path: &Path) -> bool {
    let Some(name) = path.file_name() else {
        return false;
    };
    let name = name.to_string_lossy();
    let Some((stem, ext)) = name.rsplit_once('.') else {
        return false;
    };
    let (stem, ext) = if !ext.is_empty() && ext.bytes().all(|b| b.is_ascii_digit()) {
        stem.rsplit_once('.').unwrap_or((stem, ext))
    } else {
        (stem, ext)
    };
    let ext = ext.to_ascii_lowercase();
    matches!(
        ext.as_str(),
        "!qb"
            | "!ut"
            | "!bt"
            | "bc!"
            | "part"
            | "parts"
            | "partial"
            | "crdownload"
            | "download"
            | "aria2"
            | "td"
            | "opdownload"
            | "filepart"
    ) || ext.starts_with("part-frag")
        || (matches!(ext.as_str(), "tmp" | "temp")
            && video_extension(Path::new(stem)) != VideoExtension::No)
}

/// List the videos in a folder and its descendants. Delete always requests
/// the unfiltered list, including videos a scan may have hidden. Keep the
/// reason for a rejected move so the result can explain what stayed.
pub fn videos_under(
    folder: &Path,
    root: &Path,
    ignore_samples: bool,
) -> Result<Vec<PathBuf>, crate::Core::deletion::KeptBecause> {
    use crate::Core::deletion::KeptBecause::{UnfinishedDownload, Unreadable};
    let mut videos = Vec::new();
    let unmounted = unmounted_mount_points();
    if awaits_drive(folder, &unmounted) || !unmounted_inside(folder, &unmounted).is_empty() {
        return Err(Unreadable);
    }
    // Planning a whole-folder operation requires a complete listing, including otherwise
    // hidden descendants. A link or junction cannot establish what would be affected.
    for entry in WalkDir::new(folder)
        .follow_links(false)
        .follow_root_links(false)
    {
        let entry = entry.map_err(|_| Unreadable)?;
        let path = entry.path();
        let meta = fs::symlink_metadata(path).map_err(|_| Unreadable)?;
        if meta.is_symlink() {
            return Err(Unreadable);
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            if meta.file_attributes() & 0x400 != 0 {
                return Err(Unreadable);
            }
        }
        if meta.is_dir() {
            if entry.depth() != 0 && is_ignored_entry_name(&entry.file_name().to_string_lossy()) {
                // A snapshot or housekeeping subtree is intentionally never inspected.
                return Err(Unreadable);
            }
            continue;
        }
        if !meta.is_file() {
            return Err(Unreadable);
        }
        // A download may not have a readable video header yet.
        if unfinished_download(path) {
            return Err(UnfinishedDownload);
        }
        let extension = video_extension(path);
        if extension == VideoExtension::No {
            let ext = path
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or_default()
                .to_ascii_lowercase();
            // Proxy recordings need protection even if their full-resolution
            // counterparts are gone. Split recordings can have no recognisable
            // header after the first segment, so check their names as well.
            let numbered_recording = !ext.is_empty()
                && ext.bytes().all(|b| b.is_ascii_digit())
                && path
                    .file_stem()
                    .is_some_and(|stem| video_extension(Path::new(stem)) != VideoExtension::No);
            if numbered_recording
                || matches!(ext.as_str(), "lrv" | "lrf")
                || read_video_signature(path).map_err(|_| Unreadable)?
            {
                return Err(crate::Core::deletion::KeptBecause::AnotherVideo);
            }
            continue;
        }
        if extension == VideoExtension::Shared
            && !read_video_signature(path).map_err(|_| Unreadable)?
        {
            // A bounded probe can miss playable streams after unknown metadata.
            // A scan may omit one, but Delete must keep its containing folder,
            // even when the file name resembles a companion clip.
            return Err(Unreadable);
        }
        if !(ignore_samples && is_sample_or_extra(path, root)) {
            videos.push(path.to_path_buf());
        }
    }
    Ok(videos)
}

/// Check file type before following any link. Only a link accepted by the walk
/// can be followed, and only while it still names the same playable target.
pub(super) fn entry_fingerprint(
    root: &Path,
    path: &Path,
    linked_target: Option<&PathBuf>,
) -> Option<FileFingerprint> {
    match linked_target {
        None => observed_fingerprint(path, false),
        Some(expected)
            if fs::symlink_metadata(path).ok()?.is_symlink()
                && media_identity::playable(root, path).as_ref().ok() == Some(expected) =>
        {
            compute_fingerprint(expected)
        }
        Some(_) => None,
    }
}

// A directory may have become a link while a batch was waiting for a worker.
pub(super) fn queued_fingerprint(
    root: &Path,
    path: &Path,
    target: Option<&PathBuf>,
) -> Option<FileFingerprint> {
    if !media_identity::plain_parent(root, path) {
        return None;
    }
    entry_fingerprint(root, path, target)
}
