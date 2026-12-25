//! Scans run on their own thread from a snapshot. Results are merged here, on the UI thread, after a
//! review when files moved, disappeared or the drive changed.
use super::{
    AppState, MainWindow, SavingData, ScanData, SeriesData,
    add_library::{
        COULD_NOT_SCAN, popup_follows, report, report_end, report_progress, set_popup_details,
    },
    app,
    browse::invalidate_catalog_menus,
    details::check_details_file,
    imdb_search, in_background,
    library::OpenedBy,
    metadata::{MetadataRefresh, refresh_metadata},
    refresh_view,
    saving::{remember_removed_posters, save_record_edits},
    selection::{SelectedVideo, ViewSelection},
    series::rebind_episode_rows,
    set_status, technical,
    transfer::CatalogueTask,
    visibility::{check_library_files, check_library_paths, refresh_series_links},
    with_notices,
};
use crate::Core::{
    axon_store::catalog_folder_key,
    background::Kind::Interactive,
    folder_watch::{self, FolderWatch},
    imdb_data, media_identity,
    merge::{MergeSummary, forget_deleted},
    models::AxonCatalogRecord,
    resources,
    scanner::{self, ScanProgressEvent, ScanRequest, ScanResult},
    tmdb::TmdbToken,
    tvdb::TvdbCredentials,
    unix_now,
    visibility::{merge_available_files, visibility_after_scan},
};
use slint::{ComponentHandle, Model, SharedString};
use std::{
    collections::{BTreeMap, HashSet},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

pub(super) mod popup;

/// Minimum spacing between "checked from cache" progress updates sent to the UI thread.
const PROGRESS_INTERVAL: Duration = Duration::from_millis(80);

/// A scan that reports no progress for this long gets a note that it may be stuck.
const SCAN_STALL_NOTICE: Duration = Duration::from_secs(15);

/// After Cancel, a scan that has not stopped within this time is abandoned, so a scan thread
/// stuck in a call to a drive that does not respond cannot keep the window in "scanning" mode.
const CANCEL_GRACE: Duration = Duration::from_secs(3);

pub(super) struct ActiveScan {
    id: u64,
    pub(super) cancel: Arc<AtomicBool>,
    /// When the scan last reported progress (or started).
    last_progress: Instant,
    /// The "no progress" note is showing.
    stall_reported: bool,
    /// When Cancel was clicked.
    cancel_requested: Option<Instant>,
    /// The scan of a library being added: the Scan popup follows it while it is open.
    pub(super) in_popup: bool,
    /// When it began, and how far it is: the video files found while it looks through the
    /// folder (`total` 0), then the files checked of `total`, and how many were looked up online.
    started: Instant,
    checked: usize,
    total: usize,
    looked_up: usize,
    /// Videos deleted while it ran, taken out again after its results are merged (see
    /// [`merge::forget_deleted`]).
    pub(super) deleted: HashSet<String>,
    /// A write can arrive after discovery read a file but before its row exists.
    pub(super) watch_paths: folder_watch::WatchPaths,
}

/// A scan can pause before reading a relocated library, or before committing removals.
pub(super) enum DriveReview {
    Reconnect {
        id: u64,
        generation: u64,
        identity: String,
    },
    Changes {
        id: u64,
        generation: u64,
        result: Box<ScanResult>,
        identity: Option<String>,
        missing: Vec<String>,
    },
}

/// The scan that is running, the one that has to follow it, and the watch that can ask for one.
#[derive(Default)]
pub(super) struct ScanState {
    pub(super) active: Option<ActiveScan>,
    next_id: u64,
    /// A folder change or a rescan requested during an IMDb search needs one follow-up scan.
    pub(super) again: bool,
    /// Watches the active scan: notes a stall and abandons a cancelled scan that does not stop.
    pub(super) timer: slint::Timer,
    pub(super) drive_review: Option<DriveReview>,
    /// Watches the open library's folder for videos deleted, moved or renamed by hand (see
    /// [`videos_left`]). `None` while no library is open.
    pub(super) watch: Option<FolderWatch>,
    /// A metadata import retires provider replies but keeps the same folder watch.
    pub(super) watch_generation: Option<u64>,
}

pub(super) fn register(ui: &MainWindow) {
    let weak = ui.as_weak();
    let scan = ui.global::<ScanData>();
    scan.on_accept_drive(move || {
        let Some(ui) = weak.upgrade() else { return };
        accept_drive(&ui);
    });
    let weak = ui.as_weak();
    scan.on_reject_drive(move || {
        let Some(ui) = weak.upgrade() else { return };
        reject_drive(&ui);
    });

    {
        let weak = ui.as_weak();
        scan.on_rescan(move || {
            if let Some(ui) = weak.upgrade() {
                request_rescan(&ui, false);
            }
        });
    }

    {
        let weak = ui.as_weak();
        ui.global::<ScanData>().on_cancel(move || {
            let Some(ui) = weak.upgrade() else { return };
            let rc = app();
            let mut st = rc.borrow_mut();
            if let Some(active) = st.scan.active.as_mut() {
                active.cancel.store(true, Ordering::Relaxed);
                active.cancel_requested.get_or_insert_with(Instant::now);
                report(&ui, active.in_popup, "Cancelling scan…");
            }
        });
    }
}

/// The question about the drive was answered with Continue.
fn accept_drive(ui: &MainWindow) {
    let pending = app().borrow_mut().scan.drive_review.take();
    ui.global::<ScanData>()
        .set_drive_question(SharedString::default());
    match pending {
        Some(DriveReview::Reconnect {
            id,
            generation,
            identity,
        }) => {
            let rc = app();
            let st = rc.borrow();
            if st.catalog_generation == generation
                && let Some(active) = st.scan.active.as_ref().filter(|scan| scan.id == id)
            {
                let popup = active.in_popup;
                drop(st);
                scan_with_root(ui, popup, Some(identity));
            }
        }
        Some(DriveReview::Changes {
            id,
            generation,
            result,
            identity,
            missing,
        }) => {
            accept_changes(ui, id, generation, result, identity, missing);
        }
        None => {}
    }
}

/// Commits a scan whose removals or replacements were reviewed, if the drive still agrees with it.
fn accept_changes(
    ui: &MainWindow,
    id: u64,
    generation: u64,
    mut result: Box<ScanResult>,
    identity: Option<String>,
    missing: Vec<String>,
) {
    let rc = app();
    let mut st = rc.borrow_mut();
    if st.catalog_generation != generation {
        return;
    }
    let Some(scan) = st.scan.active.as_mut().filter(|scan| scan.id == id) else {
        return;
    };
    scan.last_progress = Instant::now();
    scan.stall_reported = false;
    let cancel = scan.cancel.clone();
    let popup = scan.in_popup;
    drop(st);
    // A network folder may have returned while the question was open.
    // Keep Cancel and its timeout active during these disk checks.
    report_progress(ui, popup, "Checking the reviewed paths…");
    start_scan_watchdog(ui, id);
    let started = in_background(ui, Interactive, move || {
        let valid = !cancel.load(Ordering::Relaxed)
            && media_identity::root_id(&result.folder) == identity
            && scanner::review_still_valid(&result, &missing, &cancel)
            && media_identity::root_id(&result.folder) == identity;
        if valid {
            scanner::accept_reviewed_replacements(&mut result);
        }
        move |ui: &MainWindow| {
            if !valid || cancel.load(Ordering::Relaxed) {
                discard_scan(
                    ui,
                    id,
                    generation,
                    "The reviewed paths changed or could not be verified. The catalogue is unchanged. Check the drive and rescan.",
                );
                return;
            }
            finish_scan(ui, id, generation, *result, identity, true);
        }
    });
    if !started {
        discard_scan(
            ui,
            id,
            generation,
            "Could not start the drive check. The catalogue is unchanged.",
        );
    }
}

/// The question about the drive was answered with Cancel: the catalogue stays as it is.
fn reject_drive(ui: &MainWindow) {
    let rc = app();
    let mut st = rc.borrow_mut();
    let scan_page = ui.global::<ScanData>();
    scan_page.set_drive_question(SharedString::default());
    if st.scan.drive_review.is_some() {
        check_library_files(ui, &mut st);
        st.scan.drive_review = None;
        let popup = st.scan.active.take().is_some_and(|scan| scan.in_popup);
        scan_page.set_running(false);
        st.scan.again = false;
        report_end(
            ui,
            popup,
            "Cancelled.",
            Vec::new(),
            "Catalogue left unchanged.",
        );
    }
}

/// Rescan and selecting the already-open library are both user requests.
/// A routine background ratings check can run alongside a scan, but an
/// interactive search would discard its results if a scan were in progress.
pub(super) fn request_rescan(ui: &MainWindow, adding: bool) {
    let put_off = put_off_rescan(&mut app().borrow_mut());
    if let Some(text) = put_off {
        report_end(ui, adding, "Rescan queued.", Vec::new(), text);
    } else {
        start_scan(ui, adding);
    }
}

/// Queues a rescan behind work whose result it would make useless, and says so: a running
/// search, an open match review, or an import. `None` when a scan can start at once.
pub(super) fn put_off_rescan(st: &mut AppState) -> Option<&'static str> {
    let queued = if imdb_search::busy(st) {
        "Rescan queued. It will start after the IMDb search and any match review."
    } else if st.catalogue_task == Some(CatalogueTask::Import) {
        "Rescan queued. It will start after the import."
    } else {
        return None;
    };
    Some(if std::mem::replace(&mut st.scan.again, true) {
        "A rescan is already queued for this library."
    } else {
        queued
    })
}

/// Starts a background scan of the open library. The scan reads a snapshot of the catalog and
/// returns its findings; [`finish_scan`] merges them on the UI thread. The scan of a library
/// being added (`adding`) is followed in the Scan popup; so is any scan started while the
/// popup follows one (Rescan from the menu replacing its scan, say), as the popup is what is
/// watched. Any other scan shows only in the progress bar under the toolbar until it ends.
pub(super) fn start_scan(ui: &MainWindow, adding: bool) {
    scan_with_root(ui, adding, None);
}

fn scan_with_root(ui: &MainWindow, adding: bool, reconnect: Option<String>) {
    let rc = app();
    let scan_page = ui.global::<ScanData>();
    let (request, hidden, scan_id, generation, in_popup, expected_root) = {
        let mut st = rc.borrow_mut();
        let in_popup = adding
            || (popup_follows(ui)
                && st
                    .loading
                    .pending
                    .as_ref()
                    .is_none_or(|load| load.opened_by != OpenedBy::Adding)
                && st.scan.active.as_ref().is_some_and(|scan| scan.in_popup));
        st.scan.drive_review = None;
        scan_page.set_drive_question(SharedString::default());
        let Some(folder) = st.catalog_folder.clone() else {
            if in_popup {
                drop(st);
                report_end(
                    ui,
                    true,
                    COULD_NOT_SCAN,
                    Vec::new(),
                    "No library is open to scan.",
                );
            }
            return;
        };
        if let Some(active) = st.scan.active.take() {
            active.cancel.store(true, Ordering::Relaxed);
        }
        st.scan.next_id += 1;
        let scan_id = st.scan.next_id;
        let cancel = Arc::new(AtomicBool::new(false));
        st.scan.active = Some(ActiveScan {
            id: scan_id,
            cancel: cancel.clone(),
            last_progress: Instant::now(),
            stall_reported: false,
            cancel_requested: None,
            in_popup,
            started: Instant::now(),
            checked: 0,
            total: 0,
            looked_up: 0,
            deleted: HashSet::new(),
            watch_paths: folder_watch::WatchPaths::default(),
        });
        // This scan looks through the folder as it is now.
        st.scan.again = false;
        let request = ScanRequest {
            folder,
            snapshot: scanner::snapshot_with_missing(&st.catalog, &st.missing_videos),
            api_key: st.config.omdb_api_key.clone(),
            omdb_key_added_unix_secs: st.config.omdb_key_added_unix_secs,
            tvdb: TvdbCredentials::new(&st.config.tvdb_api_key, &st.config.tvdb_pin),
            tvdb_key_added_unix_secs: st.config.tvdb_key_added_unix_secs,
            tmdb: TmdbToken::new(&st.config.tmdb_read_access_token),
            tmdb_token_added_unix_secs: st.config.tmdb_token_added_unix_secs,
            ignore_samples: st.config.ignore_samples_and_trailers,
            cancel,
            now: unix_now(),
        };
        (
            request,
            scanner::hidden_snapshot(&st.hidden_extras),
            scan_id,
            st.catalog_generation,
            in_popup,
            st.catalog.root_identity.clone(),
        )
    };

    scan_page.set_running(true);
    scan_page.set_progress(0.0);
    if in_popup && popup_follows(ui) {
        scan_page.set_following(true);
        scan_page.set_popup_progress(0.0);
        set_popup_details(ui, popup::scan_progress_details(0, 0, 0, Duration::ZERO));
    }
    report_progress(ui, in_popup, "Looking through the folder…");
    start_scan_watchdog(ui, scan_id);

    let weak = ui.as_weak();
    let worker = thread::Builder::new()
        .name("library-scan".into())
        .spawn(move || {
            let _activity = resources::activity();
            let progress_ui = weak.clone();
            let mut last_sent: Option<Instant> = None;
            let folder = request.folder.clone();
            // The identity lookup can itself wake a disconnected network drive.
            let before = if request.cancel.load(Ordering::Relaxed) {
                None
            } else {
                media_identity::root_id(&folder)
            };
            if request.cancel.load(Ordering::Relaxed) {
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = weak.upgrade() {
                        discard_scan(&ui, scan_id, generation, "The scan was cancelled.");
                    }
                });
                return;
            }
            if reconnect.is_none()
                && !expected_root.is_empty()
                && let Some(identity) = before
                    .as_ref()
                    .filter(|id| !media_identity::same_root(&expected_root, id))
                    .cloned()
            {
                // No lookup or catalogue mutation takes place on a different drive
                // until the user has identified this as the same collection.
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = weak.upgrade() else { return };
                    let rc = app();
                    let mut st = rc.borrow_mut();
                    if st.catalog_generation != generation
                        || !st
                            .scan
                            .active
                            .as_ref()
                            .is_some_and(|scan| scan.id == scan_id)
                    {
                        return;
                    }
                    let scan_data = ui.global::<ScanData>();
                    if st
                        .scan
                        .active
                        .as_ref()
                        .is_some_and(|scan| scan.cancel.load(Ordering::Relaxed))
                    {
                        let popup = st.scan.active.take().is_some_and(|scan| scan.in_popup);
                        st.scan.timer.stop();
                        scan_data.set_running(false);
                        report_end(
                            &ui,
                            popup,
                            "Cancelled.",
                            Vec::new(),
                            "Catalogue left unchanged.",
                        );
                        return;
                    }
                    st.scan.timer.stop();
                    st.scan.drive_review = Some(DriveReview::Reconnect {
                        id: scan_id,
                        generation,
                        identity,
                    });
                    let question = format!(
                        "The drive or folder at {} has changed. Continue only if you moved or restored the same collection here. A complete scan will associate its history with this location. Otherwise cancel and reconnect the original drive.",
                        folder.display()
                    );
                    scan_data.set_drive_question(question.into());
                });
                return;
            }
            let expected_root = reconnect.unwrap_or(expected_root);
            let known = !expected_root.is_empty();
            let wrong_volume = known
                && !before
                    .as_ref()
                    .is_some_and(|now| media_identity::same_root(&expected_root, now));
            let mut result = if wrong_volume {
                ScanResult {
                    folder: folder.clone(),
                    folder_missing: true,
                    walk_incomplete: true,
                    ..Default::default()
                }
            } else {
                scanner::scan_with_hidden(request, hidden, known, |event| {
                    // OMDb lookups are reported one by one (each takes a while anyway). Finding files
                    // and checking cached ones are fast, so those updates are limited to one per
                    // PROGRESS_INTERVAL, plus the last one; a folder walk no longer sends the UI thread
                    // one update per file found.
                    let lookup = event.total > 0 && !event.from_cache;
                    let last = event.total > 0 && event.current == event.total;
                    let due = lookup
                        || last
                        || last_sent.is_none_or(|t| t.elapsed() >= PROGRESS_INTERVAL);
                    if !due {
                        return;
                    }
                    last_sent = Some(Instant::now());
                    let handle = progress_ui.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(ui) = handle.upgrade() {
                            show_progress(&ui, scan_id, &event);
                        }
                    });
                })
            };
            let after = media_identity::root_id(&folder);
            if wrong_volume || before != after {
                result.folder_missing = true;
                result.walk_incomplete = true;
            }
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = weak.upgrade() {
                    finish_scan(&ui, scan_id, generation, result, after, false);
                }
            });
        });
    if let Err(error) = worker {
        discard_scan(
            ui,
            scan_id,
            generation,
            &format!("Could not start the scan. {error}"),
        );
    }
}

/// Only the worker for the current scan may dismiss its progress or review.
fn discard_scan(ui: &MainWindow, id: u64, generation: u64, reason: &str) {
    let rc = app();
    let mut st = rc.borrow_mut();
    if st.catalog_generation != generation || st.scan.active.as_ref().map(|s| s.id) != Some(id) {
        return;
    }
    let Some(scan) = st.scan.active.take() else {
        return;
    };
    let cancelled = scan.cancel.swap(true, Ordering::Relaxed);
    if !st.missing_videos.is_empty() || st.path_check.is_some() {
        check_library_files(ui, &mut st);
    }
    st.scan.timer.stop();
    st.scan.drive_review = None;
    let scan_page = ui.global::<ScanData>();
    scan_page.set_running(false);
    scan_page.set_drive_question(SharedString::default());
    if cancelled {
        st.scan.again = false;
        report_end(
            ui,
            scan.in_popup,
            "Cancelled.",
            Vec::new(),
            "Catalogue left unchanged.",
        );
    } else {
        report_end(ui, scan.in_popup, "Stopped.", Vec::new(), reason);
        // A second rename may already have been reported while the
        // confirmation was on screen. Never apply that stale review.
        schedule_pending_rescan(ui, &st);
    }
}

/// Checks the active scan once a second. It notes a scan that has stopped making progress, and
/// abandons a cancelled scan that has not stopped within [`CANCEL_GRACE`]: its thread may be
/// stuck in a call to a drive that does not respond, and its late result is discarded by id.
fn start_scan_watchdog(ui: &MainWindow, scan_id: u64) {
    let weak = ui.as_weak();
    app().borrow().scan.timer.start(
        slint::TimerMode::Repeated,
        Duration::from_secs(1),
        move || {
            let Some(ui) = weak.upgrade() else { return };
            let rc = app();
            let mut st = rc.borrow_mut();
            let Some(active) = st.scan.active.as_mut().filter(|s| s.id == scan_id) else {
                st.scan.timer.stop();
                return;
            };
            let in_popup = active.in_popup;
            if let Some(asked) = active.cancel_requested {
                if asked.elapsed() >= CANCEL_GRACE {
                    st.scan.active = None;
                    st.scan.timer.stop();
                    ui.global::<ScanData>().set_running(false);
                    report_end(
                        &ui,
                        in_popup,
                        "Cancelled.",
                        Vec::new(),
                        "Scan cancelled. The library folder stopped responding, so the scan was \
                         abandoned; nothing was changed.",
                    );
                }
                return;
            }
            // The popup's clock.
            if in_popup && popup_follows(&ui) {
                set_popup_details(
                    &ui,
                    popup::scan_progress_details(
                        active.checked,
                        active.total,
                        active.looked_up,
                        active.started.elapsed(),
                    ),
                );
            }
            if !active.stall_reported && active.last_progress.elapsed() >= SCAN_STALL_NOTICE {
                active.stall_reported = true;
                report(
                    &ui,
                    in_popup,
                    format!(
                        "The scan has made no progress for {} seconds: the library's drive or \
                         the network is not responding. Cancel stops it.",
                        SCAN_STALL_NOTICE.as_secs()
                    ),
                );
            }
        },
    );
}

/// The scanner reports a network lookup before waiting for the reply.
fn files_checked(event: &ScanProgressEvent) -> usize {
    if event.total > 0 && !event.from_cache {
        event.current.saturating_sub(1)
    } else {
        event.current
    }
}

fn show_progress(ui: &MainWindow, scan_id: u64, event: &ScanProgressEvent) {
    let rc = app();
    let mut st = rc.borrow_mut();
    let Some(active) = st.scan.active.as_mut().filter(|s| s.id == scan_id) else {
        return;
    };
    if active.cancel.load(Ordering::Relaxed) {
        return;
    }
    active.last_progress = Instant::now();
    active.stall_reported = false;
    let checked = files_checked(event);
    active.checked = checked;
    active.total = event.total;
    active.looked_up = event.fetched_count;
    let (in_popup, looked_up, time) = (active.in_popup, active.looked_up, active.started.elapsed());
    drop(st);
    let scan = ui.global::<ScanData>();
    if event.total > 0 {
        scan.set_progress(checked as f32 / event.total as f32);
    }
    if !(in_popup && popup_follows(ui)) {
        return;
    }
    if event.total > 0 {
        scan.set_popup_progress(checked as f32 / event.total as f32);
    }
    set_popup_details(
        ui,
        popup::scan_progress_details(checked, event.total, looked_up, time),
    );
    let doing = if event.total == 0 {
        "Looking through the folder…".to_string()
    } else if event.from_cache {
        format!("Checked: {}", event.filename)
    } else {
        format!("Looking up: {}", event.filename)
    };
    report_progress(ui, true, doing);
}

pub(super) fn video_count(n: usize) -> String {
    format!("{n} video{}", if n == 1 { "" } else { "s" })
}

/// How a scan ended, in a sentence: the videos in the catalog, and what the scan did.
fn scan_head(st: &AppState, result: &ScanResult, summary: &MergeSummary) -> String {
    let total = video_count(st.catalog.entries.len());
    let mut facts = Vec::new();
    if summary.moved > 0 {
        facts.push(format!("{} moved", summary.moved));
    }
    if summary.pruned > 0 {
        facts.push(format!("{} removed", summary.pruned));
    }
    let changes = if facts.is_empty() {
        String::new()
    } else {
        format!(" ({})", facts.join(", "))
    };
    let counts = format!(
        "{} looked up, {} already catalogued.",
        result.fetched_count, result.cached_count
    );
    if result.cancelled {
        format!("Scan cancelled — {total} in the catalogue{changes}. {counts} Nothing was removed.")
    } else {
        format!("Ready — {total}{changes}. {counts}")
    }
}

fn needs_movie_or_tv_key(no_tvdb: bool, movie: bool, matched: bool) -> bool {
    !matched && (movie || no_tvdb)
}

/// What to know about a finished scan, after `problems` (notices gathered while it ran): a
/// service's trouble, files left for the next scan, folders that could not be read (named
/// unless the Scan popup lists them: `folders_listed`), a missing key.
fn scan_problems(
    st: &AppState,
    result: &ScanResult,
    mut problems: Vec<String>,
    folders_listed: bool,
) -> Vec<String> {
    let sentence = |problem: &str| {
        if problem.ends_with(['.', '!', '?']) {
            problem.to_string()
        } else {
            format!("{problem}.")
        }
    };
    if let Some(problem) = &result.tvdb_problem {
        problems.push(sentence(problem));
    }
    if let Some(problem) = &result.tmdb_problem {
        problems.push(sentence(problem));
    }
    if let Some(problem) = &result.omdb_problem {
        problems.push(sentence(problem));
    }
    if (result.tvdb_problem.is_some()
        || result.tmdb_problem.is_some()
        || result.omdb_problem.is_some())
        && result.pending_lookups > 0
    {
        problems.push(format!(
            "{} file{} will be checked on the next scan.",
            result.pending_lookups,
            if result.pending_lookups == 1 { "" } else { "s" }
        ));
    }
    if result.imdb_pending > 0 {
        problems.push(format!(
            "KinoChest will retry IMDb ratings and links for {} on the next scan.",
            video_count(result.imdb_pending)
        ));
    }
    if !result.deferred_renames.is_empty() {
        problems.push(
            "Some renames could not be verified. KinoChest kept the original records. Check the drive, filenames and links, then rescan."
                .to_owned(),
        );
    }
    if !result.unreadable_dirs.is_empty() {
        problems.push(popup::unreadable_note(
            &result.unreadable_dirs,
            folders_listed,
        ));
    }
    if result.walk_incomplete && !result.cancelled {
        problems
            .push("The library folder could not be fully read; nothing was removed.".to_string());
    }
    if result.skipped_names > 0 {
        problems.push(format!(
            "KinoChest skipped {} file{} with invalid UTF-8 names.",
            result.skipped_names,
            if result.skipped_names == 1 { "" } else { "s" }
        ));
    }
    // Movies need TMDB or OMDb; shows any of TVDb, TMDB, and OMDb.
    if st.config.omdb_api_key.trim().is_empty()
        && st.config.tmdb_read_access_token.trim().is_empty()
        && st.catalog.entries.values().any(|record| {
            needs_movie_or_tv_key(
                st.config.tvdb_api_key.trim().is_empty(),
                matches!(record, AxonCatalogRecord::Movie { .. }),
                record.has_match(),
            )
        })
    {
        let can_search =
            st.catalog.entries.values().any(|record| {
                imdb_data::movies::eligible(record) || imdb_data::tv::eligible(record)
            });
        problems.push(if can_search {
            "Use Library → Find Unmatched… to check IMDb without an API key.".to_string()
        } else {
            "Use Fix Match… to check individual files that need attention.".to_string()
        });
    }
    if !result.cancelled
        && let Some(note) = imdb_search::scan_rating_note(&st.catalog)
    {
        problems.push(note);
    }
    problems
}

/// A verified rename also vacates its old path. Count that file once,
/// separately from missing files that will leave the catalogue.
fn review_paths(scan: &ScanResult, missing: &[String]) -> Vec<String> {
    use scanner::shown_key;
    const EXAMPLES: usize = 5;
    let mut changes = Vec::new();
    let mut moves: BTreeMap<&str, &str> = scan
        .moved
        .iter()
        .map(|m| (m.from.as_str(), m.to.as_str()))
        .collect();
    // Re-resolved names and swaps describe the same direction in reverse.
    for (to, from) in scan.renamed_from.iter().chain(&scan.exchanged) {
        moves.insert(from, to);
    }
    if !moves.is_empty() {
        let mut rows = vec![match moves.len() {
            1 => "One video moved or changed its name.".to_string(),
            n => format!("{n} videos moved or changed their names."),
        }];
        for (from, to) in moves.iter().take(EXAMPLES) {
            rows.push(format!("{} → {}", shown_key(from), shown_key(to)));
        }
        if moves.len() > EXAMPLES {
            rows.push(format!("… and {} more.", moves.len() - EXAMPLES));
        }
        changes.push(rows.join("\n"));
    }
    let others = missing
        .iter()
        .filter(|key| !moves.contains_key(key.as_str()));
    let n = others.clone().count();
    if n > 0 {
        let mut rows = vec![match n {
            1 => "One missing video will leave the catalogue.".to_string(),
            _ => format!("{n} missing videos will leave the catalogue."),
        }];
        rows.extend(others.take(EXAMPLES).map(|k| shown_key(k)));
        if n > EXAMPLES {
            rows.push(format!("… and {} more.", n - EXAMPLES));
        }
        changes.push(rows.join("\n"));
    }
    changes
}

/// A partial first scan can bind a new catalogue to the verified drive.
/// Switching a saved identity always requires a completed scan, even when
/// the old catalogue happens to have no videos in it.
fn partial_scan_allowed(stored: &str, observed: Option<&str>, has_videos: bool) -> bool {
    observed.is_some_and(|id| {
        !id.is_empty()
            && (media_identity::same_root(stored, id) || (stored.is_empty() && !has_videos))
    })
}

/// Merges a finished scan into the catalog and shows how it went: in the Scan popup when
/// it follows the library being added (what the library holds now, what the scan did, and
/// anything to know), else as a message when there is something to tell (new or changed
/// videos, a cancel, a problem); a scan that changed nothing passes silently.
fn finish_scan(
    ui: &MainWindow,
    scan_id: u64,
    generation: u64,
    mut result: ScanResult,
    root_identity: Option<String>,
    confirmed: bool,
) {
    let rc = app();
    let mut st = rc.borrow_mut();
    let Some((in_popup, started)) = st
        .scan
        .active
        .as_ref()
        .filter(|s| s.id == scan_id)
        .map(|s| (s.in_popup, s.started))
    else {
        // A newer scan, opening another library, or an abandoned Cancel replaced this one.
        return;
    };
    if st
        .scan
        .active
        .as_ref()
        .is_some_and(|scan| scan.cancel_requested.is_some() || scan.cancel.load(Ordering::Relaxed))
    {
        result.cancelled = true;
    }
    let scan_page = ui.global::<ScanData>();
    if (!confirmed || result.cancelled)
        && !result.folder_missing
        && generation == st.catalog_generation
        && st.catalog_folder.as_ref() == Some(&result.folder)
    {
        let has_videos = !st.catalog.entries.is_empty()
            || !st.hidden_extras.is_empty()
            || !st.missing_videos.is_empty();
        let unverified = !root_identity
            .as_deref()
            .is_some_and(|now| media_identity::same_root(&st.catalog.root_identity, now));
        if (result.cancelled || result.walk_incomplete)
            && !partial_scan_allowed(
                &st.catalog.root_identity,
                root_identity.as_deref(),
                has_videos,
            )
        {
            // A partial scan can also replace existing records at reused paths.
            st.scan.active = None;
            st.scan.timer.stop();
            if result.cancelled {
                st.scan.again = false;
            } else {
                schedule_pending_rescan(ui, &st);
            }
            scan_page.set_running(false);
            report_end(
                ui,
                in_popup,
                "Stopped.",
                Vec::new(),
                "A complete scan is needed to verify this drive. Catalogue left unchanged.",
            );
            return;
        }
        let missing: Vec<_> = st
            .catalog
            .entries
            .keys()
            .chain(st.missing_videos.keys())
            // A hidden extra is eligible for review only as a verified rename.
            .chain(
                result
                    .hidden_sources
                    .iter()
                    .filter(|key| st.hidden_extras.contains_key(*key)),
            )
            .filter(|key| result.can_remove(key))
            .cloned()
            .collect();
        // A mounted subfolder can disappear even when the root ID stays
        // unchanged. Review every removal regardless of the fraction missing.
        let changed_files = !result.refreshed.is_empty()
            || !result.deferred_replacements.is_empty()
            || result.resolved.iter().any(|(key, new)| {
                st.catalog
                    .entries
                    .get(key)
                    .or_else(|| st.missing_videos.get(key))
                    .is_some_and(|old| old.fingerprint() != new.fingerprint())
            });
        if !result.cancelled
            && !result.walk_incomplete
            && (!missing.is_empty()
                || !result.exchanged.is_empty()
                || !result.deferred_replacements.is_empty()
                || (unverified && changed_files))
        {
            st.scan.timer.stop();
            let check_paths = !missing.is_empty()
                || !result.deferred_replacements.is_empty()
                || !result.exchanged.is_empty();
            let mut changes = review_paths(&result, &missing);
            let replacements = &result.deferred_replacements;
            if let Some((key, _)) = replacements.first_key_value() {
                let message = if replacements.len() == 1 {
                    format!(
                        "KinoChest could not identify the changed video “{key}”. Continuing will clear its old automatic match and use the filename."
                    )
                } else {
                    format!(
                        "KinoChest could not identify {} changed videos. Continuing will clear their old automatic matches and use the filenames.",
                        replacements.len()
                    )
                };
                changes.push(format!(
                    "{message} KinoChest will retry when a provider is available."
                ));
            }
            if unverified && changed_files {
                changes.push("KinoChest could not verify the original drive.".to_owned());
            }
            scan_page.set_drive_question(
                format!(
                    "Check the drive for {}.\n\n{}\n\nContinue only if the drive is connected and you expect these changes. KinoChest will update the catalogue and leave your files in place.",
                    result.folder.display(),
                    changes.join("\n")
                )
                .into(),
            );
            st.scan.drive_review = Some(DriveReview::Changes {
                id: scan_id,
                generation,
                result: Box::new(result),
                identity: root_identity,
                missing,
            });
            if check_paths {
                check_library_files(ui, &mut st);
            }
            return;
        }
    }
    let (deleted, watch_paths) = st
        .scan
        .active
        .take()
        .map(|s| (s.deleted, s.watch_paths))
        .unwrap_or_default();
    if result.cancelled {
        st.scan.again = false;
    }
    st.scan.timer.stop();
    scan_page.set_running(false);
    // A cancelled scan's bar stays where it stopped.
    if !result.cancelled && !result.folder_missing {
        scan_page.set_progress(1.0);
        if in_popup && popup_follows(ui) {
            scan_page.set_popup_progress(1.0);
        }
    }

    let same_library = st.catalog_generation == generation
        && st.catalog_folder.as_deref() == Some(result.folder.as_path());
    if !same_library {
        report_end(
            ui,
            in_popup,
            "Stopped.",
            Vec::new(),
            "Scan results discarded: a different library is open.",
        );
        return;
    }
    if result.folder_missing {
        schedule_pending_rescan(ui, &st);
        let notices = std::mem::take(&mut st.notices);
        report_end(
            ui,
            in_popup,
            COULD_NOT_SCAN,
            Vec::new(),
            with_notices(
                format!(
                    "The library is offline, has changed drives or cannot be verified: {}. Reconnect the original drive. Nothing was changed.",
                    result.folder.display()
                ),
                notices,
            ),
        );
        return;
    }

    let selection = ViewSelection::open(ui, &st);
    let episode = technical::capture_series(ui, &st);
    let series = ui.global::<SeriesData>();
    let previous_rows = series.get_state().visible.then(|| {
        st.series
            .rows
            .iter()
            .map(|row| {
                SelectedVideo::capture_listed(&st.catalog, &st.missing_videos, &row.record_key)
            })
            .collect()
    });
    let mut summary = {
        let state = &mut *st;
        merge_available_files(
            &mut state.catalog,
            &mut state.missing_videos,
            &mut state.hidden_extras,
            &result,
            confirmed,
        )
    };
    for source in summary.relocated.keys() {
        st.missing_extras.remove(source);
    }
    st.pending_plays.relocate(&summary.relocated);
    if let Some(identity) = root_identity
        && st.catalog.root_identity != identity
        && ((!result.cancelled && !result.walk_incomplete)
            || (st.catalog.root_identity.is_empty() && !st.catalog.entries.is_empty()))
    {
        st.catalog.root_identity = identity;
        summary.refreshed += 1;
    }
    let forgotten = forget_deleted(&mut st.catalog, &deleted);
    // Recheck surviving rows only against the newly committed drive identity.
    // A cancelled scan can otherwise swallow its queued folder notification.
    let full_check = result.cancelled
        || result.walk_incomplete
        || st.path_check.is_some()
        || !st.missing_videos.is_empty();
    if let Some(paths) = visibility_after_scan(watch_paths, &summary, full_check) {
        // An earlier check saw only the pre-scan catalogue. Include newly
        // discovered and relocated videos without requesting another scan.
        check_library_paths(ui, &mut st, &paths);
    }
    if summary.changed() || forgotten > 0 {
        invalidate_catalog_menus(ui);
    }
    {
        let state = &mut *st;
        state.pending_plays.reconcile(|key| {
            state
                .catalog
                .entries
                .get(key)
                .or_else(|| state.hidden_extras.get(key))
                .map(|record| *record.fingerprint())
        });
    }
    if forgotten != 0 {
        refresh_series_links(&mut st);
    }
    selection.apply(ui, &mut st, &summary);
    technical::restore_series(ui, &mut st, episode, &summary);
    if let Some(rows) = previous_rows
        && series.get_state().visible
    {
        rebind_episode_rows(&st.series.rows, rows, &st.catalog, &summary);
    }
    let notices = std::mem::take(&mut st.notices);
    let first_save = !st.catalog_on_disk && !st.catalog.entries.is_empty();
    if summary.changed()
        || forgotten > 0
        || first_save
        || (st
            .saving
            .dirty
            .contains_key(&catalog_folder_key(&result.folder))
            && !ui.global::<SavingData>().get_saving())
    {
        let full = first_save || forgotten > 0 || summary.needs_full_save();
        save_record_edits(ui, &mut st, &mut summary.edits, full);
    }
    // The posters of the videos whose files are gone go too, once that save is written, unless
    // another video shows them.
    if !summary.pruned_posters.is_empty() {
        remember_removed_posters(
            &mut st,
            &result.folder,
            std::mem::take(&mut summary.pruned_posters),
        );
    }
    let stats = refresh_view(ui, &mut st, false);
    refresh_metadata(ui, &mut st, MetadataRefresh::Library);
    check_details_file(ui, &mut st);
    // The popup lists unreadable files and folders. A status message names them otherwise.
    let in_view = in_popup && popup_follows(ui);
    let problems = scan_problems(&st, &result, notices, in_view);
    if in_view {
        let details = popup::scan_result_details(
            st.catalog.entries.len(),
            &stats,
            &result,
            &summary,
            started.elapsed(),
        );
        let note = popup::scan_result_note(result.cancelled, &problems, st.catalog.entries.len());
        let outcome = if result.cancelled {
            "Cancelled."
        } else {
            "Done."
        };
        report_end(ui, true, outcome, details, note);
    } else if result.cancelled
        || summary.added + summary.updated + summary.moved + summary.pruned > 0
        || !problems.is_empty()
    {
        set_status(
            ui,
            with_notices(scan_head(&st, &result, &summary), problems),
        );
    }
    // Catalogued videos left the folder while this scan ran (see `videos_left`); a cancelled
    // scan leaves them to the next.
    schedule_pending_rescan(ui, &st);
}

pub(super) fn postpone_watch_scan(
    task: Option<CatalogueTask>,
    matching: bool,
    closing: bool,
) -> bool {
    matching || closing || matches!(task, Some(CatalogueTask::Import | CatalogueTask::Recycle))
}

/// Run after the caller releases its UI borrow. A queued manual request or
/// folder change may start a follow-up scan only for the same library.
pub(super) fn schedule_pending_rescan(ui: &MainWindow, st: &AppState) {
    if st.scan.again
        && st.scan.active.is_none()
        && let Some(watch) = st.scan.watch_generation
    {
        let weak = ui.as_weak();
        slint::Timer::single_shot(Duration::ZERO, move || {
            let Some(ui) = weak.upgrade() else { return };
            let rc = app();
            let st = rc.borrow();
            if st.scan.watch_generation == Some(watch)
                && st.scan.again
                && st.scan.active.is_none()
                && st.catalogue_task.is_none()
                && !postpone_watch_scan(
                    st.catalogue_task,
                    imdb_search::busy(&st) || !st.rematch.revisions.is_empty(),
                    st.saving.close_when_saved,
                )
            {
                drop(st);
                start_scan(&ui, false);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::{super::session::Session, *};

    #[test]
    fn manual_rescans_share_one_pending_scan_until_matching_finishes() {
        let _session = Session::start("put-off-rescan");
        let rc = app();
        let mut st = rc.borrow_mut();
        assert_eq!(put_off_rescan(&mut st), None);
        assert!(!st.scan.again);
        st.imdb.running = Some(Arc::default());
        let said = put_off_rescan(&mut st).unwrap();
        assert!(said.starts_with("Rescan queued") && said.contains("IMDb search"));
        assert!(st.scan.again);
        let said = put_off_rescan(&mut st).unwrap();
        assert!(said.contains("already queued"));
        // A watch notification can have set the same flag. Only the scan
        // itself consumes it, after checking that the library is still open.
        st.imdb.running = None;
        assert_eq!(put_off_rescan(&mut st), None);
        assert!(st.scan.again);
        // An import would be given up if the library changed under it. An export
        // has its own copy, and files on their way to the Recycle Bin are no reason
        // to refuse a rescan asked for by hand.
        st.scan.again = false;
        for (task, waits) in [
            (CatalogueTask::Import, true),
            (CatalogueTask::Export, false),
            (CatalogueTask::Recycle, false),
        ] {
            st.catalogue_task = Some(task);
            let said = put_off_rescan(&mut st);
            assert_eq!(said.is_some_and(|said| said.contains("the import")), waits);
            assert_eq!(std::mem::take(&mut st.scan.again), waits);
        }
    }

    #[test]
    fn a_pending_lookup_is_not_a_completed_check() {
        let mut event = ScanProgressEvent {
            current: 1,
            total: 1,
            filename: String::new(),
            from_cache: false,
            fetched_count: 0,
        };
        assert_eq!(files_checked(&event), 0);
        event.current = 3;
        event.total = 3;
        assert_eq!(files_checked(&event), 2);
        event.from_cache = true;
        assert_eq!(files_checked(&event), 3);
        event.total = 0;
        assert_eq!(files_checked(&event), 3);
    }

    #[test]
    fn tvdb_only_does_not_request_movie_keys_for_unmatched_episodes() {
        assert!(!needs_movie_or_tv_key(false, false, false));
        assert!(needs_movie_or_tv_key(false, true, false));
        assert!(needs_movie_or_tv_key(true, false, false));
        assert!(!needs_movie_or_tv_key(true, true, true));
    }

    #[test]
    fn review_separates_moved_files_from_missing_ones_even_in_a_rename_chain() {
        let mut result = ScanResult::default();
        result.moved.push(scanner::MovedEntry {
            from: "A.mkv".into(),
            to: "B.mkv".into(),
            file_path: String::new(),
            raw_filename: "B.mkv".into(),
            fingerprint: Default::default(),
        });
        result.renamed_from.insert("C.mkv".into(), "B.mkv".into());
        result.exchanged = BTreeMap::from([
            ("B.mkv".into(), "A.mkv".into()),
            ("C.mkv".into(), "B.mkv".into()),
        ]);
        let rows = review_paths(&result, &["A.mkv".into(), "D.mkv".into()]);
        assert_eq!(
            rows,
            [
                "2 videos moved or changed their names.\nA.mkv → B.mkv\nB.mkv → C.mkv",
                "One missing video will leave the catalogue.\nD.mkv"
            ]
        );
        assert_eq!(review_paths(&result, &["A.mkv".into()]).len(), 1);
    }

    #[test]
    fn a_large_review_limits_examples_without_hiding_totals() {
        let mut result = ScanResult::default();
        let mut absent = Vec::new();
        for n in 0..300 {
            result
                .renamed_from
                .insert(format!("New{n}.mkv"), format!("Old{n}.mkv"));
            absent.push(format!("Old{n}.mkv"));
            absent.push(format!("Gone{n}.mkv"));
        }
        let rows = review_paths(&result, &absent);
        assert_eq!(rows.len(), 2);
        assert!(rows[0].starts_with("300 videos"));
        assert!(rows[1].starts_with("300 missing"));
        assert!(
            rows.iter()
                .all(|s| s.lines().count() == 7 && s.ends_with("295 more."))
        );
    }

    #[test]
    fn partial_scans_cannot_mix_library_drives() {
        assert!(!partial_scan_allowed("first", Some("second"), false));
        assert!(!partial_scan_allowed("first", Some("second"), true));
        assert!(!partial_scan_allowed("", None, false));
        assert!(!partial_scan_allowed("", Some("first"), true));
        assert!(partial_scan_allowed("", Some("first"), false));
        assert!(partial_scan_allowed("first", Some("first"), true));
    }

    #[test]
    fn watch_scans_wait_for_matching_and_resume_afterwards() {
        assert!(postpone_watch_scan(None, true, false));
        assert!(postpone_watch_scan(None, false, true));
        assert!(postpone_watch_scan(
            Some(CatalogueTask::Import),
            false,
            false
        ));
        assert!(postpone_watch_scan(
            Some(CatalogueTask::Recycle),
            false,
            false
        ));
        assert!(!postpone_watch_scan(None, false, false));
        assert!(!postpone_watch_scan(
            Some(CatalogueTask::Export),
            false,
            false
        ));
    }
}
