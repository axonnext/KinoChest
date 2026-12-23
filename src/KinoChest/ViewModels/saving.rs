//! Saves to the catalogue and the settings, and closing the window only once they have finished.
use super::{
    AppState, MainWindow, SavingData, app,
    covers::save_poster_urls,
    library::finish_open_library,
    scan::schedule_pending_rescan,
    set_status,
    settings::{keep_pending_settings, queue_config_save, use_settings},
    transfer::catalogue_busy,
    with_notices,
};
use crate::Core::{
    axon_store::catalog_folder_key,
    catalogue::{self, CatalogUpdate, records::SaveRecords},
    disk_worker::{Job, Outcome},
    merge::RecordEdits,
    models::PosterKind,
    posters::posters_dir,
};
use slint::{CloseRequestResponse, ComponentHandle, SharedString};
use std::{
    collections::{BTreeSet, HashMap},
    path::{Path, PathBuf},
    time::Duration,
};

/// A catalog save with no answer from the drive for this long gets a note in the status bar.
const SLOW_SAVE_NOTICE: Duration = Duration::from_secs(10);

/// What is waiting to be written, and whether the window closes once it is.
#[derive(Default)]
pub(super) struct SavingState {
    // The last unacknowledged update survives a library switch, including
    // any later failed write. Only the matching acknowledgement releases it.
    pub(super) dirty: HashMap<PathBuf, (u64, CatalogUpdate)>,
    /// Sequence number of the newest catalog save handed to the disk worker. Only its outcome
    /// clears "Saving…".
    latest: u64,
    pub(super) close_when_saved: bool,
    /// Notes a catalog save that is slow to finish ([`SLOW_SAVE_NOTICE`]).
    pub(super) timer: slint::Timer,
    /// Keep removal candidates through coalescing and failed save attempts.
    poster_cleanup: HashMap<PathBuf, BTreeSet<(PosterKind, String)>>,
}

impl<'a> SaveRecords<'a> {
    /// The open library's three maps, borrowed until the snapshot is taken.
    pub(super) fn of(st: &'a AppState) -> Self {
        Self {
            catalog: &st.catalog,
            hidden: &st.hidden_extras,
            missing: &st.missing_videos,
        }
    }
}

pub(super) fn queue_catalog_save(ui: &MainWindow, st: &mut AppState) {
    let update = CatalogUpdate::full(SaveRecords::of(st).snapshot());
    submit_full_save(ui, st, update);
}

fn submit_full_save(ui: &MainWindow, st: &mut AppState, update: CatalogUpdate) {
    // Full snapshots and their amendments include every pending poster change.
    let pending = std::mem::take(&mut st.posters.urls_unsaved);
    st.posters.save_timer.stop();
    submit_catalog_update(ui, st, update);
    if !pending.old_posters.is_empty()
        && let Some(folder) = st.catalog_folder.clone()
    {
        remember_removed_posters(st, &folder, pending.old_posters.into_iter().collect());
    }
}

/// A pending scan may create or remove videos. Preserve the complete snapshot
/// and all intervening edits even if the earlier job has yet to reach disk.
pub(super) fn queue_record_save(ui: &MainWindow, st: &mut AppState, keys: &[&str]) {
    let Some(folder) = st.catalog_folder.as_deref() else {
        return;
    };
    let pending = st
        .saving
        .dirty
        .get(&catalog_folder_key(folder))
        .map(|(_, data)| data);
    let full = pending.is_some_and(|p| p.complete);
    if !st.catalog_on_disk && !full {
        return queue_catalog_save(ui, st);
    }
    let posters = full
        .then_some(&st.posters.urls_unsaved.keys)
        .into_iter()
        .flatten()
        .map(String::as_str);
    let Some(update) = SaveRecords::of(st).edited(pending, keys.iter().copied().chain(posters))
    else {
        return queue_catalog_save(ui, st);
    };
    if full {
        submit_full_save(ui, st, update);
    } else {
        submit_catalog_update(ui, st, update);
    }
}

/// An edit batch contains all direct changes plus any shelves or series
/// information propagated to related rows. Never split it across commits.
pub(super) fn save_record_edits(
    ui: &MainWindow,
    st: &mut AppState,
    edits: &mut RecordEdits,
    full: bool,
) {
    if full || edits.identity_changed {
        queue_catalog_save(ui, st);
    } else {
        let keys: Vec<_> = edits.keys.iter().map(String::as_str).collect();
        queue_record_save(ui, st, &keys);
    }
    if !edits.old_posters.is_empty()
        && let Some(folder) = st.catalog_folder.clone()
    {
        remember_removed_posters(
            st,
            &folder,
            std::mem::take(&mut edits.old_posters).into_iter().collect(),
        );
    }
}

fn submit_catalog_update(ui: &MainWindow, st: &mut AppState, catalog: CatalogUpdate) {
    let (Some(folder), Some(disk)) = (st.catalog_folder.clone(), st.disk.as_ref()) else {
        return;
    };
    st.saving.latest += 1;
    st.saving.dirty.insert(
        catalog_folder_key(&folder),
        (st.saving.latest, catalog.clone()),
    );
    disk.submit(Job::SaveCatalog {
        file: st.catalog_path.clone(),
        folder,
        catalog,
        seq: st.saving.latest,
    });
    ui.global::<SavingData>().set_saving(true);
    if !st.saving.timer.running() {
        start_save_timer(ui, st);
    }
}

/// (Re)starts the countdown to the "still saving" note; it runs while a save is pending and
/// restarts whenever a write completes.
fn start_save_timer(ui: &MainWindow, st: &AppState) {
    let weak = ui.as_weak();
    st.saving
        .timer
        .start(slint::TimerMode::SingleShot, SLOW_SAVE_NOTICE, move || {
            let Some(ui) = weak.upgrade() else { return };
            let rc = app();
            let st = rc.borrow();
            if let Some(folder) = st
                .catalog_folder
                .as_deref()
                .filter(|_| ui.global::<SavingData>().get_saving())
            {
                set_status(
                    &ui,
                    format!(
                        "Still saving changes for {} to the catalogue. Please leave KinoChest open.",
                        folder.display()
                    ),
                );
            }
        });
}

/// A failed save still owns its posters. Wait for the newest save in the
/// same lane to be written before asking the catalogue which ones can go.
pub(super) fn remember_removed_posters(
    st: &mut AppState,
    folder: &Path,
    urls: Vec<(PosterKind, String)>,
) {
    st.saving
        .poster_cleanup
        .entry(catalog_folder_key(folder))
        .or_default()
        .extend(urls.into_iter().filter(|(_, url)| !url.trim().is_empty()));
}

fn take_cleanup(
    candidates: &mut HashMap<PathBuf, BTreeSet<(PosterKind, String)>>,
    folder: &Path,
    committed: bool,
) -> Option<Vec<(PosterKind, String)>> {
    if !committed {
        return None;
    }
    let urls = candidates.remove(&catalog_folder_key(folder))?;
    (!urls.is_empty()).then(|| urls.into_iter().collect())
}

/// Applies a disk worker outcome on the UI thread.
pub(super) fn handle_disk_outcome(ui: &MainWindow, outcome: Outcome) {
    let saving = ui.global::<SavingData>();
    match outcome {
        Outcome::CatalogLoaded {
            folder,
            load_id,
            result,
            absent_on_open,
        } => finish_open_library(ui, load_id, folder, result, absent_on_open),
        Outcome::CatalogSaved {
            folder,
            seq,
            result,
        } => {
            let rc = app();
            let mut st = rc.borrow_mut();
            let key = catalog_folder_key(&folder);
            let open = st
                .catalog_folder
                .as_deref()
                .is_some_and(|p| catalog_folder_key(p) == key);
            let current = st.saving.dirty.get(&key).is_some_and(|(n, _)| *n == seq);
            let committed = current && result.is_ok();
            if committed {
                st.saving.dirty.remove(&key);
            }
            if let Some(urls) = take_cleanup(&mut st.saving.poster_cleanup, &folder, committed)
                && let Some(disk) = &st.disk
            {
                disk.submit(Job::ForgetPosters {
                    file: st.catalog_path.clone(),
                    folder: folder.clone(),
                    posters: posters_dir(&st.settings.path),
                    urls,
                });
            }
            let latest = open && current;
            if latest {
                saving.set_saving(false);
                st.saving.timer.stop();
            } else if open {
                // The drive answered; the countdown for the newer save starts again.
                start_save_timer(ui, &st);
            }
            match result {
                Ok(()) => {
                    if open {
                        st.catalog_on_disk = true;
                    }
                }
                // The open library's document was moved or deleted, so the videos edited had
                // no document to change: the library is written whole, as it is open.
                Err(err) if latest && err == catalogue::NO_DOCUMENT => {
                    st.catalog_on_disk = false;
                    queue_catalog_save(ui, &mut st);
                }
                // Reported even for a library that is no longer open: an edit was not saved.
                Err(err) if current => {
                    saving.set_warning(
                        format!("Changes to {} have not been saved. {err}", folder.display())
                            .into(),
                    );
                }
                Err(_) => {}
            }
        }
        Outcome::ConfigSaved {
            number,
            announce,
            result,
        } => {
            let current = app().borrow().settings.pending == Some(number);
            if current && result.is_ok() {
                app().borrow_mut().settings.pending = None;
            }
            match result {
                Ok(saved) => {
                    app().borrow_mut().settings.changes.written(number);
                    use_settings(ui, saved.config, saved.notice, announce);
                }
                Err(err) => {
                    app().borrow_mut().settings.changes.save_failed(number);
                    if current {
                        saving.set_warning(format!("Settings could not be saved. {err}").into());
                    }
                    let notices = std::mem::take(&mut app().borrow_mut().notices);
                    set_status(
                        ui,
                        with_notices(format!("Settings not saved: {err}"), notices),
                    );
                }
            }
        }
        Outcome::ConfigChanged(theirs) => use_settings(ui, theirs.config, theirs.notice, false),
        Outcome::ConfigUnreadable(reason) => set_status(
            ui,
            format!(
                "The settings file was changed, but KinoChest cannot read it ({reason}); the \
                 settings in use stay until it can."
            ),
        ),
        Outcome::ConfigUnchanged | Outcome::PostersForgotten => {}
    }
    let rc = app();
    let mut st = rc.borrow_mut();
    if st.saving.close_when_saved && pending_user_edit(&st) {
        return;
    }
    finish_saves(ui, &mut st);
}

// Play and Fix Match can both change the catalogue after their workers return.
// Until then, even an empty disk queue does not mean it is safe to close.
pub(super) fn pending_user_edit(st: &AppState) -> bool {
    st.review.checking.is_some()
        || !st.pending_plays.active.is_empty()
        || !st.rematch.revisions.is_empty()
}

pub(super) fn keep_open_after_skips(
    ui: &MainWindow,
    st: &mut AppState,
    requested: usize,
    saved: usize,
) {
    if st.saving.close_when_saved && saved < requested {
        st.saving.close_when_saved = false;
        if !needs_save(st) {
            ui.global::<SavingData>()
                .set_warning(SharedString::default());
        }
    }
}

fn wait_for_user_edits(ui: &MainWindow) {
    let weak = ui.as_weak();
    slint::Timer::single_shot(Duration::from_millis(100), move || {
        let Some(ui) = weak.upgrade() else { return };
        let rc = app();
        let mut st = rc.borrow_mut();
        if !st.saving.close_when_saved {
            return;
        }
        if pending_user_edit(&st) {
            wait_for_user_edits(&ui);
        } else {
            // A failed launch or an unchanged match may have queued no write.
            finish_saves(&ui, &mut st);
        }
    });
}

fn finish_saves(ui: &MainWindow, st: &mut AppState) {
    if st.saving.close_when_saved && !needs_save(st) {
        // A poster lookup may have finished while the previous save ran.
        save_poster_urls(ui, st);
    }
    if !needs_save(st) {
        ui.global::<SavingData>()
            .set_warning(SharedString::default());
        if st.saving.close_when_saved && !keep_pending_settings(ui, st) {
            st.saving.close_when_saved = false;
            let _ = ui.hide();
        }
    }
}

fn needs_save(st: &AppState) -> bool {
    !st.saving.dirty.is_empty()
        || st.settings.pending.is_some()
        || (!st.settings.read_only && !st.settings.changes.is_empty())
}

fn retry_changes(ui: &MainWindow, st: &mut AppState) {
    let open = st.catalog_folder.as_deref().map(catalog_folder_key);
    let saving = ui.global::<SavingData>();
    if let Some(disk) = &st.disk {
        for (key, (seq, catalog)) in &mut st.saving.dirty {
            st.saving.latest += 1;
            *seq = st.saving.latest;
            disk.submit(Job::SaveCatalog {
                file: st.catalog_path.clone(),
                folder: PathBuf::from(catalog.library_root.as_str()),
                catalog: catalog.clone(),
                seq: *seq,
            });
            if open.as_ref() == Some(key) {
                saving.set_saving(true);
            }
        }
        if saving.get_saving() {
            start_save_timer(ui, st);
        }
    }
    if !st.settings.changes.is_empty() || st.settings.pending.is_some() {
        let _ = queue_config_save(st, false);
    }
}

pub(super) fn register(ui: &MainWindow) {
    let weak = ui.as_weak();
    ui.window().on_close_requested(move || {
        let Some(ui) = weak.upgrade() else {
            return CloseRequestResponse::HideWindow;
        };
        close_requested(&ui)
    });
    let weak = ui.as_weak();
    let saving = ui.global::<SavingData>();
    saving.on_retry(move || {
        let Some(ui) = weak.upgrade() else { return };
        let rc = app();
        let mut st = rc.borrow_mut();
        retry_changes(&ui, &mut st);
        let message = if st.saving.close_when_saved {
            "Retrying saves. The window will close when they finish successfully. Choose Keep editing to stay open."
        } else {
            "Retrying saves. Choose Keep editing to return to the library while they finish."
        };
        ui.global::<SavingData>().set_warning(message.into());
    });
    let weak = ui.as_weak();
    saving.on_stay(move || {
        let rc = app();
        let mut st = rc.borrow_mut();
        st.saving.close_when_saved = false;
        if let Some(ui) = weak.upgrade() {
            ui.global::<SavingData>()
                .set_warning(SharedString::default());
            schedule_pending_rescan(&ui, &st);
        }
    });
    let weak = ui.as_weak();
    saving.on_leave(move || {
        let Some(ui) = weak.upgrade() else { return };
        let rc = app();
        let mut st = rc.borrow_mut();
        if !catalogue_busy(&ui, &st) && !keep_pending_settings(&ui, &mut st) {
            drop(st);
            let _ = ui.hide();
        }
    });
}

/// The window closes at once when nothing is left to save. Otherwise it stays open, says what it is
/// waiting for, and closes when the last save has finished.
fn close_requested(ui: &MainWindow) -> CloseRequestResponse {
    let rc = app();
    let mut st = rc.borrow_mut();
    if catalogue_busy(ui, &st) || keep_pending_settings(ui, &mut st) {
        return CloseRequestResponse::KeepWindowShown;
    }
    save_poster_urls(ui, &mut st);
    let waiting = pending_user_edit(&st);
    if !waiting && !needs_save(&st) {
        return CloseRequestResponse::HideWindow;
    }
    if waiting && !st.saving.close_when_saved {
        wait_for_user_edits(ui);
    }
    st.saving.close_when_saved = true;
    let saving = ui.global::<SavingData>();
    if saving.get_warning().is_empty() {
        let message = if waiting {
            "KinoChest is finishing your last action. The window will close when the catalogue is saved."
        } else {
            "The window will close when all changes are saved. Choose Retry saves if a previous save failed."
        };
        saving.set_warning(message.into());
    }
    CloseRequestResponse::KeepWindowShown
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cleanup_survives_a_failed_or_superseded_write_in_its_own_library() {
        let folder = Path::new("Films");
        let movie = (PosterKind::Movie, String::from("poster"));
        let mut pending =
            HashMap::from([(catalog_folder_key(folder), BTreeSet::from([movie.clone()]))]);
        assert!(take_cleanup(&mut pending, folder, false).is_none());
        assert!(take_cleanup(&mut pending, Path::new("Other"), true).is_none());
        assert_eq!(take_cleanup(&mut pending, folder, true), Some(vec![movie]));
        assert!(take_cleanup(&mut pending, folder, true).is_none());
    }
}
