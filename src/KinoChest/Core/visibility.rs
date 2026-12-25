//! Catalogued videos whose files have left or returned, and the extras the filter hides. A hidden
//! or missing video keeps its record, so nothing here can lose a watched mark or a match.
use crate::Core::{
    folder_watch,
    merge::{self, MergeSummary},
    models::{self, AxonCatalogRecord, AxonDirectoryCatalog, library_path},
    parallel, parser,
    playback::{PendingPlays, forget_recycled_video},
    resources,
    scanner::ScanResult,
    shelf,
};
use std::{
    collections::{BTreeMap, HashSet},
    path::{Path, PathBuf},
};

/// A visibility change is reversible. Keep the live record (including edits
/// made during the check) and reject a reply about a replacement at this path.
pub(crate) fn set_file_visibility(
    visible: &mut BTreeMap<String, AxonCatalogRecord>,
    missing: &mut BTreeMap<String, AxonCatalogRecord>,
    key: &str,
    expected: models::FileFingerprint,
    hide: bool,
) -> bool {
    let (from, to) = if hide {
        (visible, missing)
    } else {
        (missing, visible)
    };
    if to.contains_key(key) || from.get(key).map(|r| *r.fingerprint()) != Some(expected) {
        return false;
    }
    if let Some((name, row)) = from.remove_entry(key) {
        to.insert(name, row);
        return true;
    }
    false
}

/// A pending play or a missing trailer needs checking even if the user
/// has hidden extras. Filter by the notification before copying any keys.
pub(crate) fn extra_paths_to_check(
    extras: &BTreeMap<String, AxonCatalogRecord>,
    missing: &BTreeMap<String, models::FileFingerprint>,
    plays: &PendingPlays,
    include: impl Fn(&str) -> bool + Sync,
    paths: &mut Vec<(String, models::FileFingerprint, bool)>,
) {
    if extras.is_empty() {
        return;
    }
    let pending: HashSet<_> = plays
        .active
        .values()
        .map(|play| play.key.as_str())
        .collect();
    parallel::select(
        extras.iter(),
        256,
        |(key, row)| {
            if !include(key) {
                return None;
            }
            let absent = missing.get(key) == Some(row.fingerprint());
            (absent || row.is_watched() || pending.contains(key.as_str()))
                .then(|| (key.clone(), *row.fingerprint(), absent))
        },
        |path| paths.push(path),
    );
}

pub(crate) fn paths_to_check(
    visible: &BTreeMap<String, AxonCatalogRecord>,
    missing: &BTreeMap<String, AxonCatalogRecord>,
    include: Option<&(impl Fn(&str) -> bool + Sync)>,
) -> Vec<(String, models::FileFingerprint, bool)> {
    let rows = visible
        .iter()
        .map(|(key, row)| (key, row, false))
        .chain(missing.iter().map(|(key, row)| (key, row, true)));
    if let Some(include) = include {
        let mut paths = Vec::new();
        parallel::select(
            rows,
            256,
            |(key, row, absent)| include(key).then(|| (key.clone(), *row.fingerprint(), absent)),
            |path| paths.push(path),
        );
        paths
    } else {
        // A complete check needs every key. Avoid worker buffers for
        // this simple copy, leaving the actual reads to the scanner.
        rows.map(|(key, row, absent)| (key.clone(), *row.fingerprint(), absent))
            .collect()
    }
}

pub(crate) fn set_extra_visibility(
    missing: &mut BTreeMap<String, models::FileFingerprint>,
    plays: &mut PendingPlays,
    last_pick: &mut Option<shelf::NextUp>,
    key: String,
    expected: models::FileFingerprint,
    hide: bool,
) {
    if hide {
        forget_recycled_video(&key, plays, last_pick);
        missing.insert(key, expected);
    } else {
        missing.remove(&key);
    }
}

/// A partial scan or a cancelled check may have outstanding paths anywhere.
/// Otherwise only repeat watch checks against a changed catalogue.
pub(crate) fn visibility_after_scan(
    watch_paths: folder_watch::WatchPaths,
    summary: &MergeSummary,
    full: bool,
) -> Option<Vec<PathBuf>> {
    if full {
        Some(Vec::new())
    } else if summary.changed() {
        watch_paths.into_scope()
    } else {
        None
    }
}

/// Offer missing records to the usual move detection and removal process.
/// A partial scan cannot bring an unobserved row back into Watched.
pub(crate) fn merge_available_files(
    catalog: &mut AxonDirectoryCatalog,
    missing: &mut BTreeMap<String, AxonCatalogRecord>,
    extras: &mut BTreeMap<String, AxonCatalogRecord>,
    result: &ScanResult,
    confirmed: bool,
) -> MergeSummary {
    let mut dropped = 0;
    if result.without_numbers {
        dropped = models::drop_file_numbers(
            catalog
                .entries
                .values_mut()
                .chain(missing.values_mut())
                .chain(extras.values_mut()),
        );
    }
    let mut summary = merge_observed_files(catalog, missing, extras, result, confirmed);
    summary.refreshed += dropped;
    summary
}

fn merge_observed_files(
    catalog: &mut AxonDirectoryCatalog,
    missing: &mut BTreeMap<String, AxonCatalogRecord>,
    extras: &mut BTreeMap<String, AxonCatalogRecord>,
    result: &ScanResult,
    confirmed: bool,
) -> MergeSummary {
    if missing.is_empty() {
        return merge::apply_reviewed_scan(catalog, result, extras, confirmed);
    }
    // The walk may have seen a file before the watcher verified its
    // deletion. A scan's list of names cannot prove the file came back.
    let absent: Vec<_> = missing.keys().cloned().collect();
    catalog.entries.append(missing);
    catalog.reindex_series_with_hidden(extras);
    let summary = merge::apply_reviewed_scan(catalog, result, extras, confirmed);
    let destinations: HashSet<_> = summary
        .relocated
        .values()
        .map(|change| change.key.as_str())
        .collect();
    for key in absent {
        if !destinations.contains(key.as_str())
            && let Some(record) = catalog.entries.remove(&key)
        {
            missing.insert(key, record);
        }
    }
    catalog.reindex_series_with_hidden(extras);
    summary
}

/// Classify names without touching the records. BTreeMap visits keys in
/// the same order during extraction. One flag per row avoids copying keys
/// or performing a second tree lookup for every extra.
fn extract_extras<'a>(
    rows: &'a mut BTreeMap<String, AxonCatalogRecord>,
    root: &'a Path,
) -> impl Iterator<Item = (String, AxonCatalogRecord)> + 'a {
    let ignored = move |key: &String| parser::is_sample_or_extra(&library_path(root, key), root);
    let mut flags = if rows.len() >= 512 && resources::local_limit() > 1 {
        let mut flags = Vec::with_capacity(rows.len());
        parallel::project(rows.keys(), 256, ignored, |hide| flags.push(hide));
        Some(flags.into_iter())
    } else {
        None
    };
    rows.extract_if(.., move |key, _| match &mut flags {
        Some(decisions) => decisions
            .next()
            .expect("one classification per catalogue row"),
        None => ignored(key),
    })
}

pub(crate) fn partition_extras(
    catalog: &mut AxonDirectoryCatalog,
    missing: &mut BTreeMap<String, AxonCatalogRecord>,
    extras: &mut BTreeMap<String, AxonCatalogRecord>,
    missing_extras: &mut BTreeMap<String, models::FileFingerprint>,
    ignore_below: Option<&Path>,
) {
    if let Some(root) = ignore_below {
        // The opening path check can already have hidden a watched trailer.
        // It must have the same scan protection as an unwatched trailer.
        for (key, row) in extract_extras(missing, root) {
            missing_extras.insert(key.clone(), *row.fingerprint());
            extras.insert(key, row);
        }
        extras.extend(extract_extras(&mut catalog.entries, root));
    } else {
        for (key, expected) in std::mem::take(missing_extras) {
            if extras
                .get(&key)
                .is_some_and(|row| *row.fingerprint() == expected)
                && let Some(row) = extras.remove(&key)
            {
                missing.insert(key, row);
            }
        }
        catalog.entries.append(extras);
    }
    catalog.reindex_series_with_hidden(extras);
}

/// An empty slice asks for all known files. A replacement check cancels
/// the previous worker, so it must cover that worker's outstanding paths.
pub(crate) fn arrival_scope<'a>(
    folder: &Path,
    paths: &[PathBuf],
    known: impl Iterator<Item = &'a String>,
    pending: Option<&[PathBuf]>,
) -> Option<Vec<PathBuf>> {
    if !paths.is_empty() && !folder_watch::any_catalogued(folder, paths, known) {
        return None;
    }
    Some(match pending {
        Some(active) => folder_watch::WatchPaths::combine(active, paths),
        None => paths.to_vec(),
    })
}

// The import worker verified matching files on disk. If a return event
// never reached the watcher, recheck those previously missing paths even
// when the imported data matched exactly. The ordinary worker verifies
// the current drive and fingerprint before making anything visible.
pub(crate) fn import_needs_path_check(
    matched: &BTreeMap<String, AxonCatalogRecord>,
    missing: &BTreeMap<String, AxonCatalogRecord>,
    absent_extras: &BTreeMap<String, models::FileFingerprint>,
) -> bool {
    if matched.is_empty() {
        return false;
    }
    // An import may restore only a handful of videos to a library
    // with a large disconnected subtree. Start from the smaller side.
    if matched.len() < missing.len() + absent_extras.len() {
        parallel::any(matched.keys(), 256, |key| {
            missing.contains_key(key) || absent_extras.contains_key(key)
        })
    } else {
        parallel::any(missing.keys().chain(absent_extras.keys()), 256, |key| {
            matched.contains_key(key)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Core::{
        exchange, media_identity,
        omdb::{self, FileFacts},
        scanner::{self, compute_fingerprint},
    };
    use std::{collections::BTreeSet, sync::atomic::AtomicBool};

    #[test]
    fn missing_watched_trailers_survive_ignored_scans_without_reappearing_offline() {
        let parent =
            std::env::temp_dir().join(format!("kinochest-missing-extra-{}", std::process::id()));
        let root = parent.join("Library");
        std::fs::create_dir_all(&root).unwrap();
        let trailer = "Birch.2001-trailer.mkv";
        let film = "Willow.2002.mkv";
        let mut catalog = AxonDirectoryCatalog {
            library_root: root.to_string_lossy().into_owned(),
            root_identity: media_identity::root_id(&root).unwrap(),
            ..Default::default()
        };
        let mut missing = BTreeMap::new();
        let mut extras = BTreeMap::new();
        let mut absent = BTreeMap::new();
        for key in [film, trailer] {
            let path = root.join(key);
            std::fs::write(&path, [7; 100]).unwrap();
            let fp = compute_fingerprint(&path).unwrap();
            let mut row = omdb::unmatched_record(
                &parser::parse_video_path(&path, Some(&root)),
                FileFacts::new(&path, fp),
                0,
            );
            row.set_watched(true);
            std::fs::rename(&path, parent.join(key)).unwrap();
            missing.insert(key.to_owned(), row);
        }
        let stamp = *missing[trailer].fingerprint();
        // Startup has verified both files missing. Only the movie can be pruned.
        partition_extras(
            &mut catalog,
            &mut missing,
            &mut extras,
            &mut absent,
            Some(&root),
        );
        assert_eq!(
            scanner::snapshot_with_missing(&catalog, &missing)
                .keys()
                .map(String::as_str)
                .collect::<Vec<_>>(),
            [film]
        );
        assert_eq!(scanner::hidden_snapshot(&extras)[trailer].0, stamp);
        let review = ScanResult {
            folder: root.clone(),
            ..Default::default()
        };
        let summary = merge_available_files(&mut catalog, &mut missing, &mut extras, &review, true);
        assert_eq!(summary.pruned, 1);
        assert!(missing.is_empty() && catalog.entries.is_empty());
        assert!(extras[trailer].is_watched());

        // Switching off the filter during a disconnection must not undo the
        // earlier deletion check. Re-enabling the filter must protect it again.
        let offline = parent.join("Disconnected");
        std::fs::rename(&root, &offline).unwrap();
        let catalog_root_id = catalog.root_identity.clone();
        let check = || {
            scanner::check_video_paths(
                &root,
                &catalog_root_id,
                vec![(trailer.to_owned(), stamp, true)],
                &AtomicBool::new(false),
            )
        };
        for _ in 0..2 {
            partition_extras(&mut catalog, &mut missing, &mut extras, &mut absent, None);
            assert!(catalog.entries.is_empty() && extras.is_empty() && absent.is_empty());
            assert!(missing[trailer].is_watched());
            assert!(check().is_empty());
            partition_extras(
                &mut catalog,
                &mut missing,
                &mut extras,
                &mut absent,
                Some(&root),
            );
        }
        std::fs::rename(&offline, &root).unwrap();
        std::fs::rename(parent.join(trailer), root.join(trailer)).unwrap();
        partition_extras(&mut catalog, &mut missing, &mut extras, &mut absent, None);
        assert!(catalog.entries.is_empty());
        let changes = check();
        assert_eq!(changes, [(trailer.to_owned(), stamp, false)]);
        for (key, expected, hide) in changes {
            assert!(set_file_visibility(
                &mut catalog.entries,
                &mut missing,
                &key,
                expected,
                hide
            ));
        }
        assert!(catalog.entries[trailer].is_watched());
        assert!(missing.is_empty());

        // A stale absence marker must not hide a new file at the same key.
        partition_extras(
            &mut catalog,
            &mut missing,
            &mut extras,
            &mut absent,
            Some(&root),
        );
        let mut stale = stamp;
        stale.size_bytes += 1;
        absent.insert(trailer.to_owned(), stale);
        partition_extras(&mut catalog, &mut missing, &mut extras, &mut absent, None);
        assert!(catalog.entries.contains_key(trailer));
        assert!(missing.is_empty() && extras.is_empty() && absent.is_empty());
        std::fs::remove_dir_all(parent).unwrap();
    }

    #[test]
    fn a_delayed_missing_file_reply_cannot_hide_a_replacement_or_lose_a_watched_edit() {
        let path = Path::new("Aspen.2008.mkv");
        let key = path.to_str().unwrap();
        let fp = models::FileFingerprint {
            size_bytes: 52,
            modified_unix_secs: 15,
            object: Some([2, 22]),
            ..Default::default()
        };
        let mut visible = BTreeMap::from([(
            key.to_owned(),
            omdb::unmatched_record(
                &parser::parse_video_path(path, None),
                FileFacts::new(path, fp),
                0,
            ),
        )]);
        let mut missing = BTreeMap::new();
        let old = fp.with_object(Some([2, 21]));
        assert!(!set_file_visibility(
            &mut visible,
            &mut missing,
            key,
            old,
            true
        ));
        visible.get_mut(key).unwrap().set_watched(true);
        assert!(set_file_visibility(
            &mut visible,
            &mut missing,
            key,
            fp,
            true
        ));
        assert!(!set_file_visibility(
            &mut visible,
            &mut missing,
            key,
            old,
            false
        ));
        assert!(set_file_visibility(
            &mut visible,
            &mut missing,
            key,
            fp,
            false
        ));
        assert!(visible[key].is_watched());
    }

    #[test]
    fn ignored_trailers_retire_late_launches_and_recheck_returning_folders() {
        let parent =
            std::env::temp_dir().join(format!("kinochest-late-extra-{}", std::process::id()));
        let root = parent.join("Library");
        let folder = root.join("Extras");
        std::fs::create_dir_all(&folder).unwrap();
        let key = "Extras/Maple.2001-trailer.mkv";
        let path = library_path(&root, key);
        std::fs::write(&path, [7; 100]).unwrap();
        let stamp = compute_fingerprint(&path).unwrap();
        let identity = media_identity::root_id(&root).unwrap();
        let row = omdb::unmatched_record(
            &parser::parse_video_path(&path, Some(&root)),
            FileFacts::new(&path, stamp),
            0,
        );
        assert!(!row.is_watched());
        let extras = BTreeMap::from([(key.to_owned(), row)]);
        let mut missing = BTreeMap::new();
        let mut last_pick = Some(shelf::NextUp::Movie(key.to_owned()));
        let mut plays = PendingPlays::default();
        let extra_paths = |missing: &BTreeMap<_, _>, plays: &PendingPlays| {
            let mut paths = Vec::new();
            extra_paths_to_check(&extras, missing, plays, |_| true, &mut paths);
            paths
        };
        assert!(extra_paths(&missing, &plays).is_empty());
        let first = plays.start(key, stamp);
        let second = plays.start(key, stamp);
        let sibling = plays.start("other.mkv", stamp);
        let check = |missing: &BTreeMap<_, _>, plays: &PendingPlays| {
            scanner::check_video_paths(
                &root,
                &identity,
                extra_paths(missing, plays),
                &AtomicBool::new(false),
            )
        };
        let other = parent.join("Elsewhere");
        std::fs::rename(&folder, &other).unwrap();
        let changes = check(&missing, &plays);
        assert_eq!(changes, [(key.to_owned(), stamp, true)]);
        let arrived = [folder.clone()];
        // An arrival can also precede the reply saying the folder went missing.
        assert_eq!(
            arrival_scope(
                &root,
                &arrived,
                missing.keys().chain(extras.keys()),
                Some(&[])
            ),
            Some(Vec::new())
        );
        for (key, expected, hide) in changes {
            set_extra_visibility(
                &mut missing,
                &mut plays,
                &mut last_pick,
                key,
                expected,
                hide,
            );
        }
        assert!(last_pick.is_none());
        assert!(
            arrival_scope(
                &root,
                &[root.join("Elsewhere")],
                missing.keys().chain(extras.keys()),
                None
            )
            .is_none()
        );
        std::fs::rename(&other, &folder).unwrap();
        assert_eq!(
            arrival_scope(&root, &arrived, missing.keys().chain(extras.keys()), None),
            Some(arrived.to_vec())
        );
        let changes = check(&missing, &plays);
        assert_eq!(changes, [(key.to_owned(), stamp, false)]);
        for (key, expected, hide) in changes {
            set_extra_visibility(
                &mut missing,
                &mut plays,
                &mut last_pick,
                key,
                expected,
                hide,
            );
        }
        assert!(missing.is_empty());
        assert_eq!(plays.finish_checked(first, Some(stamp)), None);
        assert_eq!(plays.finish_checked(second, Some(stamp)), None);
        assert_eq!(
            plays.finish_checked(sibling, Some(stamp)),
            Some(("other.mkv".into(), stamp))
        );
        std::fs::remove_dir_all(parent).unwrap();
    }

    #[test]
    fn imports_find_late_returns_on_either_side_of_the_smaller_set() {
        let mut matched =
            crate::Core::catalogue::tests::numbered_catalogue(Path::new("Films"), 4353).entries;
        let mut extras: BTreeMap<_, _> = (0..4352)
            .map(|i| {
                (
                    format!("Extras/{i}.mkv"),
                    models::FileFingerprint::default(),
                )
            })
            .collect();
        let mut missing = BTreeMap::new();
        assert!(!import_needs_path_check(&matched, &missing, &extras));
        let (key, record) = matched.last_key_value().unwrap();
        extras.insert(key.clone(), *record.fingerprint());
        assert!(import_needs_path_check(&matched, &missing, &extras));
        extras.remove(key);
        missing.insert(key.clone(), record.clone());
        let (key, record) = matched.pop_last().unwrap();
        assert!(!import_needs_path_check(&matched, &missing, &extras));
        extras.insert("Other.mkv".into(), Default::default());
        matched.insert(key.clone(), record);
        assert!(import_needs_path_check(&matched, &missing, &extras));
        let row = missing.remove(&key).unwrap();
        extras.insert(key, *row.fingerprint());
        assert!(import_needs_path_check(&matched, &missing, &extras));
        assert!(!import_needs_path_check(
            &BTreeMap::new(),
            &missing,
            &extras
        ));
    }

    #[test]
    fn an_unchanged_import_rechecks_a_verified_return_without_a_watcher_event() {
        let parent =
            std::env::temp_dir().join(format!("kinochest-import-return-{}", std::process::id()));
        let root = parent.join("Library");
        std::fs::create_dir_all(&root).unwrap();
        let key = "Elm.2003.mkv";
        let path = root.join(key);
        std::fs::write(&path, [7; 100]).unwrap();
        let stamp = compute_fingerprint(&path).unwrap();
        let mut row = omdb::unmatched_record(
            &parser::parse_video_path(&path, Some(&root)),
            FileFacts::new(&path, stamp),
            0,
        );
        row.set_watched(true);
        let snapshot = AxonDirectoryCatalog {
            library_root: root.to_string_lossy().into_owned(),
            root_identity: media_identity::root_id(&root).unwrap(),
            entries: BTreeMap::from([(key.to_owned(), row)]),
            ..Default::default()
        };
        let backup = parent.join("backup.axn2");
        exchange::export(&backup, &snapshot).unwrap();
        let mut visible = snapshot.entries.clone();
        let mut missing = BTreeMap::new();
        let mut absent = BTreeMap::new();
        std::fs::rename(&path, parent.join(key)).unwrap();
        assert!(set_file_visibility(
            &mut visible,
            &mut missing,
            key,
            stamp,
            true
        ));
        std::fs::rename(parent.join(key), &path).unwrap();
        let result = exchange::import(&backup, &snapshot).unwrap();
        assert_eq!(result.matched, missing);
        assert!(import_needs_path_check(&result.matched, &missing, &absent));
        let changes = scanner::check_video_paths(
            &root,
            &snapshot.root_identity,
            vec![(key.to_owned(), stamp, true)],
            &AtomicBool::new(false),
        );
        assert_eq!(changes, [(key.to_owned(), stamp, false)]);
        for (k, expected, hide) in changes {
            assert!(set_file_visibility(
                &mut visible,
                &mut missing,
                &k,
                expected,
                hide
            ));
        }
        assert!(visible[key].is_watched());
        assert!(!import_needs_path_check(&result.matched, &missing, &absent));
        absent.insert("unrelated".to_owned(), stamp);
        assert!(!import_needs_path_check(&result.matched, &missing, &absent));
        absent.insert(key.to_owned(), stamp);
        assert!(import_needs_path_check(&result.matched, &missing, &absent));
        std::fs::remove_dir_all(parent).unwrap();
    }

    #[test]
    fn visibility_selection_keeps_only_the_requested_folder_and_eligible_hidden_files() {
        resources::worker_limit();
        let root = std::env::temp_dir().join("KinoChest visibility test");
        let example = Path::new("Lake.2007.mkv");
        let mut movie = omdb::unmatched_record(
            &parser::parse_video_path(example, None),
            FileFacts::new(example, Default::default()),
            0,
        );
        let stamp = *movie.fingerprint();
        let mut visible = BTreeMap::new();
        let mut missing = BTreeMap::new();
        let mut expected = Vec::new();
        for i in 0..parallel::ROW_BATCH + 17 {
            let season = if i % 521 == 0 { 1 } else { 10 };
            let key = format!("Fern/Season {season}/Film {i:05}.mkv");
            if season == 1 {
                expected.push((key.clone(), stamp, false));
            }
            visible.insert(key, movie.clone());
        }
        let absent = "Fern/Season 1/Special.mkv".to_string();
        missing.insert(absent.clone(), movie.clone());
        expected.push((absent, stamp, true));
        let selected = folder_watch::path_filter(&root, &[root.join("Fern/Season 1")]);
        let mut paths = paths_to_check(&visible, &missing, Some(&selected));
        assert_eq!(paths, expected);
        let mut extras = BTreeMap::new();
        let mut absent_extras = BTreeMap::new();
        let mut plays = PendingPlays::default();
        for (i, (season, watched, absent, playing)) in [
            (1, false, false, false),
            (1, true, false, false),
            (1, false, true, false),
            (1, false, false, true),
            (10, true, false, false),
            (10, false, true, true),
        ]
        .into_iter()
        .enumerate()
        {
            let key = format!("Fern/Season {season}/Extra {i}-trailer.mkv");
            movie.set_watched(watched);
            extras.insert(key.clone(), movie.clone());
            if absent {
                absent_extras.insert(key.clone(), stamp);
            }
            if playing {
                plays.start(&key, stamp);
            }
            if season == 1 && (watched || absent || playing) {
                expected.push((key, stamp, absent));
            }
        }
        extra_paths_to_check(&extras, &absent_extras, &plays, &selected, &mut paths);
        assert_eq!(paths, expected);
        let unknown = folder_watch::path_filter(&root, &[root.join("Fern/New.mkv")]);
        assert!(paths_to_check(&visible, &missing, Some(&unknown)).is_empty());
        let all = paths_to_check(&visible, &missing, None::<&fn(&str) -> bool>);
        assert_eq!(all.len(), visible.len() + missing.len());
        assert!(
            all.iter()
                .map(|p| &p.0)
                .eq(visible.keys().chain(missing.keys()))
        );
    }

    #[test]
    fn hiding_and_revealing_extras_keeps_rows_and_missing_history_across_batches() {
        resources::worker_limit();
        let root = std::env::temp_dir().join("Library Root");
        let path = Path::new("Forest.mkv");
        let mut movie = omdb::unmatched_record(
            &parser::parse_video_path(path, None),
            FileFacts::new(path, Default::default()),
            0,
        );
        let mut library = AxonDirectoryCatalog::default();
        let mut missing = BTreeMap::new();
        let mut expected = BTreeSet::new();
        for i in 0..parallel::ROW_BATCH * 2 + 19 {
            let key = match i % 5 {
                0 => format!("Extras/Forest.{i:05}.mkv"),
                1 => format!("Shows/Sample.This.{i:05}.mkv"),
                2 => format!("Movies/Forest.{i:05}-trailer.mkv"),
                3 => format!("Shows/Trailer.Park.Boys.{i:05}.mkv"),
                _ => format!("Movies/Forest.{i:05}.mkv"),
            };
            movie.set_watched(i % 7 == 0);
            movie.set_added_unix_secs(i as u64 + 1);
            if parser::is_sample_or_extra(&library_path(&root, &key), &root) {
                expected.insert(key.clone());
            }
            let target = if i % 2 == 0 {
                &mut library.entries
            } else {
                &mut missing
            };
            target.insert(key, movie.clone());
        }
        let original = library.entries.clone();
        let original_missing = missing.clone();
        let mut hidden = BTreeMap::new();
        let mut absent = BTreeMap::new();
        partition_extras(
            &mut library,
            &mut missing,
            &mut hidden,
            &mut absent,
            Some(&root),
        );
        assert!(hidden.keys().eq(expected.iter()));
        assert!(hidden.len() > 3000 && absent.len() > 1000);
        assert!(absent.keys().all(|k| original_missing.contains_key(k)));
        assert_eq!(
            library.entries.len() + missing.len() + hidden.len(),
            original.len() + original_missing.len()
        );
        partition_extras(&mut library, &mut missing, &mut hidden, &mut absent, None);
        assert_eq!(library.entries, original);
        assert_eq!(missing, original_missing);
        assert!(hidden.is_empty() && absent.is_empty());
    }

    #[test]
    fn arrivals_check_restored_seasons_and_pending_deletions_without_discovering_other_files() {
        let folder = std::env::temp_dir().join("library");
        let record = |key: &str| {
            let path = Path::new(key);
            omdb::unmatched_record(
                &parser::parse_video_path(path, None),
                FileFacts::new(path, Default::default()),
                0,
            )
        };
        let name = "Fern/Season 1/Fern.S01E01.mkv";
        let movie = "Willow.mkv";
        let visible = BTreeMap::from([(movie.to_owned(), record(movie))]);
        let missing = BTreeMap::from([(name.to_owned(), record(name))]);
        let scope = |key: &str, pending: bool| {
            arrival_scope(
                &folder,
                &[folder.join(key)],
                missing.keys().chain(visible.keys()),
                pending.then_some(&[][..]),
            )
        };
        assert_eq!(
            scope("Fern/Season 1", false),
            Some(vec![folder.join("Fern/Season 1")])
        );
        assert_eq!(scope(name, false), Some(vec![folder.join(name)]));
        assert_eq!(scope("Fern/Season 10", false), None);
        assert_eq!(scope("New movie.mkv", true), None);
        // A write might have replaced a visible movie. Recheck only that path,
        // unless we must also repeat an unfinished check or the batch overflowed.
        assert_eq!(scope(movie, false), Some(vec![folder.join(movie)]));
        assert_eq!(scope(movie, true), Some(vec![]));
        assert_eq!(
            arrival_scope(&folder, &[], visible.keys(), None),
            Some(Vec::new())
        );
    }

    #[test]
    fn overlapping_arrivals_only_repeat_relevant_outstanding_checks() {
        let root = std::env::temp_dir().join("library");
        let known = [
            "Fern/Season 1/Fern.S01E01.mkv".to_owned(),
            "Willow.mkv".to_owned(),
        ];
        let season = root.join("Fern/Season 1");
        let movie = root.join("Willow.mkv");
        let pending = [movie.clone()];
        let scope = |arrival: &Path, active: &[PathBuf]| {
            arrival_scope(&root, &[arrival.to_owned()], known.iter(), Some(active))
        };
        assert_eq!(scope(&root.join("Fern/Season 10"), &pending), None);
        let both = scope(&season, &pending).unwrap();
        assert_eq!(both, [season.clone(), movie.clone()]);
        assert_eq!(scope(&movie, &both).unwrap(), both);
        assert_eq!(scope(&season, &[]), Some(Vec::new()));
        assert_eq!(
            arrival_scope(&root, &[], known.iter(), Some(&both)),
            Some(Vec::new())
        );
    }
}
