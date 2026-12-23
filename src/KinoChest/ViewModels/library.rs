//! Opening, switching, watching and closing libraries. The open library stays usable until the next
//! one has been read, and a newer request replaces an older one.
use super::{
    AppState, BrowseData, LibraryData, MainWindow, SavingData, ScanData, SidebarLibraryItem,
    add_library::{
        COULD_NOT_SCAN, popup_follows, report, report_end, report_progress, sync_add_preview,
    },
    app,
    browse::invalidate_catalog_menus,
    close_overlays,
    covers::{FoldedSections, save_poster_urls},
    deletion::close_delete_question,
    imdb_search,
    metadata::{MetadataRefresh, refresh_metadata, stop_enrichment},
    refresh_view,
    scan::{postpone_watch_scan, request_rescan, start_scan, video_count},
    set_status,
    settings::queue_config_save,
    transfer::CatalogueTask,
    visibility::{check_library_files, check_library_paths, filter_extras, stop_file_check},
    with_notices,
};
use crate::Core::{
    axon_store::{Setting, catalog_folder_key},
    catalogue::LoadedCatalog,
    disk_worker::{Job, LoadFailure},
    folder_watch::{FolderWatch, Left},
    imdb_data,
    merge::RecordEdits,
    models::{self, AxonDirectoryCatalog, LibraryEntry, folder_display, library_name},
    visibility::{arrival_scope, set_file_visibility},
};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::atomic::Ordering,
    time::Duration,
};

/// A library still opening after this long gets a note that its drive may not be responding.
const SLOW_OPEN_NOTICE: Duration = Duration::from_secs(5);

/// Why a library is being opened, which decides where its opening and its scan report.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum OpenedBy {
    /// Opened at startup (changes how a failure is worded).
    Startup,
    /// Chosen in the sidebar, or opened for settings that name it.
    Chosen,
    /// Added with the Scan popup's Scan: the popup follows its opening and its scan.
    Adding,
}

/// A library whose catalog the disk worker is reading.
pub(super) struct PendingLoad {
    id: u64,
    pub(super) folder: PathBuf,
    /// Scan the library once it is open.
    pub(super) scan: bool,
    pub(super) opened_by: OpenedBy,
}

/// The library being opened.
#[derive(Default)]
pub(super) struct LoadingState {
    /// The library being opened, if any. A newer request replaces it.
    pub(super) pending: Option<PendingLoad>,
    next_id: u64,
    /// Notes a library that is slow to open ([`SLOW_OPEN_NOTICE`]).
    timer: slint::Timer,
}

pub(super) fn register(ui: &MainWindow) {
    // Switch to a saved library in the sidebar (the worker reports a folder that is gone).
    {
        let weak = ui.as_weak();
        ui.global::<LibraryData>()
            .on_select(move |path: SharedString| {
                if let Some(ui) = weak.upgrade() {
                    request_open_library(&ui, PathBuf::from(path.as_str()), true, OpenedBy::Chosen);
                }
            });
    }

    {
        let weak = ui.as_weak();
        ui.global::<LibraryData>()
            .on_remove(move |path: SharedString| {
                let Some(ui) = weak.upgrade() else { return };
                remove_library(&ui, path.as_str());
            });
    }
}

/// Removes a library from the sidebar (files on disk are never touched). Removing the open library
/// closes it, so it is not re-added by a later rescan or at the next start. Saves already queued for
/// it still complete.
fn remove_library(ui: &MainWindow, path: &str) {
    let rc = app();
    let mut st = rc.borrow_mut();
    if st.catalogue_task == Some(CatalogueTask::Recycle) {
        set_status(
            ui,
            "Please wait for the files to finish moving before removing a library.",
        );
        return;
    }
    let key = catalog_folder_key(Path::new(path));
    st.config
        .libraries
        .retain(|lib| catalog_folder_key(Path::new(&lib.path)) != key);
    st.settings.changes.library_removed(path);
    if st
        .loading
        .pending
        .as_ref()
        .is_some_and(|p| catalog_folder_key(&p.folder) == key)
    {
        cancel_pending_load(ui, &mut st, false);
    }
    let is_open = st
        .catalog_folder
        .as_deref()
        .is_some_and(|p| catalog_folder_key(p) == key);
    if st
        .config
        .active_directory
        .as_deref()
        .is_some_and(|p| catalog_folder_key(Path::new(p)) == key)
    {
        // The selected folder may still be loading. If it is the
        // one removed, remember the library that is actually open.
        st.config.active_directory = if is_open {
            None
        } else {
            st.catalog_folder.as_deref().map(folder_display)
        };
        // The removal clears the on-disk selection only when it
        // still refers to this folder.
    }
    if is_open {
        close_library(ui, &mut st);
    }
    let message = match queue_config_save(&mut st, false) {
        Ok(()) => format!("Removed {path} from the sidebar (no files were deleted)."),
        Err(err) => {
            format!("Removed {path} from the sidebar, but settings could not be saved: {err}.")
        }
    };
    sync_libraries(ui, &mut st);
    refresh_view(ui, &mut st, is_open);
    set_status(ui, message);
}

pub(super) fn sync_libraries(ui: &MainWindow, st: &mut AppState) {
    let open = st.catalog_folder.as_deref().map(catalog_folder_key);
    let mut seen = HashSet::new();
    let items: Vec<SidebarLibraryItem> = st
        .config
        .libraries
        .iter()
        .filter_map(|lib| {
            let key = catalog_folder_key(Path::new(&lib.path));
            let is_active = open.as_ref() == Some(&key);
            seen.insert(key).then(|| SidebarLibraryItem {
                name: lib.name.as_str().into(),
                path: lib.path.as_str().into(),
                is_active,
            })
        })
        .collect();
    let active = items.iter().position(|item| item.is_active);
    let library = ui.global::<LibraryData>();
    library.set_libraries(ModelRc::new(VecModel::from(items)));
    library.set_active_index(active.map_or(-1, |index| index as i32));
    sync_add_preview(ui, st);
}

/// Drops the library being opened, if any.
pub(super) fn cancel_pending_load(ui: &MainWindow, st: &mut AppState, reuse_popup: bool) {
    if let Some(pending) = st.loading.pending.take() {
        if !reuse_popup && pending.opened_by == OpenedBy::Adding && popup_follows(ui) {
            report_end(
                ui,
                true,
                "Stopped.",
                Vec::new(),
                "The library was no longer selected.",
            );
        }
        if let Some(disk) = &st.disk {
            disk.discard_queued_loads();
        }
        st.loading.timer.stop();
        ui.global::<LibraryData>().set_loading(false);
    }
}

pub(super) fn close_library(ui: &MainWindow, st: &mut AppState) {
    save_poster_urls(ui, st);
    release_library_activity(ui, st, None);
    st.catalog_folder = None;
    st.catalog = AxonDirectoryCatalog::default();
    st.hidden_extras.clear();
    st.catalog_on_disk = false;
    st.catalog_generation += 1;
    close_overlays(ui);
}

/// Folder paths belong to the old catalogue. Titles and bare filenames can
/// be searched in another library. Commit only after a successful open or
/// an explicit close, so failed reads leave both the query and view intact.
pub(super) fn switch_library_search(ui: &MainWindow, previous: Option<&Path>, next: Option<&Path>) {
    let Some(previous) = previous else { return };
    if next.is_some_and(|path| catalog_folder_key(previous) == catalog_folder_key(path)) {
        return;
    }
    let browse = ui.global::<BrowseData>();
    if models::is_video_path_query(&browse.get_query()) {
        browse.set_query(SharedString::default());
    }
    ui.invoke_reset_browse_scroll();
}

fn release_library_activity(ui: &MainWindow, st: &mut AppState, next: Option<&Path>) {
    switch_library_search(ui, st.catalog_folder.as_deref(), next);
    st.shelf.folded = FoldedSections::default();
    // Record keys are paths relative to a single library.
    invalidate_catalog_menus(ui);
    st.imdb.notes = imdb_data::RatingNotes::default();
    st.browse.last_surprise = None;
    st.rematch.selection = None;
    st.posters.urls_unsaved = RecordEdits::default();
    st.posters.save_timer.stop();
    stop_enrichment(ui, st);
    st.pending_plays.active.clear();
    // The image cache is keyed by URL, but aliases were learned for this
    // particular catalogue. A different library must record its own URLs.
    st.posters.alias.clear();
    if let Some(posters) = &st.posters.service {
        posters.forget_queued();
    }
    st.deletion.pending = None;
    st.deletion.request += 1;
    let _ = close_delete_question(ui, st);
    st.scan.drive_review = None;
    let scan = ui.global::<ScanData>();
    scan.set_drive_question(SharedString::default());
    if let Some(active) = st.scan.active.take() {
        active.cancel.store(true, Ordering::Relaxed);
        if active.in_popup && popup_follows(ui) {
            report_end(
                ui,
                true,
                "Stopped.",
                Vec::new(),
                "The open library changed.",
            );
        }
    }
    st.scan.watch = None;
    st.scan.watch_generation = None;
    stop_file_check(st);
    st.missing_videos.clear();
    st.waiting_views = None;
    st.missing_extras.clear();
    st.scan.again = false;
    st.scan.timer.stop();
    st.saving.timer.stop();
    scan.set_running(false);
    ui.global::<SavingData>().set_saving(false);
}

/// Opens a library: the disk worker reads its catalog (no network) and [`finish_open_library`]
/// shows it. The library already open stays open and usable meanwhile, and a newer request
/// replaces this one. Asking for the library that is already open rescans it instead of reading
/// it again: the catalog in memory is the newest version, and anything not yet on disk is
/// already queued for writing. The opening and scan of a library being added
/// (`OpenedBy::Adding`, from the Scan popup's Scan) report in the popup.
pub(super) fn request_open_library(
    ui: &MainWindow,
    folder: PathBuf,
    scan: bool,
    opened_by: OpenedBy,
) {
    let adding = opened_by == OpenedBy::Adding;
    if folder.to_str().is_none() || !folder.is_absolute() {
        report_end(
            ui,
            adding,
            COULD_NOT_SCAN,
            Vec::new(),
            "A library must have an absolute UTF-8 path. Choose the folder again.",
        );
        return;
    }
    let rc = app();
    let mut st = rc.borrow_mut();
    if st.catalogue_task == Some(CatalogueTask::Recycle) {
        report_end(
            ui,
            adding,
            COULD_NOT_SCAN,
            Vec::new(),
            "Please wait for the files to finish moving before switching libraries.",
        );
        return;
    }
    let key = catalog_folder_key(&folder);
    // A later request from Settings or the sidebar supersedes an Add Library
    // load. Its outcome will be ignored, so end its popup here.
    if !adding
        && st
            .loading
            .pending
            .as_ref()
            .is_some_and(|load| load.opened_by == OpenedBy::Adding)
    {
        cancel_pending_load(ui, &mut st, false);
    }
    if st
        .catalog_folder
        .as_deref()
        .is_some_and(|open| catalog_folder_key(open) == key)
    {
        cancel_pending_load(ui, &mut st, adding);
        if !st
            .config
            .active_directory
            .as_deref()
            .is_some_and(|p| catalog_folder_key(Path::new(p)) == key)
        {
            // The sidebar can reselect the open folder while a settings
            // change is still loading a different one.
            st.config.active_directory = Some(folder_display(&folder));
            st.settings.changes.changed(Setting::ActiveDirectory);
            if let Err(error) = queue_config_save(&mut st, false) {
                set_status(ui, format!("Settings not saved: {error}."));
            }
        }
        let count = st.catalog.entries.len();
        drop(st);
        if scan {
            request_rescan(ui, adding);
        } else if adding {
            report_end(
                ui,
                true,
                "Done.",
                Vec::new(),
                format!("Loaded {}.", video_count(count)),
            );
        }
        return;
    }
    st.loading.next_id += 1;
    let id = st.loading.next_id;
    if let Some(disk) = &st.disk {
        disk.submit(Job::LoadCatalog {
            file: st.catalog_path.clone(),
            folder: folder.clone(),
            load_id: id,
        });
    }
    report_progress(ui, adding, "Opening the library…");
    st.loading.pending = Some(PendingLoad {
        id,
        folder,
        scan,
        opened_by,
    });
    ui.global::<LibraryData>().set_loading(true);
    let weak = ui.as_weak();
    st.loading
        .timer
        .start(slint::TimerMode::SingleShot, SLOW_OPEN_NOTICE, move || {
            let Some(ui) = weak.upgrade() else { return };
            let rc = app();
            let st = rc.borrow();
            if let Some(pending) = st.loading.pending.as_ref().filter(|p| p.id == id) {
                report(
                    &ui,
                    pending.opened_by == OpenedBy::Adding,
                    format!(
                        "Still opening {}: its drive may be asleep or disconnected. Other \
                         libraries can be opened meanwhile.",
                        pending.folder.display()
                    ),
                );
            }
        });
}

/// Shows a library the disk worker has read. On a read error the open library stays open.
pub(super) fn finish_open_library(
    ui: &MainWindow,
    load_id: u64,
    folder: PathBuf,
    result: Result<LoadedCatalog, LoadFailure>,
    absent_on_open: Vec<(String, models::FileFingerprint)>,
) {
    let rc = app();
    let mut st = rc.borrow_mut();
    // Only the newest request counts; older ones were replaced or cancelled.
    let Some(pending) = st.loading.pending.take_if(|p| p.id == load_id) else {
        return;
    };
    st.loading.timer.stop();
    ui.global::<LibraryData>().set_loading(false);
    let adding = pending.opened_by == OpenedBy::Adding;

    let loaded = match result {
        Ok(loaded) => loaded,
        Err(failure) => {
            let message = match failure {
                LoadFailure::FolderMissing if pending.opened_by == OpenedBy::Startup => {
                    format!("The last library ({}) was not found.", folder.display())
                }
                LoadFailure::FolderMissing => format!("Folder not found: {}", folder.display()),
                LoadFailure::Catalog(err) => {
                    format!("Could not open {}: {err}", folder.display())
                }
            };
            let notices = std::mem::take(&mut st.notices);
            report_end(
                ui,
                adding,
                COULD_NOT_SCAN,
                Vec::new(),
                with_notices(message, notices),
            );
            return;
        }
    };

    // A separately saved folder path owns its own catalogue document even
    // when a directory link resolves to the folder already on screen.
    // request_open_library handles equivalent catalogue keys before I/O.
    // Validate pending edits before stopping the current library's workers.
    // A conflict leaves both the current library and its retry queue intact.
    let mut catalog = loaded.catalog;
    let key = catalog_folder_key(&folder);
    // Edits saved video by video change videos in the library's document. With the document
    // moved or deleted since, they have nothing to change: the library opens afresh.
    if !loaded.on_disk
        && st
            .saving
            .dirty
            .get(&key)
            .is_some_and(|(_, update)| !update.complete)
    {
        st.saving.dirty.remove(&key);
        st.notices.push(format!(
            "{} opened without its unsaved changes, as its catalogue file has been moved or \
             deleted.",
            folder.display()
        ));
    }
    if let Some((_, update)) = st.saving.dirty.get(&key)
        && let Err(error) = update.overlay(&mut catalog)
    {
        report_end(
            ui,
            adding,
            COULD_NOT_SCAN,
            Vec::new(),
            format!(
                "Could not reopen {} with its unsaved edits. {error}",
                folder.display()
            ),
        );
        return;
    }

    // Poster URLs found for the previous library are written with it. Its scan stops, and its
    // pending saves (which still run) no longer show as this library's. Its covers' poster
    // requests are dropped (the new covers ask for their own).
    save_poster_urls(ui, &mut st);
    release_library_activity(ui, &mut st, Some(&folder));
    st.catalog_generation += 1;
    st.catalog = catalog;
    st.hidden_extras.clear();
    st.catalog_on_disk = loaded.on_disk;
    st.catalog_folder = Some(folder.clone());
    // Unsaved changes may have replaced a row since the disk read. Only
    // suppress the exact video checked by the library worker.
    {
        let state = &mut *st;
        for (key, expected) in absent_on_open {
            set_file_visibility(
                &mut state.catalog.entries,
                &mut state.missing_videos,
                &key,
                expected,
                true,
            );
        }
    }
    filter_extras(&mut st);
    st.scan.watch_generation = Some(st.catalog_generation);
    st.scan.watch = Some(watch_library(ui, &folder, st.catalog_generation));

    // Reopening an existing selection makes no settings edit. A redundant
    // addition here could undo a removal made while the catalogue was loading.
    let selected = st
        .config
        .active_directory
        .as_deref()
        .is_some_and(|path| catalog_folder_key(Path::new(path)) == key);
    let listed = st
        .config
        .libraries
        .iter()
        .any(|lib| catalog_folder_key(Path::new(&lib.path)) == key);
    if !selected {
        st.config.active_directory = Some(folder_display(&folder));
        st.settings.changes.changed(Setting::ActiveDirectory);
    }
    if !listed {
        let library = LibraryEntry {
            name: library_name(&folder),
            path: folder_display(&folder),
        };
        st.config.libraries.push(library.clone());
        st.settings.changes.library_added(library);
    }
    if (!selected || !listed)
        && let Err(err) = queue_config_save(&mut st, false)
    {
        st.notices.push(format!("Settings not saved: {err}."));
    }

    close_overlays(ui);
    sync_libraries(ui, &mut st);
    refresh_view(ui, &mut st, true);
    refresh_metadata(ui, &mut st, MetadataRefresh::Library);

    // A folder newly selected by an external settings edit has no saved
    // rows to display. Honour the startup preference on an actual startup.
    if pending.scan || (pending.opened_by == OpenedBy::Chosen && !st.catalog_on_disk) {
        drop(st);
        start_scan(ui, adding);
    } else {
        let count = st.catalog.entries.len();
        let notices = std::mem::take(&mut st.notices);
        // Opened without a scan, it needs saying only with something to know.
        if adding || !notices.is_empty() {
            report_end(
                ui,
                adding,
                "Done.",
                Vec::new(),
                with_notices(format!("Loaded {}.", video_count(count)), notices),
            );
        }
    }
}

/// Starts watching the folder of the library just opened (as catalog generation `generation`):
/// what leaves it goes to [`videos_left`]. A folder that is there but cannot be watched is said
/// in a message.
fn watch_library(ui: &MainWindow, folder: &Path, generation: u64) -> FolderWatch {
    let left_ui = ui.as_weak();
    let cannot_ui = ui.as_weak();
    let shown = folder.display().to_string();
    FolderWatch::start(
        folder.to_path_buf(),
        move |left| {
            let handle = left_ui.clone();
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = handle.upgrade() {
                    videos_left(&ui, generation, left);
                }
            });
        },
        move |reason| {
            let handle = cannot_ui.clone();
            let shown = shown.clone();
            let _ = slint::invoke_from_event_loop(move || {
                let Some(ui) = handle.upgrade() else { return };
                let rc = app();
                let mut st = rc.borrow_mut();
                if st.scan.watch_generation == Some(generation) {
                    if let Some(scan) = &mut st.scan.active {
                        scan.watch_paths.record(&Left::Anything);
                    }
                    check_library_files(&ui, &mut st);
                    set_status(&ui, cannot_watch_note(&shown, &reason));
                }
            });
        },
    )
}

/// The message for a library folder KinoChest cannot watch (`reason`).
fn cannot_watch_note(folder: &str, reason: &str) -> String {
    format!("KinoChest cannot watch {folder} ({reason}). Choose Rescan to check for changes.")
}

/// Files or folders left the open library's folder (deleted, moved or renamed outside
/// KinoChest), as its watch reports (see [`watch_library`]). With catalogued videos among them,
/// the library is rescanned, which takes out the videos whose files are gone, and their posters
/// (see [`finish_scan`]); while a scan runs, once it has ended, as it may have looked through the
/// folder before they left. A report about a library no longer open is let go.
fn videos_left(ui: &MainWindow, generation: u64, left: Left) {
    let rc = app();
    let mut st = rc.borrow_mut();
    if st.scan.watch_generation != Some(generation) {
        return;
    }
    if let Some(scan) = &mut st.scan.active {
        scan.watch_paths.record(&left);
    }
    let Some(folder) = st.catalog_folder.as_deref() else {
        return;
    };
    // Arrivals and in-place writes can restore or replace a known video,
    // but they never start discovery.
    match &left {
        Left::Ready => {
            check_library_files(ui, &mut st);
            return;
        }
        Left::Arrivals(paths) => {
            // With no outstanding check, selecting its rows already
            // tells us whether this arrival touches a known file. Only
            // interrupt earlier work after confirming a relevant change.
            if st.path_check.is_none() {
                check_library_paths(ui, &mut st, paths);
                return;
            }
            if let Some(scope) = arrival_scope(
                folder,
                paths,
                st.missing_videos
                    .keys()
                    .chain(st.catalog.entries.keys())
                    .chain(st.hidden_extras.keys()),
                st.path_check
                    .as_ref()
                    .map(|active| active.affected.as_slice()),
            ) {
                check_library_paths(ui, &mut st, &scope);
            }
            return;
        }
        Left::Paths(_) | Left::Anything => {}
    }
    let catalogued = left.affects_catalogue(
        folder,
        st.catalog.entries.keys().chain(st.missing_videos.keys()),
        st.hidden_extras.keys(),
    );
    if catalogued {
        // The discovery scan can wait for a match review or a provider. A
        // deleted title must leave the current view independently of either.
        check_library_files(ui, &mut st);
    }
    // A file leaving during first discovery may have no catalogue entry yet.
    if st.scan.active.is_some() {
        st.scan.again = true;
        return;
    }
    if !catalogued {
        return;
    }
    // A change to an unrelated file must not invalidate an entire search,
    // review or verification. The selected files are checked independently.
    if postpone_watch_scan(
        st.catalogue_task,
        imdb_search::busy(&st) || !st.rematch.revisions.is_empty(),
        st.saving.close_when_saved,
    ) {
        st.scan.again = true;
        return;
    }
    drop(st);
    start_scan(ui, false);
}
