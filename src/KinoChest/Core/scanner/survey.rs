//! A look through a folder before it is added: what a scan would find, without looking anything up.
use super::*;

/// What a folder holds, as a scan would catalogue it (see [`survey_library`]).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct LibrarySurvey {
    /// The folder itself is missing or cannot be read: nothing else was looked at.
    pub folder_missing: bool,
    /// The video files a scan would catalogue.
    pub video_files: usize,
    /// The folders holding them (the library's own folder among them).
    pub folders: usize,
    /// Their size in all.
    pub total_bytes: u128,
    /// Of them, the files whose names read as TV episodes, and the shows those names give.
    pub episodes: usize,
    pub shows: usize,
    /// Samples, trailers and other extras passed over (Settings' "Ignore samples…").
    pub extras_skipped: usize,
    /// Folders that could not be read, in the order the look met them, each as
    /// [`shown_folder`] writes it.
    pub unreadable_folders: Vec<String>,
    /// Files passed over because their names are not valid UTF-8.
    pub skipped_names: usize,
    pub cancelled: bool,
}

/// How a folder that could not be read is named: its path inside the library's folder `root`,
/// as the system writes paths (`Movies\Private` on Windows), or `root`'s own path when it is
/// that folder (or not known).
pub fn shown_folder(root: &Path, folder: Option<&Path>) -> String {
    match folder.and_then(|folder| folder.strip_prefix(root).ok()) {
        Some(inside) if !inside.as_os_str().is_empty() => inside.display().to_string(),
        _ => root.display().to_string(),
    }
}

/// A scan's folder that could not be read ([`ScanResult::unreadable_dirs`], `/`-separated) as
/// [`shown_folder`] names it.
pub fn shown_key(key: &str) -> String {
    key.replace('/', std::path::MAIN_SEPARATOR_STR)
}

/// The folders a walk is in, one per depth, to name the folder whose listing failed partway:
/// walkdir gives that error no path, only the depth of the entries it was listing.
#[derive(Debug, Default)]
pub(super) struct WalkTrail(Vec<PathBuf>);

impl WalkTrail {
    /// Notes an entry the walk gave: a folder (or the walk's own folder) is listed next.
    pub(super) fn note(&mut self, entry: &walkdir::DirEntry) {
        let depth = entry.depth();
        if depth == 0 || entry.file_type().is_dir() {
            self.0.truncate(depth);
            if self.0.len() == depth {
                self.0.push(entry.path().to_path_buf());
            }
        }
    }

    /// The folder whose entries at `depth` are being listed.
    pub(super) fn listing(&self, depth: usize) -> Option<&Path> {
        let folder = self.0.get(depth.checked_sub(1)?)?;
        Some(folder.as_path())
    }

    /// The folder an error is about: the one that could not be opened (or the entry that could
    /// not be read), else the one whose listing failed.
    fn folder_of<'a>(&'a self, err: &'a walkdir::Error) -> Option<&'a Path> {
        err.path().or_else(|| self.listing(err.depth()))
    }
}

// WalkDir's cached type predates this worker's turn. Read fresh metadata
// without following the leaf, then resolve only a still-valid file link.
pub(super) fn preview_file(
    root: &Path,
    path: &Path,
    was_link: bool,
) -> std::io::Result<Option<fs::Metadata>> {
    if !media_identity::plain_parent(root, path) {
        return Ok(None);
    }
    let mut meta = fs::symlink_metadata(path)?;
    if meta.is_symlink() != was_link {
        return Ok(None);
    }
    if was_link {
        let Ok(target) = media_identity::playable(root, path) else {
            return Ok(None);
        };
        meta = fs::symlink_metadata(target)?;
    }
    Ok((meta.is_file() && ordinary_entry(&meta)).then_some(meta))
}

/// Looks through `folder` as a scan walks it (the same folders passed over, the same files
/// counted), without looking anything up or touching the catalog, to show what adding it would
/// bring in. `on_progress` is told how many video files were found so far, every
/// [`WALK_PROGRESS_EVERY`] of them.
pub fn survey_library(
    folder: &Path,
    ignore_samples: bool,
    cancel: &AtomicBool,
    mut on_progress: impl FnMut(usize),
) -> LibrarySurvey {
    let mut survey = LibrarySurvey::default();
    if cancel.load(Ordering::Relaxed) {
        survey.cancelled = true;
        return survey;
    }
    let mounts = unmounted_mount_points();
    if !folder.is_dir() || awaits_drive(folder, &mounts) {
        survey.folder_missing = true;
        return survey;
    }
    let unmounted = unmounted_inside(folder, &mounts);
    let mut folders: HashSet<PathBuf> = HashSet::new();
    let mut shows: HashSet<String> = HashSet::new();
    let mut show_folders = HashMap::new();
    let mut trail = WalkTrail::default();
    let mut walker = WalkDir::new(folder)
        .follow_links(false)
        .into_iter()
        .filter_entry(|e| {
            e.depth() == 0 || !is_ignored_entry_name(&e.file_name().to_string_lossy())
        });

    // Only the coordinator advances WalkDir, including skip_current_dir and
    // unreadable-folder reporting. Results return in the same order as the walk.
    enum Read {
        Ignore,
        Unreadable,
        Video(Option<FileFingerprint>),
    }
    enum Probe {
        Ignore,
        Extra,
        BadName,
        Unreadable,
        Video(FileFingerprint, crate::Core::parser::ParsedMediaFilename),
    }
    let mut batch = Vec::new();
    let mut pace = None;
    loop {
        while batch.len() < WALK_PROGRESS_EVERY {
            if cancel.load(Ordering::Relaxed) {
                survey.cancelled = true;
                return survey;
            }
            let Some(entry) = walker.next() else { break };
            let entry = match entry {
                Ok(entry) => entry,
                Err(err) => {
                    if err.path() == Some(folder) {
                        return LibrarySurvey {
                            folder_missing: true,
                            ..LibrarySurvey::default()
                        };
                    }
                    batch.push(Err(shown_folder(folder, trail.folder_of(&err))));
                    continue;
                }
            };
            trail.note(&entry);
            if unavailable_directory(&entry, &unmounted) {
                batch.push(Err(shown_folder(folder, Some(entry.path()))));
                walker.skip_current_dir();
                continue;
            }
            if entry.file_type().is_file() || entry.file_type().is_symlink() {
                let extension = video_extension(entry.path());
                if extension != VideoExtension::No {
                    batch.push(Ok((entry, extension)));
                }
            }
        }
        if batch.is_empty() {
            break;
        }
        let candidates: Vec<_> = batch.iter().filter_map(|item| item.as_ref().ok()).collect();
        let mut serial = Pace::for_batches(1);
        let reads = if candidates.len() < 64 {
            &mut serial
        } else {
            pace.get_or_insert_with(|| Pace::for_batches(resources::io_limit(folder)))
        };
        let Some(observations) = read_scan_batch(&candidates, reads, cancel, |item| {
            let (entry, extension) = *item;
            let path = entry.path();
            let meta = match preview_file(folder, path, entry.file_type().is_symlink()) {
                Ok(Some(meta)) => meta,
                Ok(None) => return Read::Ignore,
                Err(_) => return Read::Unreadable,
            };
            if *extension == VideoExtension::Shared {
                match read_video_signature(path) {
                    Ok(true) => {}
                    Ok(false) => return Read::Ignore,
                    Err(_) => return Read::Unreadable,
                }
            }
            // A preview needs a size but not a network handle for a file number.
            Read::Video(metadata_stamp(&meta))
        }) else {
            survey.cancelled = true;
            return survey;
        };
        // Keep filename parsing out of the drive timer. Even a drive that
        // handles only one reader can use spare processors for this stage.
        // Retain a slot for every candidate so errors stay in walk order.
        let pending: Vec<_> = candidates.into_iter().zip(observations).collect();
        let mut probes = parallel::map_limit(&pending, pending.len() / 32, |((entry, _), read)| {
            if cancel.load(Ordering::Relaxed) {
                return Probe::Ignore;
            }
            let fp = match read {
                Read::Ignore => return Probe::Ignore,
                Read::Unreadable => return Probe::Unreadable,
                Read::Video(fp) => *fp,
            };
            let path = entry.path();
            if ignore_samples && is_sample_or_extra(path, folder) {
                return Probe::Extra;
            }
            if relative_key(folder, path).is_none() {
                return Probe::BadName;
            }
            match fp {
                Some(fp) => Probe::Video(fp, parse_video_path(path, Some(folder))),
                None => Probe::Unreadable,
            }
        })
        .into_iter();
        for item in batch.drain(..) {
            if cancel.load(Ordering::Relaxed) {
                survey.cancelled = true;
                return survey;
            }
            let entry = match item {
                Ok((entry, _)) => entry,
                Err(name) => {
                    survey.unreadable_folders.push(name);
                    continue;
                }
            };
            let path = entry.path();
            let (fp, parsed) = match probes.next().expect("one probe per preview candidate") {
                Probe::Video(fp, parsed) => (fp, parsed),
                Probe::Ignore => continue,
                Probe::Extra => {
                    survey.extras_skipped += 1;
                    continue;
                }
                Probe::BadName => {
                    survey.skipped_names += 1;
                    continue;
                }
                Probe::Unreadable => {
                    survey
                        .unreadable_folders
                        .push(shown_folder(folder, Some(path)));
                    continue;
                }
            };
            survey.video_files += 1;
            survey.total_bytes += u128::from(fp.size_bytes);
            if let Some(parent) = path.parent()
                && !folders.contains(parent)
            {
                folders.insert(parent.to_path_buf());
            }
            if parsed.is_episode() {
                survey.episodes += 1;
                // The catalogue distinguishes local shows by their folder and
                // year as well as their name, grouping seasons under their show.
                // Use its actual grouping rule before any provider has replied.
                let local = unmatched_record(&parsed, FileFacts::new(path, fp), 0);
                if let Some(group) = local.series_group_key()
                    && !shows.contains(&group)
                {
                    if imdb_data::tv::eligible(&local) {
                        let dir = models::show_folder(local.file_path());
                        show_folders
                            .entry(dir.to_path_buf())
                            .or_insert_with(|| models::ShowFolder::new(dir))
                            .observe(
                                &crate::Core::shelf::search_key(parsed.title.trim()),
                                local.start_year_num(),
                                &group,
                            );
                    }
                    shows.insert(group);
                }
            }
            if survey.video_files % WALK_PROGRESS_EVERY == 0 {
                on_progress(survey.video_files);
            }
        }
    }
    survey.folders = folders.len();
    // Count provisional local groups only after seeing every filename.
    // A remake encountered last can still rule out a proposed association.
    for folder in show_folders.values() {
        if let Some((undated, _)) = folder.local_link() {
            shows.remove(undated);
        }
    }
    survey.shows = shows.len();
    survey
}

/// A video the scan made a record for (new, looked up again, or read from its name again),
/// stamped with when it was added to the catalog (see `AxonCatalogRecord::added_unix_secs`).
pub(super) fn resolved(
    result: &mut ScanResult,
    key: &str,
    mut record: AxonCatalogRecord,
    added: u64,
) {
    record.set_added_unix_secs(added);
    result.resolved.push((key.to_string(), record));
}
