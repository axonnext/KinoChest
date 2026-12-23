//! Checks which catalogued files are still there, and shows or hides their videos to match.
use super::{
    AppState, DetailsData, MainWindow, app, browse::invalidate_catalog_menus,
    details::check_details_file, in_background, refresh, scan::DriveReview,
    selection::ViewSelection,
};
use crate::Core::{
    background::Kind::Maintenance,
    folder_watch,
    playback::forget_recycled_video,
    scanner,
    visibility::{
        extra_paths_to_check, partition_extras, paths_to_check, set_extra_visibility,
        set_file_visibility,
    },
};
use slint::ComponentHandle;
use std::{
    collections::BTreeSet,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

pub(crate) struct FileCheck {
    cancel: Arc<AtomicBool>,
    /// Empty means all paths. Scoped checks retain at most one watch batch.
    pub(super) affected: Vec<PathBuf>,
}

pub(super) fn stop_file_check(st: &mut AppState) {
    if let Some(active) = st.path_check.take() {
        active.cancel.store(true, Ordering::Relaxed);
    }
}

pub(super) fn check_library_files(ui: &MainWindow, st: &mut AppState) {
    check_library_paths(ui, st, &[]);
}

pub(super) fn check_library_paths(ui: &MainWindow, st: &mut AppState, affected: &[PathBuf]) {
    stop_file_check(st);
    let Some(root) = st.catalog_folder.clone() else {
        return;
    };
    if st.catalog.entries.is_empty() && st.missing_videos.is_empty() && st.hidden_extras.is_empty()
    {
        return;
    }
    let matches = (!affected.is_empty()).then(|| folder_watch::path_filter(&root, affected));
    let mut paths = paths_to_check(&st.catalog.entries, &st.missing_videos, matches.as_ref());
    extra_paths_to_check(
        &st.hidden_extras,
        &st.missing_extras,
        &st.pending_plays,
        |key| matches.as_ref().is_none_or(|include| include(key)),
        &mut paths,
    );
    if paths.is_empty() {
        return;
    }
    let identity = st.catalog.root_identity.clone();
    let cancel = Arc::new(AtomicBool::new(false));
    st.path_check = Some(FileCheck {
        cancel: cancel.clone(),
        affected: affected.to_vec(),
    });
    let reviewed = match &st.scan.drive_review {
        Some(DriveReview::Changes { missing, .. }) => missing.iter().cloned().collect(),
        _ => BTreeSet::new(),
    };
    if !in_background(ui, Maintenance, move || {
        let changes =
            scanner::check_video_paths_after_scan(&root, &identity, paths, &cancel, &reviewed);
        move |ui: &MainWindow| {
            let rc = app();
            let mut state = rc.borrow_mut();
            let st = &mut *state;
            if !st
                .path_check
                .as_ref()
                .is_some_and(|active| Arc::ptr_eq(&active.cancel, &cancel))
            {
                return;
            }
            st.path_check = None;
            if st.catalog_folder.as_ref() != Some(&root) || st.catalog.root_identity != identity {
                return;
            }
            if changes.is_empty() {
                return;
            }
            // A missing or returning episode may be the only link between
            // provider IDs. Track the files on the open page before reindexing.
            let selection = ViewSelection::open(ui, st);
            let mut changed = false;
            for (key, expected, hide) in changes {
                if let Some(extra) = st.hidden_extras.get(&key) {
                    if *extra.fingerprint() == expected {
                        set_extra_visibility(
                            &mut st.missing_extras,
                            &mut st.pending_plays,
                            &mut st.browse.last_surprise,
                            key,
                            expected,
                            hide,
                        );
                    }
                    continue;
                }
                if set_file_visibility(
                    &mut st.catalog.entries,
                    &mut st.missing_videos,
                    &key,
                    expected,
                    hide,
                ) {
                    changed = true;
                    if hide {
                        forget_recycled_video(
                            &key,
                            &mut st.pending_plays,
                            &mut st.browse.last_surprise,
                        );
                    }
                }
            }
            if changed {
                invalidate_catalog_menus(ui);
                filter_extras(st);
                selection.apply(ui, st, &Default::default());
                refresh(ui, st);
                if ui.global::<DetailsData>().get_state().file_missing {
                    // The page's own file left or came back.
                    check_details_file(ui, st);
                }
            }
        }
    }) {
        st.path_check = None;
    }
}

pub(super) fn refresh_series_links(st: &mut AppState) {
    st.catalog.reindex_series_with_hidden(&st.hidden_extras);
}

/// An ignored video stays in the catalogue. Hidden episodes retain a series-wide
/// shelf choice. Other actions and counts apply to the visible subset.
pub(super) fn filter_extras(st: &mut AppState) {
    partition_extras(
        &mut st.catalog,
        &mut st.missing_videos,
        &mut st.hidden_extras,
        &mut st.missing_extras,
        st.catalog_folder
            .as_deref()
            .filter(|_| st.config.ignore_samples_and_trailers),
    );
}

pub(super) fn update_extra_visibility(ui: &MainWindow, st: &mut AppState) {
    let before = st.catalog.entries.len();
    let revealing_extras = !st.config.ignore_samples_and_trailers && !st.hidden_extras.is_empty();
    filter_extras(st);
    if st.catalog.entries.len() != before {
        invalidate_catalog_menus(ui);
    }
    if revealing_extras {
        // A returned file may be the only extra, so the visible count may
        // still be unchanged until the worker verifies its fingerprint.
        check_library_files(ui, st);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Core::{
        catalogue::{CATALOGUE_FOLDER, CatalogUpdate, Catalogue},
        media_identity, merge,
        models::{AxonCatalogRecord, AxonDirectoryCatalog, SortMode},
        omdb::{self, FileFacts},
        parser,
        scanner::{ScanRequest, ScanResult},
        shelf::{self, Scope, build_shelf_view, totals::compute_library_stats},
        unix_now,
        visibility::merge_available_files,
    };
    use crate::MainWindow::bindings::{CoversData, DetailsData, SeriesData};
    use crate::MainWindow::offscreen::offscreen_window;
    use crate::ViewModels::{
        SeriesPanelState, browse::rows::build_catalog_view, details::page::build_details_state,
    };
    use std::{collections::BTreeMap, path::Path};

    #[test]
    fn deleted_watched_files_leave_both_views_before_removal_is_approved() {
        let root =
            std::env::temp_dir().join(format!("kinochest-watch-visibility-{}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        let film = "Birch.2001.mkv";
        let watched = "Fern.S01E01.mkv";
        let left = "Fern.S01E02.mkv";
        let moved = "Willow.2010.mkv";
        let new_name = "Willow.2010.Remux.mkv";
        let mut catalog = AxonDirectoryCatalog {
            library_root: root.to_string_lossy().into_owned(),
            root_identity: media_identity::root_id(&root).unwrap(),
            ..Default::default()
        };
        let scan = |snapshot| {
            scanner::scan_directory(
                ScanRequest {
                    folder: root.clone(),
                    snapshot,
                    api_key: String::new(),
                    omdb_key_added_unix_secs: 0,
                    tvdb: Default::default(),
                    tvdb_key_added_unix_secs: 0,
                    tmdb: Default::default(),
                    tmdb_token_added_unix_secs: 0,
                    ignore_samples: true,
                    cancel: Arc::new(AtomicBool::new(false)),
                    now: unix_now(),
                },
                |_| {},
            )
        };
        for (i, key) in [film, watched, left, moved].iter().enumerate() {
            std::fs::write(root.join(key), vec![7; 300 + i]).unwrap();
        }
        let result = scan(scanner::snapshot_of(&catalog));
        merge::apply_scan_result(&mut catalog, &result);
        for key in [film, watched, moved] {
            catalog.entries.get_mut(key).unwrap().set_watched(true);
        }
        let catalogue_folder = root.join(CATALOGUE_FOLDER);
        Catalogue::open(&catalogue_folder)
            .unwrap()
            .save(&CatalogUpdate::full(catalog))
            .unwrap();
        std::fs::remove_file(root.join(film)).unwrap();
        std::fs::remove_file(root.join(watched)).unwrap();
        std::fs::rename(root.join(moved), root.join(new_name)).unwrap();
        let mut catalog = Catalogue::open(&catalogue_folder)
            .unwrap()
            .load(&root)
            .unwrap()
            .catalog;
        catalog.reindex_series();
        assert_eq!(shelf::partly_watched_count(&catalog), 1);
        let mut missing = BTreeMap::new();
        let mut extras = BTreeMap::new();
        let check = scanner::check_video_paths(
            &root,
            &catalog.root_identity,
            catalog
                .entries
                .iter()
                .map(|(key, row)| (key.clone(), *row.fingerprint(), false))
                .collect(),
            &AtomicBool::new(false),
        );
        assert_eq!(check.len(), 3);
        for (key, fp, hide) in check {
            assert!(set_file_visibility(
                &mut catalog.entries,
                &mut missing,
                &key,
                fp,
                hide
            ));
        }
        catalog.reindex_series();
        assert_eq!(missing.len(), 3);
        assert!(missing.values().all(|record| record.is_watched()));
        let check_visible = |catalog: &AxonDirectoryCatalog| {
            assert_eq!(catalog.entries.len(), 1);
            assert!(!catalog.entries[left].is_watched());
            assert_eq!(shelf::partly_watched_count(catalog), 0);
            let sidebar = shelf::sidebar_genres(catalog, unix_now());
            assert_eq!(shelf::GenreCounts::total(&sidebar.watched.movies), 0);
            assert_eq!(shelf::GenreCounts::total(&sidebar.watched.television), 0);
            assert_eq!(shelf::GenreCounts::total(&sidebar.unwatched.television), 1);
            let stats = compute_library_stats(catalog);
            assert_eq!((stats.movie_count, stats.episode_count), (0, 1));
            for (scope, count) in [
                (
                    Scope::AllMovies {
                        filter: shelf::BrowseFilter::Watched,
                    },
                    0,
                ),
                (
                    Scope::AllTv {
                        filter: shelf::BrowseFilter::Watched,
                    },
                    0,
                ),
                (Scope::ContinueWatching, 0),
                (
                    Scope::AllTv {
                        filter: shelf::BrowseFilter::Unwatched,
                    },
                    1,
                ),
                (Scope::Everything, 1),
            ] {
                assert_eq!(
                    build_shelf_view(catalog, "", &scope, SortMode::TitleAsc).shown,
                    count
                );
                assert_eq!(
                    build_catalog_view(catalog, "", &scope, SortMode::TitleAsc).shown,
                    count
                );
            }
        };
        check_visible(&catalog);
        // The user deleted both titles while this older scan was waiting for
        // replies. Its observation of the old paths is already obsolete.
        for cancelled in [true, false] {
            let stale = ScanResult {
                folder: root.clone(),
                seen_keys: result.seen_keys.clone(),
                cancelled,
                ..Default::default()
            };
            assert!(stale.seen_keys.contains(film) && stale.seen_keys.contains(watched));
            merge_available_files(&mut catalog, &mut missing, &mut extras, &stale, false);
            check_visible(&catalog);
            assert_eq!(missing.len(), 3);
            assert!(missing.values().all(|r| r.is_watched()));
        }
        // An incomplete scan must neither expose nor discard the history.
        let interrupted = ScanResult {
            folder: root.clone(),
            walk_incomplete: true,
            ..Default::default()
        };
        merge_available_files(&mut catalog, &mut missing, &mut extras, &interrupted, false);
        check_visible(&catalog);
        assert_eq!(missing.len(), 3);
        let review = scan(scanner::snapshot_with_missing(&catalog, &missing));
        let absent: Vec<_> = missing.keys().cloned().collect();
        assert!(scanner::review_still_valid(
            &review,
            &absent,
            &AtomicBool::new(false)
        ));
        merge_available_files(&mut catalog, &mut missing, &mut extras, &review, true);
        assert!(missing.is_empty());
        assert!(catalog.entries[new_name].is_watched());
        assert!(!catalog.entries[left].is_watched());
        assert_eq!(catalog.entries.len(), 2);
        Catalogue::open(&catalogue_folder)
            .unwrap()
            .save(&CatalogUpdate::full(catalog))
            .unwrap();
        let reopened = Catalogue::open(&catalogue_folder)
            .unwrap()
            .load(&root)
            .unwrap()
            .catalog;
        assert!(reopened.entries[new_name].is_watched());
        assert_eq!(reopened.entries.len(), 2);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn an_open_show_follows_its_remaining_episodes_when_a_provider_link_leaves_and_returns() {
        let _window = offscreen_window();
        let ui = MainWindow::new().unwrap();
        let mut catalog = AxonDirectoryCatalog::default();
        let link = "Fern.S01E01.mkv";
        let stay = "Fern.S01E02.mkv";
        for key in [link, stay] {
            let path = Path::new(key);
            let mut row = omdb::unmatched_record(
                &parser::parse_video_path(path, None),
                FileFacts::new(path, Default::default()),
                0,
            );
            let AxonCatalogRecord::TvSeriesEpisode {
                series_imdb_id,
                series_tvdb_id,
                ..
            } = &mut row
            else {
                panic!()
            };
            if key == link {
                *series_imdb_id = "tt1000001".into();
            }
            *series_tvdb_id = "77".into();
            catalog.entries.insert(key.into(), row);
        }
        catalog.reindex_series();
        let group = catalog.series_links.key(&catalog.entries[stay]).unwrap();
        let initial = shelf::series_cover_key(&group);
        let covers = ui.global::<CoversData>();
        covers.set_selected(initial.clone().into());
        let series_page = ui.global::<SeriesData>();
        series_page.set_state(SeriesPanelState {
            visible: true,
            cover_key: initial.clone().into(),
            ..Default::default()
        });
        let details = ui.global::<DetailsData>();
        details.set_state(build_details_state(&catalog, stay, false, None).unwrap());
        let mut last = Some(shelf::NextUp::Episode {
            series: group,
            episode: stay.into(),
        });
        let mut missing = BTreeMap::new();
        for hide in [true, false] {
            let selection = ViewSelection::capture(&ui, &catalog, last.as_ref());
            assert!(set_file_visibility(
                &mut catalog.entries,
                &mut missing,
                link,
                Default::default(),
                hide,
            ));
            catalog.reindex_series();
            last = selection.restore(&ui, &catalog, &missing, &Default::default());
            let series = catalog.series_links.key(&catalog.entries[stay]).unwrap();
            let cover = shelf::series_cover_key(&series);
            assert_eq!(cover != initial, hide);
            assert!(series_page.get_state().visible && details.get_state().visible);
            assert_eq!(series_page.get_state().cover_key.as_str(), cover);
            assert_eq!(covers.get_selected().as_str(), cover);
            assert_eq!(details.get_state().record_key.as_str(), stay);
            assert_eq!(
                last,
                Some(shelf::NextUp::Episode {
                    series,
                    episode: stay.into(),
                })
            );
        }
    }
}
