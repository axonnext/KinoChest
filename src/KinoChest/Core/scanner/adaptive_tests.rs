//! Exercise the complete scanner at different worker limits against the same files.

use super::tests::{local_omdb, request, scratch_dir, touch};
use super::*;
use crate::Core::merge::apply_scan_result;

fn library(name: &str) -> PathBuf {
    let root = scratch_dir(name);
    // Reverse creation order, several folders and an uneven final batch.
    for n in (0..257).rev() {
        let (s, e) = (1 + n / 20, 1 + n % 20);
        let key = format!("Meadow/Season {s:02}/Meadow.[S{s:02}E{e:02}].The.River.mkv");
        touch(&root, &key, n + 10);
    }
    touch(&root, "Birthday.2008.mkv", 300);
    touch(&root, "Birthday.2008.Trailer.mp4", 301);
    touch(&root, "Text.ts", 302);
    root
}

fn offline(
    req: &ScanRequest,
    workers: usize,
    progress: impl FnMut(ScanProgressEvent),
) -> ScanResult {
    let lookup = Lookup::new(
        String::new(),
        Default::default(),
        Default::default(),
        Some(req.cancel.clone()),
    );
    scan_inner_with(req, lookup, progress, workers)
}

fn ordered(req: &ScanRequest, workers: usize) -> ScanResult {
    let coordinator = std::thread::current().id();
    let mut names = Vec::new();
    let scan = offline(req, workers, |event| {
        assert_eq!(std::thread::current().id(), coordinator);
        if event.total > 0 {
            assert_eq!(event.current, names.len() + 1);
            assert!(event.from_cache && event.fetched_count == 0);
            names.push((event.filename, event.total));
        }
    });
    assert!(!scan.walk_incomplete && !scan.cancelled && scan.unreadable_dirs.is_empty());
    assert!(
        names.into_iter().eq(scan
            .seen_keys
            .iter()
            .map(|key| (file_name_of(Path::new(key)), scan.seen_keys.len())))
    );
    scan
}

#[test]
fn worker_limits_preserve_order_and_history_across_first_and_incremental_scans() {
    let root = library("worker-parity");
    let req = request(&root, ScanSnapshot::new());
    let serial = ordered(&req, 1);
    assert_eq!(serial.resolved.len(), 258);
    for workers in [2, 8] {
        assert_eq!(ordered(&req, workers).resolved, serial.resolved);
    }
    let mut initial = AxonDirectoryCatalog::default();
    apply_scan_result(&mut initial, &serial);
    // Alternate pinned entries (no reparse) with local, unmatched episodes.
    for row in initial.entries.values_mut().skip(1).step_by(2) {
        row.set_manual_match(true);
    }
    let from = "Birthday.2008.mkv";
    let to = "Movies/Birthday.2008.mkv";
    let movie = initial.entries.get_mut(from).unwrap();
    movie.set_manual_match(true);
    movie.set_added_unix_secs(101);
    fs::create_dir(root.join("Movies")).unwrap();
    fs::rename(root.join(from), root.join(to)).unwrap();
    touch(&root, "Arrival.2016.mkv", 400);
    let req = request(&root, snapshot_of(&initial));
    // A viewer changes the live catalogue after the scanner has its snapshot.
    let movie = initial.entries.get_mut(from).unwrap();
    movie.set_watched(true);
    movie.set_shelf_genre("Mystery".into());

    let rescan = |workers| {
        let scan = ordered(&req, workers);
        assert_eq!(scan.cached_count, 258);
        assert_eq!(scan.resolved.len(), 128 + 1);
        assert_eq!(scan.filtered_keys.len(), 1);
        let mut current = initial.clone();
        let changes = apply_scan_result(&mut current, &scan);
        assert_eq!((changes.moved, changes.added, changes.pruned), (1, 1, 0));
        let row = &current.entries[to];
        assert!(row.is_watched() && row.is_manual_match());
        assert_eq!(row.shelf_genre(), "Mystery");
        assert_eq!(row.added_unix_secs(), 101);
        current
    };
    let baseline = rescan(1);
    for workers in [2, 8] {
        assert_eq!(rescan(workers), baseline);
    }
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn cancelling_during_ordered_delivery_stops_progress_and_preserves_missing_rows() {
    let root = library("worker-cancel");
    let first = ordered(&request(&root, ScanSnapshot::new()), 1);
    let mut live = AxonDirectoryCatalog::default();
    apply_scan_result(&mut live, &first);
    let key = "Birthday.2008.mkv";
    live.entries.get_mut(key).unwrap().set_watched(true);
    fs::remove_file(root.join(key)).unwrap();
    let req = request(&root, snapshot_of(&live));
    let mut last = 0;
    let partial = offline(&req, 8, |event| {
        if event.total > 0 {
            last = event.current;
            if last == 65 {
                req.cancel.store(true, Ordering::Relaxed);
            }
        }
    });
    assert_eq!(last, 65);
    assert!(partial.cancelled && !partial.can_remove(key));
    assert_eq!(apply_scan_result(&mut live, &partial).pruned, 0);
    assert!(live.entries[key].is_watched());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_prepared_move_is_rechecked_when_the_destination_changes_mid_scan() {
    let root = library("worker-move");
    let first = ordered(&request(&root, ScanSnapshot::new()), 1);
    let mut live = AxonDirectoryCatalog::default();
    apply_scan_result(&mut live, &first);
    let from = "Birthday.2008.mkv";
    let to = "Z/Birthday.2008.mkv";
    live.entries.get_mut(from).unwrap().set_watched(true);
    fs::create_dir(root.join("Z")).unwrap();
    fs::rename(root.join(from), root.join(to)).unwrap();
    let req = request(&root, snapshot_of(&live));
    let scan = offline(&req, 8, |event| {
        if event.total > 0 && event.current == 257 {
            // Next in key order. The first pass already identified its source.
            fs::write(root.join(to), b"changed").unwrap();
        }
    });
    assert!(scan.walk_incomplete && !scan.can_remove(from));
    assert!(scan.moved.is_empty() && scan.renamed_from.is_empty());
    apply_scan_result(&mut live, &scan);
    assert!(live.entries[from].is_watched());
    assert!(!live.entries.contains_key(to));
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn parallel_preparation_preserves_provider_order_and_stops_at_quota() {
    let root = library("worker-quota");
    touch(&root, "Aster.2018.mkv", 400);
    let req = request(&root, ScanSnapshot::new());
    let (base, seen) = crate::Core::test_server::serve(vec![
        ("GET", "t=Aster", 200, r#"{"Title":"Aster","Year":"2018","imdbID":"tt1234567","Type":"movie","Runtime":"90 min","Response":"True"}"#.into()),
        ("GET", "t=Birthday", 401, r#"{"Response":"False","Error":"Request limit reached!"}"#.into()),
    ]);
    let scan = scan_inner_with(&req, local_omdb(&base), |_| {}, 8);
    assert!(
        scan.omdb_problem
            .as_deref()
            .is_some_and(|p| p.contains("Request limit"))
    );
    assert_eq!(scan.fetched_count, 1);
    assert_eq!(scan.pending_lookups, 258);
    assert_eq!(scan.resolved.len(), 259);
    let calls = seen.lock().unwrap();
    assert_eq!(calls.len(), 2);
    assert!(calls[0].target.contains("t=Aster"));
    assert!(calls[1].target.contains("t=Birthday"));
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn preview_keeps_show_groups_and_stops_at_the_cancelled_progress_event() {
    let root = library("worker-preview");
    let cancel = AtomicBool::new(false);
    let caller = std::thread::current().id();
    let survey = survey_library(&root, true, &cancel, |_| {});
    assert_eq!(
        survey,
        LibrarySurvey {
            video_files: 258,
            folders: 14,
            total_bytes: (10u128..=266).sum::<u128>() + 300,
            episodes: 257,
            shows: 1,
            extras_skipped: 1,
            ..LibrarySurvey::default()
        }
    );
    let cancelled = survey_library(&root, true, &cancel, |n| {
        assert_eq!(std::thread::current().id(), caller);
        assert_eq!(n, WALK_PROGRESS_EVERY);
        cancel.store(true, Ordering::Relaxed);
    });
    assert!(cancelled.cancelled);
    assert_eq!(cancelled.video_files, WALK_PROGRESS_EVERY);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn interrupted_disk_batches_never_return_partial_or_empty_success() {
    let items: Vec<_> = (0..WALK_PROGRESS_EVERY).collect();
    for workers in [1, 2, 8] {
        let cancel = AtomicBool::new(false);
        let mut pace = Pace::for_batches(workers);
        let reads = read_scan_batch(&items, &mut pace, &cancel, |&n| (n % 3 == 0).then_some(n));
        assert!(
            reads
                .unwrap()
                .eq(items.iter().map(|&n| (n % 3 == 0).then_some(n)))
        );
        for stop in [0, 17, items.len() - 1] {
            cancel.store(false, Ordering::Relaxed);
            let reads = read_scan_batch(&items, &mut pace, &cancel, |&n| {
                if n == stop {
                    cancel.store(true, Ordering::Relaxed);
                }
                n
            });
            assert!(reads.is_none());
            assert!(read_scan_batch(&items[..0], &mut pace, &cancel, |&n| n).is_none());
        }
    }
}

#[test]
fn visibility_rechecks_a_shared_parent_for_each_pending_video() {
    let root = scratch_dir("worker-shared-parent");
    let id = crate::Core::media_identity::root_id(&root).unwrap();
    let cancel = AtomicBool::new(false);
    let live = touch(&root, "Movies/Archive/Live.mkv", 91);
    let fp = compute_fingerprint(&live).unwrap();
    let mut paths = Vec::new();
    let mut expected = Vec::new();
    for n in 0..(8 * WALK_PROGRESS_EVERY + 1) {
        let key = format!("Movies/Archive/Film.{n}.mkv");
        paths.push((key.clone(), fp, false));
        expected.push((key, fp, true));
    }
    paths.insert(
        WALK_PROGRESS_EVERY,
        ("Movies/Archive/Live.mkv".into(), fp, false),
    );
    assert_eq!(
        check_video_paths(&root, &id, paths.clone(), &cancel),
        expected
    );
    fs::remove_dir_all(root.join("Movies/Archive")).unwrap();
    #[cfg(unix)]
    {
        // A dangling directory link also makes every leaf return NotFound.
        // The parent itself is no longer safe to traverse.
        std::os::unix::fs::symlink(root.join("Offline"), root.join("Movies/Archive")).unwrap();
        assert!(check_video_paths(&root, &id, paths.clone(), &cancel).is_empty());
        fs::remove_file(root.join("Movies/Archive")).unwrap();
    }
    touch(&root, "Movies/Archive", 1);
    expected.insert(
        WALK_PROGRESS_EVERY,
        ("Movies/Archive/Live.mkv".into(), fp, true),
    );
    assert_eq!(check_video_paths(&root, &id, paths, &cancel), expected);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn bulk_visibility_checks_only_return_transitions_in_the_given_order() {
    let root = scratch_dir("worker-visibility");
    let id = crate::Core::media_identity::root_id(&root).unwrap();
    let mut paths = Vec::new();
    let mut expected = Vec::new();
    for n in (0..263).rev() {
        let key = format!("Movies/Film.{n}.mkv");
        let path = touch(&root, &key, n + 1);
        let fp = compute_fingerprint(&path).unwrap();
        let hidden = n % 3 == 1;
        paths.push((key.clone(), fp, hidden));
        match n % 3 {
            0 => {
                fs::remove_file(path).unwrap();
                expected.push((key, fp, true));
            }
            1 => expected.push((key, fp, false)),
            _ => {}
        }
    }
    let fp = paths[0].1;
    paths.push(("../outside.mkv".into(), fp, false));
    paths.push(("Gone/Subfolder/Video.mkv".into(), fp, false));
    expected.push(("Gone/Subfolder/Video.mkv".into(), fp, true));
    let cancel = AtomicBool::new(false);
    assert!(check_video_paths(&root, "wrong drive", paths.clone(), &cancel).is_empty());
    assert_eq!(check_video_paths(&root, &id, paths, &cancel), expected);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_retained_match_without_a_move_pass_is_observed_at_its_own_turn() {
    let root = scratch_dir("worker-live");
    let key = "B.2001.mkv";
    let path = touch(&root, key, 42);
    let mut movie = unmatched_record(
        &parse_video_path(&path, Some(&root)),
        FileFacts::new(&path, compute_fingerprint(&path).unwrap()),
        123,
    );
    if let AxonCatalogRecord::Movie {
        imdb_id, imdb_url, ..
    } = &mut movie
    {
        *imdb_id = "tt0133093".into();
        *imdb_url = crate::Core::omdb::imdb_title_url(imdb_id);
    }
    assert!(movie.has_match());
    let mut live = AxonDirectoryCatalog::default();
    live.entries.insert(key.into(), movie);
    touch(&root, "A.1999.mkv", 123);
    for i in 1..=64 {
        touch(&root, &format!("Z.{i}.mkv"), 10 + i);
    }
    let req = request(&root, snapshot_of(&live));
    let result = offline(&req, 8, |event| {
        if event.total > 0 && event.current == 1 {
            fs::write(&path, b"replacement").unwrap();
        }
    });
    assert_eq!(
        result.deferred_replacements.get(key),
        compute_fingerprint(&path).as_ref()
    );
    assert_eq!(result.deferred_replacements.len(), 1);
    assert!(review_still_valid(&result, &[], &req.cancel));
    fs::write(&path, b"another replacement").unwrap();
    assert!(!review_still_valid(&result, &[], &req.cancel));
    fs::remove_dir_all(root).unwrap();
}

#[cfg(unix)]
#[test]
fn queued_reads_reject_a_file_or_parent_redirected_after_enumeration() {
    use std::os::unix::fs::symlink;
    let library = scratch_dir("worker-redirect");
    let root = library.join("Selected");
    let outside = library.join("Other");
    let target = touch(&outside, "Film.mkv", 34);
    let path = touch(&root, "Shows/Film.mkv", 127);
    let fp = compute_fingerprint(&path).unwrap();
    assert!(preview_file(&root, &path, false).unwrap().is_some());
    fs::remove_file(&path).unwrap();
    symlink(&target, &path).unwrap();
    assert!(preview_file(&root, &path, false).unwrap().is_none());
    assert!(preview_file(&root, &path, true).unwrap().is_none());
    fs::remove_file(&path).unwrap();
    fs::remove_dir(root.join("Shows")).unwrap();
    symlink(&outside, root.join("Shows")).unwrap();
    assert!(preview_file(&root, &path, false).unwrap().is_none());
    assert!(queued_fingerprint(&root, &path, None).is_none());
    let cancel = AtomicBool::new(false);
    assert_eq!(
        video_missing(&root, &path, fp, false, false, false, &cancel),
        None
    );
    fs::remove_file(target).unwrap();
    assert_eq!(
        video_missing(&root, &path, fp, false, false, false, &cancel),
        None
    );
    fs::remove_dir_all(library).unwrap();
}

#[test]
fn approval_rechecks_every_destination_including_the_last_batch() {
    let root = library("worker-approval");
    let request = request(&root, ScanSnapshot::new());
    let result = ordered(&request, 8);
    assert_eq!(result.resolved.len(), 258);
    let cancel = AtomicBool::new(false);
    assert!(review_still_valid(&result, &[], &cancel));
    let (last, _) = result.resolved.last().unwrap();
    fs::write(crate::Core::models::library_path(&root, last), b"changed").unwrap();
    assert!(!review_still_valid(&result, &[], &cancel));
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn mixed_headers_preserve_walk_progress_and_protect_inconclusive_reads() {
    let root = scratch_dir("worker-headers");
    let request = request(&root, ScanSnapshot::new());
    for n in 0..257 {
        fs::write(
            root.join(format!("Disc.{n}.dat")),
            b"RIFF\x10\0\0\0CDXAfmt ",
        )
        .unwrap();
        fs::write(root.join(format!("Script.{n}.ts")), b"export const x = 1;").unwrap();
    }
    touch(&root, "Movie.2008.mkv", 40);
    fs::write(root.join("Broken.ts"), b"ID3\x04\0\0\0\0\0\x76").unwrap();
    let caller = std::thread::current().id();
    let run = |workers| {
        let mut progress = Vec::new();
        let result = offline(&request, workers, |event| {
            assert_eq!(std::thread::current().id(), caller);
            if event.total == 0 {
                progress.push((event.current, event.filename));
            }
        });
        assert_eq!(progress.len(), 1);
        assert_eq!(progress[0].0, WALK_PROGRESS_EVERY);
        assert_eq!(result.resolved.len(), 258);
        assert!(result.is_protected("Broken.ts"));
        assert!(!result.seen_keys.iter().any(|k| k.ends_with(".ts")));
        (progress, result.resolved)
    };
    assert_eq!(run(1), run(8));
    let stopped = offline(&request, 8, |event| {
        assert_eq!((event.current, event.total), (WALK_PROGRESS_EVERY, 0));
        request.cancel.store(true, Ordering::Relaxed);
    });
    assert!(stopped.cancelled && stopped.walk_incomplete && stopped.resolved.is_empty());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_bulk_move_checks_late_sources_and_aliases_before_transferring_history() {
    let root = scratch_dir("worker-move-review");
    for n in 0..257 {
        touch(&root, &format!("Old/Film.{n:03}.mkv"), n + 1);
    }
    let mut live = AxonDirectoryCatalog::default();
    let first = ordered(&request(&root, ScanSnapshot::new()), 1);
    apply_scan_result(&mut live, &first);
    for row in live.entries.values_mut() {
        row.set_manual_match(true);
    }
    let req = request(&root, snapshot_of(&live));
    let retained = ordered(&req, 8);
    assert_eq!(retained.cached_count, 257);
    assert!(retained.resolved.is_empty());
    fs::rename(root.join("Old"), root.join("New")).unwrap();
    let scan = ordered(&req, 8);
    assert_eq!(scan.moved.len(), 257);
    assert_eq!(scan.moved, ordered(&req, 1).moved);
    let missing: Vec<_> = live.entries.keys().cloned().collect();
    assert!(review_still_valid(&scan, &missing, &req.cancel));
    let last = missing.last().unwrap();
    let original = touch(&root, last, 1);
    assert!(!review_still_valid(&scan, &missing, &req.cancel));
    fs::remove_file(original).unwrap();
    assert!(review_still_valid(&scan, &missing, &req.cancel));

    #[cfg(any(unix, windows))]
    {
        let destination = root.join("New/Film.256.mkv");
        let alias = root.join("alias.bin");
        assert_eq!(scan.move_link_counts.len(), 257);
        live.entries.get_mut(last).unwrap().set_watched(true);
        let stale = offline(&req, 8, |event| {
            if event.total > 0 && event.current == 1 {
                fs::hard_link(&destination, &alias).unwrap();
            }
        });
        assert!(stale.walk_incomplete && !stale.can_remove(last));
        assert!(!review_still_valid(&scan, &missing, &req.cancel));
        apply_scan_result(&mut live, &stale);
        assert!(live.entries[last].is_watched());
    }
    req.cancel.store(true, Ordering::Relaxed);
    assert!(!review_still_valid(&scan, &missing, &req.cancel));
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn episode_backfill_stops_at_the_quota_after_stale_files_and_equal_dates() {
    let keys: Vec<_> = (0..512).rev().map(|i| format!("show-{i:03}")).collect();
    let pending: Vec<_> = keys
        .iter()
        .enumerate()
        .map(|(i, k)| Reverse((i % 4, k.as_str())))
        .collect();
    let mut sorted: Vec<_> = pending.iter().map(|v| v.0).collect();
    sorted.sort_unstable();
    let cancel = AtomicBool::new(false);
    let mut checked = Vec::new();
    let selected = native_batch(pending.clone(), &cancel, |item| {
        checked.push(item);
        // Skip a whole group plus a few entries with the same check date.
        (checked.len() > 137).then_some(item.1)
    });
    let end = 137 + NATIVE_BACKFILL_LIMIT;
    assert_eq!(checked, sorted[..end]);
    assert_eq!(selected, sorted[137..end].iter().map(|v| v.1).collect());
    let mut calls = 0;
    let partial = native_batch(pending, &cancel, |(_, key)| {
        calls += 1;
        cancel.store(true, Ordering::Relaxed);
        Some(key)
    });
    assert_eq!((calls, partial.len()), (1, 1));
}

#[test]
fn scan_snapshot_keeps_provider_requests_and_missing_history_across_windows() {
    let mut library = AxonDirectoryCatalog::default();
    let mut missing = BTreeMap::new();
    let mut native = super::tests::sweetpea_episode(Path::new("Épisode.mkv"), 2, "", 0);
    native.set_manual_match(true);
    if let AxonCatalogRecord::TvSeriesEpisode {
        episode_tmdb_id,
        episode_name,
        ..
    } = &mut native
    {
        *episode_tmdb_id = "701".into();
        *episode_name = "A New Beginning".into();
    }
    let mut absolute = super::tests::sweetpea_episode(Path::new("Story.mkv"), 4, "", 7);
    if let AxonCatalogRecord::TvSeriesEpisode { season_number, .. } = &mut absolute {
        *season_number = None;
    }
    assert!(absolute.set_episode_imdb_id("tt1000004"));
    let row_count = crate::Core::parallel::ROW_BATCH + 257;
    for i in 0..row_count {
        let mut entry = if i % 2 == 0 {
            native.clone()
        } else {
            absolute.clone()
        };
        entry.set_added_unix_secs(i as u64 + 1);
        let key = format!("Show/{i:05}.mkv");
        if i % 19 == 0 {
            missing.insert(key, entry);
        } else {
            library.entries.insert(key, entry);
        }
    }
    // A stale visible duplicate must not replace the missing row at the
    // join between the ordinary and the recovery parts of the snapshot.
    library
        .entries
        .insert("Show/00000.mkv".into(), absolute.clone());
    let snapshot = snapshot_with_missing(&library, &missing);
    assert_eq!(snapshot.len(), row_count);
    for (key, entry) in &snapshot {
        let source = missing.get(key).unwrap_or_else(|| &library.entries[key]);
        assert_eq!(entry.file_path, source.file_path());
        assert_eq!(entry.added_unix_secs, source.added_unix_secs());
        assert_eq!(entry.native_episode, NativeEpisode::from_record(source));
        assert_eq!(entry.episode_to_rate, episode_to_rate(source));
        assert!(entry.episode_to_rate.is_some());
        assert_eq!(
            entry.absolute_page,
            (!entry.manual).then_some((1000001, 1000004, 4))
        );
    }
    missing.clear();
    library.entries.clear();
    assert!(snapshot["Show/00000.mkv"].native_episode.is_some());
    assert_eq!(snapshot["Show/00000.mkv"].added_unix_secs, 1);
}

#[test]
fn interleaved_walk_keeps_untimed_rows_and_rechecks_an_exchange_at_the_end() {
    let root = scratch_dir("worker-join");
    let key = |i| format!("Film{i:03}.2001.mkv");
    for i in (0..257).rev() {
        touch(&root, &key(i), i + 1);
    }
    let mut library = AxonDirectoryCatalog::default();
    let first = ordered(&request(&root, ScanSnapshot::new()), 1);
    apply_scan_result(&mut library, &first);
    for (i, row) in library.entries.values_mut().enumerate() {
        row.set_manual_match(true);
        row.set_added_unix_secs(101 + i as u64);
    }
    // An unrecorded time is no reason to look up this title again.
    let untimed = library.entries.get_mut(&key(128)).unwrap();
    untimed.set_fingerprint(FileFingerprint {
        modified_unix_secs: 0,
        ..*untimed.fingerprint()
    });
    for i in (0..257).step_by(4) {
        touch(&root, &format!("Film{i:03}B.2001.mkv"), 1000 + i);
    }
    for i in [0, 129, 254] {
        fs::remove_file(root.join(key(i))).unwrap();
    }
    let a = key(255);
    let b = key(256);
    let temp = root.join("temp");
    fs::rename(root.join(&a), &temp).unwrap();
    fs::rename(root.join(&b), root.join(&a)).unwrap();
    fs::rename(temp, root.join(&b)).unwrap();
    let req = request(&root, snapshot_of(&library));
    let run = |workers| {
        let result = ordered(&req, workers);
        assert_eq!(result.exchanged[&a], b);
        assert_eq!(result.exchanged[&b], a);
        let mut live = library.clone();
        let changes = apply_scan_result(&mut live, &result);
        assert_eq!((changes.added, changes.pruned, changes.moved), (65, 3, 2));
        assert_eq!(live.entries[&a].added_unix_secs(), 101 + 256);
        assert_eq!(live.entries[&b].added_unix_secs(), 101 + 255);
        let retained = &live.entries[&key(128)];
        assert!(retained.is_manual_match());
        assert_eq!(retained.added_unix_secs(), 101 + 128);
        assert_ne!(retained.fingerprint().modified_unix_secs, 0);
        live
    };
    assert_eq!(run(1), run(8));
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn preparing_names_is_lazy_bounded_and_discards_pending_names_on_cancel() {
    use std::sync::atomic::AtomicUsize;

    let rows: Vec<_> = (0..385usize).collect();
    for batch in [false, true] {
        let seen = AtomicUsize::new(0);
        let stop = AtomicBool::new(false);
        let mut pending = prepare_names(&rows, batch, &stop, |&i| {
            seen.fetch_add(1, Ordering::Relaxed);
            i
        });
        assert_eq!(seen.load(Ordering::Relaxed), 0);
        for i in 0..259 {
            assert_eq!(pending.next(), Some(i));
            let count = seen.load(Ordering::Relaxed);
            assert!(count <= i + if batch { 128 } else { 1 });
        }
        let before = seen.load(Ordering::Relaxed);
        stop.store(true, Ordering::Relaxed);
        assert_eq!(pending.next(), None);
        assert_eq!(seen.load(Ordering::Relaxed), before);

        let cancelled = AtomicBool::new(false);
        let mut during = prepare_names(&rows, batch, &cancelled, |&i| {
            if i == 0 {
                cancelled.store(true, Ordering::Relaxed);
            }
            i
        });
        assert_eq!(during.next(), None);
    }
}

#[test]
fn sparse_first_reads_stay_with_their_titles_across_prepared_name_windows() {
    let root = scratch_dir("sparse-first-reads");
    let key = |i| format!("Cedar.{i:03}.2002.mkv");
    for i in 0..269 {
        touch(&root, &key(i), 100 + i);
    }
    let first = ordered(&request(&root, ScanSnapshot::new()), 1);
    let mut live = AxonDirectoryCatalog::default();
    apply_scan_result(&mut live, &first);
    let mut snapshot = snapshot_of(&live);
    snapshot.retain(|name, _| {
        [0, 2, 81, 127, 128, 222, 267]
            .iter()
            .any(|&i| *name == key(i))
    });
    // A library imported without file numbers has no exchange pass.
    for row in snapshot.values_mut() {
        row.fingerprint = row.fingerprint.with_object(None);
    }
    let req = request(&root, snapshot);
    for workers in [1, 2, 8] {
        let scan = ordered(&req, workers);
        assert_eq!(scan.resolved.len(), 269);
        for (i, (name, row)) in scan.resolved.iter().enumerate() {
            assert_eq!(name, &key(i));
            assert_eq!(row.fingerprint().size_bytes, (100 + i) as u64);
            assert_eq!(row.raw_filename(), name);
        }
    }
    // Even when the filename has already been parsed, a single reader
    // must not fetch a new file's metadata before the preceding callback.
    let late = key(129);
    let scan = offline(&req, 1, |event| {
        if event.total != 0 && event.current == 129 {
            fs::write(root.join(&late), b"replaced").unwrap();
        }
    });
    let (name, row) = &scan.resolved[129];
    assert_eq!(name, &late);
    assert_eq!(row.fingerprint().size_bytes, 8);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn approval_indexes_only_the_smaller_side_and_keeps_case_alias_order() {
    let cancel = AtomicBool::new(false);
    // These aliases sort on opposite sides of a full projection window.
    let mut seen: BTreeSet<_> = (0..crate::Core::parallel::ROW_BATCH + 7)
        .map(|i| format!("Films/Film.{i:05}.mkv"))
        .collect();
    seen.insert("ARC/Été.mkv".into());
    seen.insert("arc/été.MKV".into());
    seen.insert("Ångström/Film.mkv".into());
    let missing = vec![
        "Arc/ÉTÉ.MKV".to_owned(),
        "ångström/FILM.MKV".to_owned(),
        "Absent.mkv".to_owned(),
    ];
    let sparse = review_case_aliases(&seen, &missing, &cancel).unwrap();
    assert_eq!(sparse.len(), 3);
    assert_eq!(sparse["arc/été.mkv"], Some("arc/été.MKV"));
    assert_eq!(sparse["ångström/film.mkv"], Some("Ångström/Film.mkv"));
    assert_eq!(sparse["absent.mkv"], None);
    assert!(!sparse.contains_key("films/film.00000.mkv"));

    let mut many = missing.clone();
    many.extend((0..seen.len()).map(|i| format!("Lost/{i}.mkv")));
    let dense = review_case_aliases(&seen, &many, &cancel).unwrap();
    assert_eq!(dense.len(), seen.len() - 1);
    for key in missing {
        let folded = key.to_lowercase();
        assert_eq!(sparse[&folded], dense.get(&folded).copied().flatten());
    }
    assert!(review_case_aliases(&seen, &[], &cancel).unwrap().is_empty());
    cancel.store(true, Ordering::Relaxed);
    assert!(review_case_aliases(&seen, &many, &cancel).is_none());
}

#[test]
fn approval_rejects_protected_or_unseen_destinations_at_batch_boundaries() {
    let root = library("worker-review-keys");
    let req = request(&root, ScanSnapshot::new());
    let mut scan = ordered(&req, 8);
    // Keep the same files and timestamps for each review. A valid stamp
    // alone must never override the walk's ownership or protection flags.
    for position in [
        0,
        WALK_PROGRESS_EVERY - 1,
        WALK_PROGRESS_EVERY,
        scan.resolved.len() - 1,
    ] {
        let key = scan.resolved[position].0.clone();
        assert!(scan.seen_keys.remove(&key));
        assert!(!review_still_valid(&scan, &[], &req.cancel));
        scan.seen_keys.insert(key.clone());
        scan.deferred_renames.insert(key.clone());
        assert!(!review_still_valid(&scan, &[], &req.cancel));
        scan.deferred_renames.remove(&key);
    }
    assert!(review_still_valid(&scan, &[], &req.cancel));
    fs::remove_dir_all(root).unwrap();
}
