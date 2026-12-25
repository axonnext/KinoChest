//! Fix Match for a video, or for a whole show from its context menu: which videos it is for,
//! what can be applied to every episode of a show, and what the status line says once it is
//! done. The dialog, the searches, and the services' lookups are the app's; each episode is
//! matched by its own season and episode numbers, as one episode's Fix Match is.

pub(crate) mod review;
pub(crate) mod services;
use crate::Core::{
    media_identity::{self, Identity, plain_parent},
    models::{AxonCatalogRecord, AxonDirectoryCatalog, FileFingerprint, library_path},
    omdb::normalize_imdb_id,
    parallel,
    parser::{ParsedMediaFilename, parse_video_path, split_number_of},
    shelf::{CoverTarget, cover_target, series_episodes, series_title_and_count},
    tmdb::TmdbRef,
};
use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

/// A lookup can discover a file number that the catalogue lacked. Never
/// discard a known number or use an unknown timestamp to approve a match.
pub fn same_file(expected: FileFingerprint, observed: FileFingerprint) -> bool {
    expected.modified_unix_secs != 0 && crate::Core::scanner::cached_file(expected, observed)
}

/// Run on the Fix Match worker before lookup and again after all lookups.
/// A path redirected to the original file can still have the same fingerprint.
pub fn verify_file(
    root: &Path,
    path: &Path,
    expected: FileFingerprint,
) -> Result<FileFingerprint, String> {
    if plain_parent(root, path)
        && let Ok(id) = Identity::capture(root, path, false)
        && id.matches_catalog(&expected)
    {
        Ok(id.fingerprint())
    } else {
        Err(
            "The video changed or could not be verified. Rescan the library before using Fix Match again."
                .into(),
        )
    }
}

/// The videos a Fix Match is for, by the key its dialog was opened with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Targets {
    /// Their record keys: one, or every episode of a show (in season and episode order).
    pub keys: Vec<String>,
    /// For every episode of a show (its dialog opened from the show's context menu).
    pub whole_show: bool,
}

/// What a Fix Match key covers: a record key (tried first, as a folder in a library could be
/// named like a cover key) is that video, a movie's cover key its movie, and a series' cover key
/// every episode of the show. No keys when the catalog no longer has them.
pub fn targets(catalog: &AxonDirectoryCatalog, key: &str) -> Targets {
    let one = |record_key: &str| Targets {
        keys: catalog
            .entries
            .contains_key(record_key)
            .then(|| record_key.to_string())
            .into_iter()
            .collect(),
        whole_show: false,
    };
    if catalog.entries.contains_key(key) {
        return one(key);
    }
    match cover_target(key) {
        Some(CoverTarget::Movie(record_key)) => one(record_key),
        Some(CoverTarget::Series(group)) => Targets {
            keys: series_episodes(catalog, group)
                .into_iter()
                .map(|(key, _)| key.clone())
                .collect(),
            whole_show: true,
        },
        None => one(key),
    }
}

/// What the user actually opened Fix Match for. A background rescan can replace
/// a file or change membership of a series while the dialogue is still open.
#[derive(Debug, PartialEq, Eq)]
pub struct Selection {
    root: String,
    subject: String,
    pub targets: Targets,
    files: Vec<SelectedFile>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct SelectedFile {
    pub fingerprint: FileFingerprint,
    group: Option<String>,
    episode: Option<(Option<u32>, u32)>,
    manual: bool,
}

impl SelectedFile {
    /// A show lookup needs a position. A prior episode correction can be
    /// the only source of that position, or supersede a mislabelled file.
    /// A newly chosen episode page or ID still takes precedence at lookup.
    /// The day in a daily show's name says more than a number of another
    /// show, and the scan has read `205` together with the files beside it.
    pub fn lookup_input(&self, path: &Path, folder: &Path) -> ParsedMediaFilename {
        let mut parsed = parse_video_path(path, Some(folder));
        if let Some((season, number)) = self.episode
            && parsed.aired().is_none()
            && (self.manual || split_number_of(path, Some(folder)) == Some(number))
        {
            parsed.season = season;
            parsed.episode = Some(number);
        }
        parsed
    }
}

impl Selection {
    pub fn capture(catalog: &AxonDirectoryCatalog, key: &str) -> Self {
        let targets = targets(catalog, key);
        let mut files = Vec::with_capacity(targets.keys.len());
        parallel::project(
            targets.keys.iter(),
            128,
            |key| {
                let record = &catalog.entries[key];
                SelectedFile {
                    fingerprint: *record.fingerprint(),
                    group: catalog.series_links.key(record),
                    episode: record.episode_numbers(),
                    manual: record.is_manual_match(),
                }
            },
            |file| files.push(file),
        );
        Self {
            root: catalog.root_identity.clone(),
            subject: key.to_owned(),
            targets,
            files,
        }
    }

    /// Carry the reviewed file identities and numbers together to the worker.
    pub fn into_work(self) -> (Targets, HashMap<String, SelectedFile>) {
        let files = self.targets.keys.iter().cloned().zip(self.files).collect();
        (self.targets, files)
    }
}

/// A video of the selection, and the record found for it.
pub(crate) type MatchResult = (String, Result<AxonCatalogRecord, String>);

/// Parse a bounded group of filenames together. Keep the live file check
/// next to its lookup and release all helpers before asking a provider.
/// None means cancellation, including cancellation during the final check.
pub(crate) fn resolve_selection(
    folder: &Path,
    drive: &str,
    targets: Targets,
    expected: &HashMap<String, SelectedFile>,
    imdb_id: Option<&str>,
    cancel: &AtomicBool,
    mut lookup: impl FnMut(
        &Path,
        &ParsedMediaFilename,
        FileFingerprint,
    ) -> Result<AxonCatalogRecord, String>,
) -> Option<Vec<MatchResult>> {
    let total = targets.keys.len();
    let mut results = Vec::with_capacity(total);
    let mut keys = targets.keys.into_iter();
    let stopped = || cancel.load(Ordering::Relaxed);
    let parse = |key: String| {
        let path = library_path(folder, &key);
        let selected = &expected[&key];
        (
            key,
            selected.lookup_input(&path, folder),
            path,
            selected.fingerprint,
        )
    };
    while keys.len() != 0 {
        if stopped() {
            return None;
        }
        let batch: Vec<_> = keys.by_ref().take(128).collect();
        let width = batch.len() / 32;
        for (key, parsed, path, stamp) in parallel::map_owned_limit(batch, width, parse) {
            if stopped() {
                return None;
            }
            let checked = media_identity::check_root(folder, drive)
                .map_err(|e| e.to_string())
                .and_then(|()| verify_file(folder, &path, stamp));
            if stopped() {
                return None;
            }
            let outcome = checked.and_then(|fp| lookup(&path, &parsed, fp));
            if stopped() {
                return None;
            }
            // A movie or another show invalidates the entire selection,
            // even when earlier lookups succeeded or a file was missing.
            if targets.whole_show
                && let Ok(record) = &outcome
                && let Some(problem) = not_a_show(record, imdb_id, total)
            {
                return Some(vec![(key, Err(problem))]);
            }
            results.push((key, outcome));
        }
    }

    // A file may have changed while later episodes were being looked up.
    // Check both sides of this pass for a disconnected or exchanged drive.
    let mut same_drive = media_identity::check_root(folder, drive).is_ok();
    if same_drive {
        let width = if results.len() < 32 {
            1
        } else {
            crate::Core::resources::io_limit(folder)
        };
        let unchanged = |(key, outcome): &MatchResult| {
            outcome.as_ref().map_or(true, |record| {
                verify_file(folder, &library_path(folder, key), *record.fingerprint()).is_ok()
            })
        };
        let changed: Vec<_> = parallel::ordered(&results, width, cancel, &unchanged)
            .enumerate()
            .filter_map(|(i, ok)| (!ok).then_some(i))
            .collect();
        if stopped() {
            return None;
        }
        for i in changed {
            results[i].1 = Err("The video changed during Fix Match. Rescan it first.".into());
        }
        same_drive = media_identity::check_root(folder, drive).is_ok();
    }
    if !same_drive {
        for (_, outcome) in &mut results {
            if outcome.is_ok() {
                *outcome =
                    Err("The library drive changed during Fix Match. Rescan it first.".into());
            }
        }
    }
    (!stopped()).then_some(results)
}

/// What a show's Fix Match dialog names in place of a file: `Breaking Bad (2008 - 2013) · 62
/// episodes`. `None` when the show has no episode in the catalog.
pub fn show_subject(catalog: &AxonDirectoryCatalog, group_key: &str) -> Option<String> {
    let (title, count) = series_title_and_count(catalog, group_key)?;
    Some(match count {
        1 => format!("{title} · 1 episode"),
        count => format!("{title} · {count} episodes"),
    })
}

/// A title chosen on TMDB for a whole show: the show, on which each episode is found by its own
/// numbers. An episode's page stands for its show; a movie's cannot stand for every episode.
pub fn tmdb_show(chosen: TmdbRef) -> Result<TmdbRef, String> {
    match chosen {
        TmdbRef::Movie(_) => {
            Err("That is a movie on TMDB, not a show: choose the show.".to_string())
        }
        TmdbRef::Show { id, .. } | TmdbRef::Either(id) => Ok(TmdbRef::Show { id, episode: None }),
    }
}

/// Checks that a bulk match produced an episode of the selected series. The provider
/// validates the selected series before any files are processed.
pub fn not_a_show(
    record: &AxonCatalogRecord,
    imdb_id: Option<&str>,
    _episodes: usize,
) -> Option<String> {
    match record {
        AxonCatalogRecord::Movie { .. } => {
            Some("That is a movie, not a show: choose the show.".to_string())
        }
        AxonCatalogRecord::TvSeriesEpisode {
            episode_imdb_id,
            series_imdb_id,
            ..
        } => {
            let Some(chosen) = normalize_imdb_id(imdb_id?) else {
                return Some("Enter a valid series IMDb ID.".into());
            };
            if chosen == *episode_imdb_id {
                return Some(format!(
                    "{episode_imdb_id} is one episode's IMDb ID: paste the show's."
                ));
            }
            if chosen != *series_imdb_id {
                return Some("The provider returned an episode of a different show.".into());
            }
            None
        }
    }
}

/// The status line once a Fix Match is done: `updated` videos matched again and `failed` that
/// could not be (`first_error` saying why), of the `total` it was for, one video or (`whole_show`)
/// every episode of a show. Videos deleted while it ran are neither.
pub fn outcome_message(
    updated: usize,
    failed: usize,
    first_error: Option<&str>,
    whole_show: bool,
    total: usize,
) -> String {
    let why = first_error.unwrap_or("no reason was given");
    match (updated, failed) {
        (0, 0) if whole_show => "That show is no longer in the catalogue.".to_string(),
        (0, 0) => "That video is no longer in the catalogue.".to_string(),
        (0, _) => format!("Fix Match failed: {why}"),
        (_, 0) if !whole_show || total == 1 => "Match updated.".to_string(),
        (_, 0) if updated == total => format!("Match updated for all {total} episodes."),
        (_, 0) => format!("Match updated for {updated} of the {total} episodes."),
        (_, _) => format!(
            "Match updated for {updated} of the {total} episodes; {failed} could not be \
             matched: {why}"
        ),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::Core::{
        merge,
        models::ExtendedDetails,
        shelf::{movie_cover_key, series_cover_key},
    };

    #[test]
    fn fix_match_can_learn_a_file_number_but_cannot_lose_or_change_one() {
        let stamp = FileFingerprint {
            size_bytes: 46,
            modified_unix_secs: 123,
            modified_subsec_nanos: 41,
            object: None,
        };
        let known = stamp.with_object(Some([10, 11]));
        assert!(same_file(stamp, known));
        assert!(same_file(known, known));
        assert!(!same_file(known, stamp));
        assert!(!same_file(known, stamp.with_object(Some([10, 12]))));
        assert!(!same_file(known, stamp.with_object(Some([12, 11]))));
        let mut changed = known;
        changed.modified_subsec_nanos += 1;
        assert!(!same_file(stamp, changed));
        assert!(!same_file(FileFingerprint::default(), known));
        let undated = FileFingerprint {
            modified_unix_secs: 0,
            ..known
        };
        assert!(!same_file(undated, undated));
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn fix_match_rechecks_the_selected_file_after_lookup() {
        use crate::Core::scanner::compute_fingerprint;
        use std::{fs, time::SystemTime};

        let stamp = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root =
            std::env::temp_dir().join(format!("kinochest-fix-{}-{stamp}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let library = root.join("Library");
        fs::create_dir(&library).unwrap();
        let file = library.join("Movie.mkv");
        fs::write(&file, b"first").unwrap();
        let expected = compute_fingerprint(&file).unwrap();
        let modified = fs::metadata(&file).unwrap().modified().unwrap();
        verify_file(&library, &file, expected).unwrap();
        assert_eq!(
            verify_file(&library, &file, expected.content_stamp()).unwrap(),
            expected
        );
        assert!(verify_file(&library, &file, FileFingerprint::default()).is_err());

        // Keep the original alive so that the replacement gets another file number.
        let moved = root.join("Moved.mkv");
        fs::rename(&file, &moved).unwrap();
        assert!(verify_file(&library, &file, expected).is_err());
        fs::write(&file, b"other").unwrap();
        fs::File::options()
            .write(true)
            .open(&file)
            .unwrap()
            .set_modified(modified)
            .unwrap();
        assert_eq!(
            compute_fingerprint(&file).unwrap().content_stamp(),
            expected.content_stamp()
        );
        assert!(verify_file(&library, &file, expected).is_err());

        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            fs::remove_file(&file).unwrap();
            symlink(&moved, &file).unwrap();
            assert_eq!(compute_fingerprint(&file), Some(expected));
            assert!(verify_file(&library, &file, expected).is_err());
            symlink(&root, library.join("Linked")).unwrap();
            let redirected = library.join("Linked/Moved.mkv");
            assert_eq!(compute_fingerprint(&redirected), Some(expected));
            assert!(verify_file(&library, &redirected, expected).is_err());
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(any(unix, windows))]
    fn with_show(count: u32, run: impl FnOnce(&Path, &str, &AxonDirectoryCatalog)) {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "kinochest-rematch-{}-{count}-{stamp}",
            std::process::id()
        ));
        std::fs::create_dir(&root).unwrap();
        let mut catalog = AxonDirectoryCatalog::default();
        for n in (1..=count).rev() {
            let key = format!("Northern.S01E{n:03}.mkv");
            let path = root.join(&key);
            std::fs::write(&path, b"source").unwrap();
            let mut row = episode(1, n, "");
            row.set_fingerprint(crate::Core::scanner::compute_fingerprint(&path).unwrap());
            catalog.entries.insert(key, row);
        }
        catalog.reindex_series();
        let drive = media_identity::root_id(&root).unwrap();
        run(&root, &drive, &catalog);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn whole_show_preparation_checks_each_live_file_before_and_after_ordered_lookups() {
        crate::Core::resources::worker_limit();
        with_show(263, |root, drive, catalog| {
            let (targets, expected) =
                Selection::capture(catalog, &series_cover_key("id:tt0903747")).into_work();
            assert_eq!(targets.keys.len(), 263);
            let caller = std::thread::current().id();
            let mut calls = Vec::new();
            let results = resolve_selection(
                root,
                drive,
                targets,
                &expected,
                Some("tt0903747"),
                &AtomicBool::new(false),
                |path, parsed, stamp| {
                    assert_eq!(caller, std::thread::current().id());
                    let n = parsed.episode.unwrap();
                    assert_eq!(parsed.season, Some(1));
                    assert_eq!(path, root.join(format!("Northern.S01E{n:03}.mkv")));
                    calls.push(n);
                    if n == 127 {
                        // The next item has been parsed, but is no longer the reviewed file.
                        std::fs::write(root.join("Northern.S01E128.mkv"), b"new copy").unwrap();
                    }
                    if n == 129 {
                        return Err("Lookup unavailable".into());
                    }
                    if n == 263 {
                        std::fs::remove_file(root.join("Northern.S01E001.mkv")).unwrap();
                        std::fs::write(root.join("Northern.S01E256.mkv"), b"different").unwrap();
                    }
                    let mut row = episode(1, n, "");
                    row.set_fingerprint(stamp);
                    Ok(row)
                },
            )
            .unwrap();
            assert_eq!(calls, (1..=263).filter(|n| *n != 128).collect::<Vec<_>>());
            assert_eq!(results.len(), 263);
            for (i, (key, outcome)) in results.iter().enumerate() {
                let n = i + 1;
                assert_eq!(key, &format!("Northern.S01E{n:03}.mkv"));
                assert_eq!(outcome.is_err(), matches!(n, 1 | 128 | 129 | 256), "{key}");
            }
            assert_eq!(results[128].1.as_ref().unwrap_err(), "Lookup unavailable");
        });
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn cancelled_misdirected_or_offline_show_cannot_publish_partial_results() {
        with_show(71, |root, drive, catalog| {
            let select =
                || Selection::capture(catalog, &series_cover_key("id:tt0903747")).into_work();
            let (targets, expected) = select();
            let cancel = AtomicBool::new(false);
            let mut calls = 0;
            let stopped =
                resolve_selection(root, drive, targets, &expected, None, &cancel, |_, _, _| {
                    calls += 1;
                    if calls == 33 {
                        cancel.store(true, Ordering::Relaxed);
                    }
                    Ok(episode(1, calls, ""))
                });
            assert_eq!(calls, 33);
            assert!(stopped.is_none());
            cancel.store(false, Ordering::Relaxed);
            let (targets, expected) = select();
            let bad = resolve_selection(
                root,
                drive,
                targets,
                &expected,
                None,
                &cancel,
                |_, parsed, _| {
                    let n = parsed.episode.unwrap();
                    if n == 65 {
                        Ok(movie("Wrong kind"))
                    } else {
                        Ok(episode(1, n, ""))
                    }
                },
            )
            .unwrap();
            assert_eq!(bad.len(), 1);
            assert!(bad[0].1.as_ref().unwrap_err().contains("movie"));
            let (targets, expected) = select();
            let offline = resolve_selection(
                root,
                "another drive",
                targets,
                &expected,
                None,
                &cancel,
                |_, _, _| panic!("must not contact a provider for a missing drive"),
            )
            .unwrap();
            assert_eq!(offline.len(), 71);
            assert!(offline.iter().all(|(_, answer)| answer.is_err()));
        });
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn changed_library_root_after_final_lookup_vetoes_every_successful_match() {
        with_show(33, |root, drive, catalog| {
            let (targets, expected) =
                Selection::capture(catalog, &series_cover_key("id:tt0903747")).into_work();
            let moved = root.with_extension("moved");
            let result = resolve_selection(
                root,
                drive,
                targets,
                &expected,
                None,
                &AtomicBool::new(false),
                |_, parsed, stamp| {
                    let n = parsed.episode.unwrap();
                    let mut row = episode(1, n, "");
                    row.set_fingerprint(stamp);
                    if n == 33 {
                        std::fs::rename(root, &moved).unwrap();
                        std::fs::create_dir(root).unwrap();
                    }
                    Ok(row)
                },
            )
            .unwrap();
            std::fs::remove_dir_all(moved).unwrap();
            assert_eq!(result.len(), 33);
            assert!(
                result
                    .iter()
                    .all(|(_, r)| r.as_ref().unwrap_err().contains("drive changed"))
            );
        });
    }
    fn movie(title: &str) -> AxonCatalogRecord {
        AxonCatalogRecord::Movie {
            title: title.into(),
            year: "1995".into(),
            imdb_id: "tt0113277".into(),
            imdb_url: "https://www.imdb.com/title/tt0113277/".into(),
            raw_filename: format!("{title}.mkv"),
            file_path: String::new(),
            watched: false,
            fingerprint: FileFingerprint::default(),
            details: ExtendedDetails::default(),
            manual_match: false,
            last_lookup_unix_secs: 1,
            shelf_genre: String::new(),
            tmdb_id: String::new(),
            omdb_pending: false,
            imdb_rated_unix_secs: 0,
            collection: String::new(),
            collection_tmdb_id: String::new(),
            collection_checked_unix_secs: 0,
            scores_checked_unix_secs: 0,
            added_unix_secs: 0,
        }
    }

    fn episode(season: u32, number: u32, imdb_id: &str) -> AxonCatalogRecord {
        AxonCatalogRecord::TvSeriesEpisode {
            show_name: "Breaking Bad".into(),
            year_display: "2008 - 2013".into(),
            series_imdb_id: "tt0903747".into(),
            series_imdb_url: "https://www.imdb.com/title/tt0903747/".into(),
            episode_name: format!("Episode {number}"),
            season_number: Some(season),
            episode_number: number,
            episode_imdb_id: imdb_id.into(),
            episode_imdb_url: String::new(),
            raw_filename: format!("Breaking.Bad.S0{season}E0{number}.mkv"),
            file_path: String::new(),
            watched: false,
            fingerprint: FileFingerprint::default(),
            details: ExtendedDetails::default(),
            manual_match: false,
            last_lookup_unix_secs: 1,
            shelf_genre: String::new(),
            series_tvdb_id: String::new(),
            episode_tvdb_id: String::new(),
            omdb_pending: false,
            series_tmdb_id: String::new(),
            episode_tmdb_id: String::new(),
            series_plot: String::new(),
            series_imdb_rating: String::new(),
            imdb_rated_unix_secs: 0,
            imdb_listed_unix_secs: 0,
            added_unix_secs: 0,
        }
    }

    fn library() -> AxonDirectoryCatalog {
        let mut catalog = AxonDirectoryCatalog::default();
        for (key, record) in [
            ("Heat.mkv", movie("Heat")),
            ("BB/s2e1.mkv", episode(2, 1, "")),
            ("BB/s1e2.mkv", episode(1, 2, "")),
            ("BB/s1e1.mkv", episode(1, 1, "tt0959621")),
        ] {
            catalog.entries.insert(key.to_string(), record);
        }
        catalog
    }

    #[test]
    fn a_video_is_one_record_and_a_show_every_episode() {
        let catalog = library();
        let heat = targets(&catalog, "Heat.mkv");
        assert_eq!(
            (heat.keys.as_slice(), heat.whole_show),
            (&["Heat.mkv".to_string()][..], false)
        );
        assert_eq!(targets(&catalog, &movie_cover_key("Heat.mkv")), heat);
        let show = targets(&catalog, &series_cover_key("id:tt0903747"));
        assert!(show.whole_show);
        assert_eq!(show.keys, ["BB/s1e1.mkv", "BB/s1e2.mkv", "BB/s2e1.mkv"]);
        // Gone: nothing to apply to.
        assert!(targets(&catalog, "gone.mkv").keys.is_empty());
        let gone = targets(&catalog, &series_cover_key("id:tt0000000"));
        assert!(gone.keys.is_empty() && gone.whole_show);

        assert_eq!(
            show_subject(&catalog, "id:tt0903747").as_deref(),
            Some("Breaking Bad (2008 - 2013) · 3 episodes")
        );
        assert_eq!(show_subject(&catalog, "id:tt0000000"), None);
    }

    #[test]
    fn fix_match_tracks_the_files_seen_when_its_dialogue_opened() {
        let mut catalog = library();
        let file = "Heat.mkv";
        let show = series_cover_key("id:tt0903747");
        let movie_choice = Selection::capture(&catalog, file);
        let show_choice = Selection::capture(&catalog, &show);
        catalog.entries.get_mut(file).unwrap().set_watched(true);
        assert_eq!(movie_choice, Selection::capture(&catalog, file));
        catalog.entries.get_mut(file).unwrap().set_fingerprint(
            crate::Core::models::FileFingerprint {
                size_bytes: 42,
                modified_unix_secs: 11,
                modified_subsec_nanos: 0,
                object: None,
            },
        );
        assert_ne!(movie_choice, Selection::capture(&catalog, file));
        assert_eq!(show_choice, Selection::capture(&catalog, &show));
        catalog
            .entries
            .insert("BB/s2e2.mkv".into(), episode(2, 2, ""));
        assert_ne!(show_choice, Selection::capture(&catalog, &show));
        catalog.entries.remove("BB/s2e2.mkv");
        catalog.root_identity = "different volume".into();
        assert_ne!(show_choice, Selection::capture(&catalog, &show));
    }

    pub(crate) const LOCAL_EPISODE: &str = "Breaking Bad/Breaking.Bad.2008.S01E02.mkv";

    pub(crate) fn first_episode_correction() -> (AxonDirectoryCatalog, AxonCatalogRecord) {
        use crate::Core::{
            omdb::OmdbClient,
            rematch::services::{Chosen, FixMatchServices},
            tmdb::TmdbToken,
            tvdb::TvdbCredentials,
        };
        use std::sync::{Arc, atomic::AtomicBool};

        let root = Path::new("TV");
        let path = root.join(LOCAL_EPISODE);
        let fp = FileFingerprint {
            size_bytes: 140,
            modified_unix_secs: 11,
            object: Some([4, 7]),
            ..Default::default()
        };
        let mut local = crate::Core::omdb::unmatched_record(
            &parse_video_path(&path, Some(root)),
            crate::Core::omdb::FileFacts::new(&path, fp),
            0,
        );
        assert_eq!(local.episode_numbers(), Some((Some(1), 2)));
        assert_eq!(local.start_year_num(), 2008);
        assert!(!local.has_match());
        local.set_added_unix_secs(123);
        local.set_title_imdb_rating("6.4");
        let mut catalog = AxonDirectoryCatalog {
            library_root: root.display().to_string(),
            ..Default::default()
        };
        catalog.entries.insert(LOCAL_EPISODE.into(), local);
        catalog.reindex_series();
        let (_, files) = Selection::capture(&catalog, LOCAL_EPISODE).into_work();

        // The chosen episode has no rating. Neither the former position's
        // rating nor the parent series' score belongs to the corrected row.
        let child = r#"{"Response":"True","Type":"episode","Title":"Third","imdbID":"tt1000003","seriesID":"tt0903747","Season":"1","Episode":"3","imdbRating":"N/A"}"#;
        let parent = r#"{"Response":"True","Type":"series","Title":"Breaking Bad","Year":"2008–2013","Genre":"Crime","imdbID":"tt0903747","imdbRating":"8.7"}"#;
        let (base, server) = crate::Core::test_server::serve(vec![
            ("GET", "i=tt1000003", 200, child.into()),
            ("GET", "i=tt0903747", 200, parent.into()),
        ]);
        let mut services = FixMatchServices::new(
            "key".into(),
            TvdbCredentials::new("", ""),
            TmdbToken::new(""),
            Arc::new(AtomicBool::new(false)),
        );
        services.omdb = OmdbClient::with_endpoint("key".into(), None, base, true);
        let fresh = services
            .apply(
                &Chosen::Imdb("tt1000003".into()),
                &path,
                &files[LOCAL_EPISODE].lookup_input(&path, root),
                fp,
            )
            .unwrap();
        assert_eq!(server.lock().unwrap().len(), 2);
        assert!(same_file(fp, *fresh.fingerprint()));
        // Apply the live choices, including edits made after opening Fix Match.
        let current = catalog.entries.get_mut(LOCAL_EPISODE).unwrap();
        current.set_shelf_genre("Mystery".into());
        current.set_watched(true);
        (catalog, fresh)
    }

    #[test]
    fn a_first_episode_correction_defers_to_the_destination_shows_genre() {
        let (mut catalog, mut fresh) = first_episode_correction();
        let other = "Breaking Bad/Breaking.Bad.S01E04.mkv";
        let mut sibling = episode(1, 4, "tt1000004");
        sibling.set_file_path(Path::new("TV").join(other).display().to_string());
        sibling.set_shelf_genre("Drama".into());
        sibling.set_title_imdb_rating("8.1");
        catalog.entries.insert(other.into(), sibling.clone());
        catalog.reindex_series();
        let shelves = merge::series_shelves(&catalog);
        merge::keep_live_choices(&mut fresh, &catalog.entries[LOCAL_EPISODE]);
        catalog.entries.insert(LOCAL_EPISODE.into(), fresh);
        merge::apply_series_shelves(&mut catalog, &shelves, &Default::default());
        let saved = &catalog.entries[LOCAL_EPISODE];
        assert_eq!(saved.shelf_genre(), "Drama");
        assert!(saved.details().imdb_rating.is_empty());
        assert_eq!(catalog.entries[other], sibling);
    }

    #[test]
    fn a_first_episode_correction_rejects_unrelated_or_automatic_genre_transfers() {
        let (catalog, fresh) = first_episode_correction();
        let current = &catalog.entries[LOCAL_EPISODE];
        let mut automatic = fresh.clone();
        automatic.set_manual_match(false);
        let mut replacement = fresh.clone();
        replacement.set_fingerprint(fresh.fingerprint().with_object(Some([4, 8])));
        let mut remake = fresh.clone();
        if let AxonCatalogRecord::TvSeriesEpisode { year_display, .. } = &mut remake {
            *year_display = "2024".into();
        }
        let mut other = fresh.clone();
        if let AxonCatalogRecord::TvSeriesEpisode { show_name, .. } = &mut other {
            *show_name = "Another Show".into();
        }
        for mut incoming in [automatic, replacement, remake, other] {
            merge::keep_live_choices(&mut incoming, current);
            assert!(incoming.shelf_genre().is_empty(), "{incoming:?}");
        }
    }

    #[test]
    fn a_series_correction_uses_each_saved_position_and_accepts_a_new_episode_id() {
        use crate::Core::{
            omdb::OmdbClient,
            rematch::services::{Chosen, FixMatchServices},
            tmdb::TmdbToken,
            tvdb::TvdbCredentials,
        };
        use std::sync::{Arc, atomic::AtomicBool};

        let series = r#"{"Response":"True","Type":"series","Title":"North","Year":"2020","imdbID":"tt0903747"}"#;
        let pilot = r#"{"Response":"True","Type":"episode","Title":"Pilot","imdbID":"tt1000001","seriesID":"tt0903747","Season":"1","Episode":"1","imdbRating":"8.2"}"#;
        let third = r#"{"Response":"True","Type":"episode","Title":"River","imdbID":"tt1000003","seriesID":"tt0903747","Season":"2","Episode":"3","imdbRating":"7.8"}"#;
        let next = r#"{"Response":"True","Type":"episode","Title":"Cloud","imdbID":"tt1000004","seriesID":"tt0903747","Season":"2","Episode":"4","imdbRating":"9.1"}"#;
        let (base, server) = crate::Core::test_server::serve(vec![
            ("GET", "i=tt0903747", 200, series.into()),
            ("GET", "Season=1&Episode=1", 200, pilot.into()),
            ("GET", "Season=2&Episode=3", 200, third.into()),
            ("GET", "i=tt1000004", 200, next.into()),
        ]);
        let mut services = FixMatchServices::new(
            "key".into(),
            TvdbCredentials::new("", ""),
            TmdbToken::new(""),
            Arc::new(AtomicBool::new(false)),
        );
        services.omdb = OmdbClient::with_endpoint("key".into(), None, base, true);
        let mut catalog = AxonDirectoryCatalog::default();
        let first = "Pilot.mkv";
        let second = "North.S01E02.mkv";
        for (key, mut record) in [
            (first, episode(1, 1, "tt1000001")),
            (second, episode(2, 3, "tt1000003")),
        ] {
            record.set_manual_match(true);
            catalog.entries.insert(key.into(), record);
        }
        let root = Path::new("TV");
        let (targets, files) =
            Selection::capture(&catalog, &series_cover_key("id:tt0903747")).into_work();
        assert!(targets.whole_show);
        assert_eq!(targets.keys, [first, second]);
        let show = services
            .series_choice(Chosen::Imdb("tt0903747".into()))
            .unwrap();
        for (key, id, rating) in [(first, "tt1000001", "8.2"), (second, "tt1000003", "7.8")] {
            let selected = &files[key];
            let row = services
                .apply(
                    &show,
                    &root.join(key),
                    &selected.lookup_input(&root.join(key), root),
                    selected.fingerprint,
                )
                .unwrap();
            assert_eq!(
                row.episode_numbers(),
                catalog.entries[key].episode_numbers()
            );
            assert_eq!(row.title_imdb_id(), id);
            assert_eq!(row.details().imdb_rating, rating);
            assert!(row.is_manual_match());
        }
        let (_, files) = Selection::capture(&catalog, second).into_work();
        let input = &files[second];
        let row = services
            .apply(
                &Chosen::Imdb("tt1000004".into()),
                &root.join(second),
                &input.lookup_input(&root.join(second), root),
                input.fingerprint,
            )
            .unwrap();
        assert_eq!(row.episode_numbers(), Some((Some(2), 4)));
        assert_eq!(row.title_imdb_id(), "tt1000004");
        assert_eq!(row.details().imdb_rating, "9.1");
        assert_eq!(server.lock().unwrap().len(), 4);
    }

    #[test]
    fn only_manual_episode_positions_override_the_filename_including_specials() {
        let mut catalog = AxonDirectoryCatalog::default();
        let root = Path::new("TV");
        let key = "North.S02E05.mkv";
        let path = root.join(key);
        catalog.entries.insert(key.into(), episode(0, 7, ""));
        let automatic = Selection::capture(&catalog, key);
        let parsed = automatic.files[0].lookup_input(&path, root);
        assert_eq!((parsed.season, parsed.episode), (Some(2), Some(5)));
        catalog.entries.get_mut(key).unwrap().set_manual_match(true);
        let manual = Selection::capture(&catalog, key);
        assert_ne!(manual, automatic);
        let special = manual.files[0].lookup_input(&path, root);
        assert_eq!((special.season, special.episode), (Some(0), Some(7)));
        let AxonCatalogRecord::TvSeriesEpisode { season_number, .. } =
            catalog.entries.get_mut(key).unwrap()
        else {
            unreachable!()
        };
        *season_number = None;
        let absolute = Selection::capture(&catalog, key).files[0].lookup_input(&path, root);
        assert_eq!((absolute.season, absolute.episode), (None, Some(7)));
        assert_eq!(absolute.title, parsed.title);
    }

    #[test]
    fn a_whole_show_takes_a_show() {
        // TMDB: a show as it is; an episode's page, its show; an ID, the show; a movie, never.
        let show = TmdbRef::Show {
            id: 1396,
            episode: None,
        };
        assert_eq!(tmdb_show(show.clone()), Ok(show.clone()));
        assert_eq!(
            tmdb_show(TmdbRef::Show {
                id: 1396,
                episode: Some((1, 2))
            }),
            Ok(show.clone())
        );
        assert_eq!(tmdb_show(TmdbRef::Either(1396)), Ok(show));
        assert!(tmdb_show(TmdbRef::Movie(603)).is_err());

        // What the first episode was matched to: a movie, or the episode an IMDb ID named, would
        // be every episode.
        assert!(not_a_show(&movie("Heat"), Some("tt0113277"), 3).is_some());
        let pilot = episode(1, 1, "tt0959621");
        assert_eq!(
            not_a_show(&pilot, Some("https://www.imdb.com/title/tt0959621/"), 3).as_deref(),
            Some("tt0959621 is one episode's IMDb ID: paste the show's.")
        );
        // A show with only one episode is still a whole-show choice.
        assert_eq!(not_a_show(&pilot, Some("tt0903747"), 3), None);
        assert_eq!(not_a_show(&pilot, None, 3), None);
        assert!(not_a_show(&pilot, Some("tt0959621"), 1).is_some());
        assert_eq!(not_a_show(&pilot, Some("tt0903747"), 1), None);
    }

    #[test]
    fn the_status_line_counts_the_episodes_matched() {
        assert_eq!(outcome_message(1, 0, None, false, 1), "Match updated.");
        assert_eq!(
            outcome_message(0, 1, Some("TVDb has no show with ID 9."), false, 1),
            "Fix Match failed: TVDb has no show with ID 9."
        );
        assert_eq!(
            outcome_message(0, 0, None, false, 1),
            "That video is no longer in the catalogue."
        );
        assert_eq!(outcome_message(1, 0, None, true, 1), "Match updated.");
        assert_eq!(
            outcome_message(62, 0, None, true, 62),
            "Match updated for all 62 episodes."
        );
        assert_eq!(
            outcome_message(60, 0, None, true, 62),
            "Match updated for 60 of the 62 episodes."
        );
        assert_eq!(
            outcome_message(60, 2, Some("no episode 14 in season 1."), true, 62),
            "Match updated for 60 of the 62 episodes; 2 could not be matched: no episode 14 in \
             season 1."
        );
        assert_eq!(
            outcome_message(0, 62, Some("TVDb could not be reached."), true, 62),
            "Fix Match failed: TVDb could not be reached."
        );
        assert_eq!(
            outcome_message(0, 0, None, true, 62),
            "That show is no longer in the catalogue."
        );
    }
}
