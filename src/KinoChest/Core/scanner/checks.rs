//! Checks of catalogued paths against the drive, on their own and when a review is accepted.
use super::*;

/// A dangling parent link also yields NotFound for a child. Distinguish
/// absent directories from paths we cannot inspect reliably. A reader
/// checking adjacent paths can reuse parents within a short review window.
/// Individually queued file probes must recheck every parent when they run.
pub(super) fn library_parents_present(
    root: &Path,
    path: &Path,
    cancel: &AtomicBool,
    mut checked_parents: Option<&mut HashSet<PathBuf>>,
) -> Option<bool> {
    let parents = path.parent()?;
    if parents == root {
        return Some(true);
    }
    let mut parent = root.to_path_buf();
    for component in parents.strip_prefix(root).ok()?.components() {
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        let Component::Normal(part) = component else {
            return None;
        };
        parent.push(part);
        if checked_parents
            .as_ref()
            .is_some_and(|seen| seen.contains(&parent))
        {
            continue;
        }
        match fs::symlink_metadata(&parent) {
            Ok(meta) if meta.is_dir() || meta.is_file() => {
                #[cfg(windows)]
                {
                    use std::os::windows::fs::MetadataExt;
                    if meta.file_attributes() & 0x400 != 0 {
                        return None;
                    }
                }
                // A regular file can replace an old directory. Its descendants
                // are gone, whereas a link or an unreadable parent is uncertain.
                if meta.is_file() {
                    return Some(false);
                }
                if let Some(seen) = &mut checked_parents {
                    seen.insert(parent.clone());
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Some(false),
            _ => return None,
        }
    }
    Some(true)
}

/// A directory at the exact location of an old file proves the file is
/// gone. A junction or another reparse point may hide an offline target.
pub(super) fn ordinary_entry(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return false;
        }
    }
    meta.is_dir() || meta.is_file()
}

/// A different volume or a failed identity read can mean an offline mount.
/// Even a non-video file at the old path then tells us nothing about the recording.
fn expected_volume(saved: FileFingerprint, found: FileFingerprint) -> bool {
    saved
        .object
        .is_none_or(|[volume, _]| found.object.is_some_and(|[current, _]| current == volume))
}

/// Hold a confirmed replacement for the next scan, including copies with
/// the original size and modification time but a different file number.
pub(crate) fn confirmed_file_change(saved: FileFingerprint, found: FileFingerprint) -> bool {
    !saved.is_unknown()
        && !found.is_unknown()
        && expected_volume(saved, found)
        && !cached_file(saved, found)
}

/// Check only known paths on a worker. The flag is true when the row is hidden.
/// Only return transitions, leaving the catalogue and all viewing history intact.
#[cfg(test)]
pub(crate) fn check_video_paths(
    root: &Path,
    expected_root: &str,
    paths: Vec<(String, FileFingerprint, bool)>,
    cancel: &AtomicBool,
) -> Vec<(String, FileFingerprint, bool)> {
    check_video_paths_after_scan(root, expected_root, paths, cancel, &BTreeSet::new())
}

/// A complete walk can flag a recording whose path now contains non-video
/// data. Only read shared-format headers for those candidates and returns.
pub(crate) fn check_video_paths_after_scan(
    root: &Path,
    expected_root: &str,
    paths: Vec<(String, FileFingerprint, bool)>,
    cancel: &AtomicBool,
    reviewed: &BTreeSet<String>,
) -> Vec<(String, FileFingerprint, bool)> {
    let cancelled = || cancel.load(Ordering::Relaxed);
    if paths.is_empty() || cancelled() {
        return Vec::new();
    }
    let root_state = || {
        let identity = media_identity::root_id(root)?;
        if !expected_root.is_empty() && !media_identity::same_root(expected_root, &identity) {
            return None;
        }
        let mounts = unmounted_mount_points();
        if awaits_drive(root, &mounts) || fs::read_dir(root).is_err() {
            return None;
        }
        Some((identity, unmounted_inside(root, &mounts)))
    };
    let Some((identity, offline)) = root_state() else {
        return Vec::new();
    };
    let mut changes = Vec::new();

    let limit = if paths.len() >= 64 {
        resources::io_limit(root)
    } else {
        1
    };
    let mut pace = Pace::for_batches(limit);
    let mut paths = paths.into_iter();
    let mut batch = Vec::new();
    while paths.len() > 0 {
        for (key, fingerprint, hidden) in paths.by_ref().take(WALK_PROGRESS_EVERY) {
            if cancelled() {
                return Vec::new();
            }
            if !models::valid_library_key(&key) {
                continue;
            }
            let path = models::library_path(root, &key);
            if offline.iter().any(|point| path.starts_with(point)) {
                continue;
            }
            batch.push((key, fingerprint, hidden, path));
        }
        let Some(checks) = read_scan_batch(&batch, &mut pace, cancel, |(key, fp, hidden, path)| {
            video_missing(
                root,
                path,
                *fp,
                *hidden,
                reviewed.contains(key),
                !offline.is_empty(),
                cancel,
            )
        }) else {
            return Vec::new();
        };
        for ((key, fingerprint, hidden, _), missing) in batch.drain(..).zip(checks) {
            if let Some(missing) = missing
                && missing != hidden
            {
                changes.push((key, fingerprint, missing));
            }
        }
    }
    if changes.is_empty() || cancelled() {
        return Vec::new();
    }
    if root_state() == Some((identity, offline)) && !cancelled() {
        changes
    } else {
        Vec::new()
    }
}

/// None means the observation is inconclusive and the existing state must stay.
pub(super) fn video_missing(
    root: &Path,
    path: &Path,
    fingerprint: FileFingerprint,
    hidden: bool,
    reviewed: bool,
    has_offline_mounts: bool,
    cancel: &AtomicBool,
) -> Option<bool> {
    // Validate parents on this reader, immediately before reading the leaf.
    // A redirected parent is inconclusive even if its target is missing.
    if !library_parents_present(root, path, cancel, None)? {
        return Some(true);
    }
    Some(match fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => true,
        Ok(meta) if !fingerprint.is_unknown() && meta.is_symlink() => {
            // A link can switch directly to another video between watch events.
            // Only a verified in-library target can establish a change or restore the old row.
            let target = media_identity::playable(root, path).ok()?;
            if has_offline_mounts && awaits_drive(&target, &unmounted_mount_points()) {
                return None;
            }
            let found = observed_fingerprint(&target, false)?;
            if path.canonicalize().as_ref().ok() != Some(&target) {
                return None;
            }
            if hidden {
                !cached_file(fingerprint, found)
            } else {
                confirmed_file_change(fingerprint, found)
            }
        }
        Ok(meta) if !ordinary_entry(&meta) => return None,
        Ok(meta) if meta.is_dir() => true,
        Ok(meta) => {
            // Unix already returned the file number in the same stat.
            // On Windows compare known IDs using a non-following handle.
            let found = if cfg!(windows) && fingerprint.object.is_some() {
                observed_fingerprint(path, false)?
            } else {
                metadata_stamp(&meta)?
            };
            if hidden {
                if fingerprint.is_unknown()
                    || !cached_file(fingerprint, found)
                    || (video_extension(path) == VideoExtension::Shared
                        && !matches!(read_video_signature(path), Ok(true)))
                {
                    return None;
                }
                false
            } else {
                confirmed_file_change(fingerprint, found)
                    || (reviewed
                        && expected_volume(fingerprint, found)
                        && video_extension(path) == VideoExtension::Shared
                        && matches!(read_video_signature(path), Ok(false)))
            }
        }
        _ => return None,
    })
}

/// A missing name can still resolve after a case-only rename on Windows.
/// Index the smaller side. On sparse reviews keep only the requested spellings,
/// even if the library has millions of files. Commit in tree order so two
/// spellings of a name retain the same candidate as a full ordered walk.
#[cfg(any(windows, test))]
pub(super) fn review_case_aliases<'a>(
    seen: &'a BTreeSet<String>,
    missing: &[String],
    cancel: &AtomicBool,
) -> Option<HashMap<String, Option<&'a str>>> {
    let running = || !cancel.load(Ordering::Relaxed);
    if !running() {
        return None;
    }
    let mut aliases = HashMap::new();
    if missing.is_empty() || seen.is_empty() {
        return Some(aliases);
    }
    let sparse = missing.len() < seen.len();
    if sparse {
        parallel::project(
            missing.iter().take_while(|_| running()),
            128,
            |key| key.to_lowercase(),
            |name| {
                aliases.insert(name, None);
            },
        );
    }
    parallel::project(
        seen.iter().take_while(|_| running()),
        128,
        |key| (key.to_lowercase(), key.as_str()),
        |(name, key)| {
            if sparse {
                if let Some(slot) = aliases.get_mut(&name) {
                    *slot = Some(key);
                }
            } else {
                aliases.insert(name, Some(key));
            }
        },
    );
    running().then_some(aliases)
}

/// Check the paths involved in a pending catalogue change on the worker after
/// confirmation. The caller also compares the root's identity.
pub fn review_still_valid(result: &ScanResult, missing: &[String], cancel: &AtomicBool) -> bool {
    if result.cancelled
        || result.walk_incomplete
        || result.folder_missing
        || cancel.load(Ordering::Relaxed)
    {
        return false;
    }
    let root = &result.folder;
    let mounts = unmounted_mount_points();
    if awaits_drive(root, &mounts) || fs::read_dir(root).is_err() {
        return false;
    }
    let offline = unmounted_inside(root, &mounts);
    let available = |path: &Path| !offline.iter().any(|point| path.starts_with(point));

    // On Windows the pre-rename spelling can still resolve to the same file.
    // Require both the folded name and the actual canonical path to agree.
    #[cfg(windows)]
    let Some(case_aliases) = review_case_aliases(&result.seen_keys, missing, cancel) else {
        return false;
    };

    let mut width = None;
    let mut workers = |len| {
        if len < 64 {
            1
        } else {
            *width.get_or_insert_with(|| resources::io_limit(root))
        }
    };
    // Reuse a reader's parent checks while it picks up more work. Keep
    // the parallel limit of 16 paths per cache, even when a fast
    // reader handles most of the window. A serial batch uses a fresh cache.
    #[derive(Default)]
    struct Parents {
        checked: HashSet<PathBuf>,
        paths: usize,
    }
    let verify_missing = |parents: &mut Parents, missing: &[String]| {
        if parents.paths + missing.len() > 16 {
            parents.checked.clear();
            parents.paths = 0;
        }
        parents.paths += missing.len();
        let mut parents_present =
            |path: &Path| library_parents_present(root, path, cancel, Some(&mut parents.checked));
        for key in missing {
            if cancel.load(Ordering::Relaxed)
                || !result.can_remove(key)
                || !models::valid_library_key(key)
            {
                return false;
            }
            let path = models::library_path(root, key);
            if !available(&path) {
                return false;
            }
            if let Some(replacement) = result.reused_hidden_paths.get(key) {
                if !result.hidden_sources.contains(key)
                    || parents_present(&path) != Some(true)
                    || entry_fingerprint(root, &path, None).as_ref() != Some(replacement)
                {
                    return false;
                }
                continue;
            }
            match parents_present(&path) {
                Some(true) => {}
                Some(false) => continue,
                None => return false,
            }
            let meta = match fs::symlink_metadata(&path) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Ok(meta) => meta,
                Err(_) => return false,
            };
            #[cfg(windows)]
            if let Some(Some(alias)) = case_aliases.get(&key.to_lowercase())
                && let Ok(original) = path.canonicalize()
                && models::library_path(root, alias)
                    .canonicalize()
                    .is_ok_and(|current| current == original)
            {
                continue;
            }
            // A folder or a non-video file can legitimately replace a former
            // video. A failed read of a shared extension proves nothing.
            // A link appearing here requires a new walk. An unplayable link is
            // protected, and a playable link would no longer be missing.
            if !ordinary_entry(&meta) {
                return false;
            }
            if meta.is_dir() {
                continue;
            }
            match video_extension(&path) {
                VideoExtension::No => {}
                VideoExtension::Shared if matches!(read_video_signature(&path), Ok(false)) => {}
                _ => return false,
            }
        }

        true
    };
    if !parallel::verify_files(missing, workers(missing.len()), verify_missing) {
        return false;
    }
    // Check source ownership on the coordinator before inspecting a
    // destination. Any inconclusive observation invalidates the review.
    let mut pace = None;
    let mut observations = Vec::with_capacity(WALK_PROGRESS_EVERY);
    let mut flush = |observations: &mut Vec<(&str, FileFingerprint)>| {
        if observations.is_empty() {
            return true;
        }
        // Validate every key before starting reads for the group. Build
        // each absolute path once, outside the drive's timing window.
        let mut prepared = Vec::with_capacity(observations.len());
        let checked = parallel::try_project(
            observations.iter().copied(),
            64,
            |(key, expected)| {
                if cancel.load(Ordering::Relaxed)
                    || !result.seen_keys.contains(key)
                    || result.is_protected(key)
                    || !models::valid_library_key(key)
                {
                    return None;
                }
                let path = models::library_path(root, key);
                available(&path).then_some((key, expected, path))
            },
            |row| {
                prepared.push(row.ok_or(())?);
                Ok::<(), ()>(())
            },
        );
        if checked.is_err() || cancel.load(Ordering::Relaxed) {
            return false;
        }
        let pace = pace.get_or_insert_with(|| Pace::for_batches(workers(prepared.len())));
        let valid = pace.verify(&prepared, |batch| {
            batch.iter().all(|&(key, expected, ref path)| {
                !cancel.load(Ordering::Relaxed)
                    && media_identity::plain_parent(root, path)
                    && result.move_link_counts.get(key).is_none_or(|&links| {
                        media_identity::video_links(path, expected.object) == Some(links)
                    })
                    && entry_fingerprint(root, path, result.linked_targets.get(key))
                        == Some(expected)
                    && match video_extension(path) {
                        VideoExtension::Video => true,
                        VideoExtension::Shared => {
                            matches!(read_video_signature(path), Ok(true))
                        }
                        VideoExtension::No => false,
                    }
            })
        });
        observations.clear();
        valid
    };
    let source_ok = |from: &String| result.exchanged.contains_key(from) || result.can_remove(from);
    let destinations = result
        .moved
        .iter()
        .map(|m| (&m.to, &m.fingerprint, source_ok(&m.from)))
        .chain(result.resolved.iter().map(|(key, row)| {
            (
                key,
                row.fingerprint(),
                result.renamed_from.get(key).is_none_or(source_ok),
            )
        }))
        .chain(
            result
                .refreshed
                .iter()
                .filter(|(key, _, _)| !result.deferred_replacements.contains_key(key))
                .map(|(key, _, fp)| (key, fp, true)),
        )
        .chain(
            result
                .deferred_replacements
                .iter()
                .map(|(key, fp)| (key, fp, true)),
        )
        .chain(
            result
                .ratings
                .iter()
                .map(|r| (&r.key, &r.fingerprint, true)),
        )
        .chain(
            result
                .episode_ids
                .iter()
                .map(|r| (&r.key, &r.fingerprint, true)),
        );
    for (key, expected, valid) in destinations {
        if !valid || cancel.load(Ordering::Relaxed) {
            return false;
        }
        observations.push((key.as_str(), *expected));
        if observations.len() == WALK_PROGRESS_EVERY && !flush(&mut observations) {
            return false;
        }
    }
    if !flush(&mut observations) || cancel.load(Ordering::Relaxed) {
        return false;
    }
    root.is_dir() && !cancel.load(Ordering::Relaxed)
}

/// Only called after the user accepts the review and the worker verifies
/// each path again. A filename-only record is playable without credentials
/// and remains due for a provider lookup on the next online scan.
pub fn accept_reviewed_replacements(result: &mut ScanResult) {
    if result.cancelled || result.walk_incomplete || result.folder_missing {
        return;
    }
    result
        .refreshed
        .retain(|(key, _, _)| !result.deferred_replacements.contains_key(key));
    for (key, fingerprint) in std::mem::take(&mut result.deferred_replacements) {
        let path = models::library_path(&result.folder, &key);
        let parsed = parse_video_path(&path, Some(&result.folder));
        let fresh = unmatched_record(&parsed, FileFacts::new(&path, fingerprint), 0);
        result.resolved.push((key, fresh));
    }
}
