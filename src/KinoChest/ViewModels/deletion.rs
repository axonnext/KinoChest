//! Delete: the selection is checked before the question is asked, and again before anything moves.
use super::{
    AppState, DeleteQuestion, DeletionData, MainWindow, app,
    browse::invalidate_catalog_menus,
    in_background, refresh,
    saving::{queue_catalog_save, remember_removed_posters},
    set_status,
    settings::use_settings,
    transfer::{CatalogueTask, catalogue_busy, finish_catalogue_task, start_catalogue_task},
    visibility::{check_library_files, refresh_series_links},
};
use crate::Core::{
    background::Kind::Interactive,
    deletion::{
        self, DeletePlan, FileOutcome, FolderDecision, FolderOutcome, OtherFiles,
        recycle::{RECYCLE_BIN, drive_without_bin, move_to_recycle_bin},
    },
    media_identity,
    models::{self, library_path},
    playback::forget_recycled_video,
};
use slint::ComponentHandle;
use std::{
    collections::HashMap,
    path::PathBuf,
    time::{Duration, Instant},
};

/// How long the question waits for a count of what else is in the folders.
const COUNT_FOR: Duration = Duration::from_secs(3);

/// A Delete asked about and not yet answered: what it covers, in which library.
pub(super) struct PendingDelete {
    plan: DeletePlan,
    /// What the question says about where the files go and what goes with them.
    note: String,
    key: String,
    folder: PathBuf,
    root_id: String,
    generation: u64,
    identities: HashMap<PathBuf, media_identity::Identity>,
    fingerprints: HashMap<String, models::FileFingerprint>,
}

impl PendingDelete {
    fn still_current(&self, st: &AppState) -> bool {
        st.catalog_generation == self.generation
            && st.catalog_folder.as_ref() == Some(&self.folder)
            && (st.catalog.root_identity.is_empty() || st.catalog.root_identity == self.root_id)
            && deletion::plan(&st.catalog, &self.key).as_ref() == Some(&self.plan)
            && self.fingerprints.iter().all(|(key, fp)| {
                st.catalog
                    .entries
                    .get(key)
                    .is_some_and(|record| record.fingerprint() == fp)
            })
    }
}

/// The Delete that is being asked about.
#[derive(Default)]
pub(super) struct DeletionState {
    /// The Delete whose question is open (see [`ask_delete`]).
    pub(super) pending: Option<PendingDelete>,
    pub(super) request: u64,
}

pub(super) fn register(ui: &MainWindow) {
    // Delete's question answered: Proceed deletes (see `delete_videos`), Abort does nothing.
    {
        let weak = ui.as_weak();
        ui.global::<DeletionData>().on_proceed(move || {
            let Some(ui) = weak.upgrade() else { return };
            let pending = close_delete_question(&ui, &mut app().borrow_mut());
            if let Some(pending) = pending {
                delete_videos(&ui, pending);
            }
        });
    }

    {
        let weak = ui.as_weak();
        ui.global::<DeletionData>().on_abort(move || {
            let Some(ui) = weak.upgrade() else { return };
            let _ = close_delete_question(&ui, &mut app().borrow_mut());
        });
    }
}

pub(super) fn ask_delete(ui: &MainWindow, key: &str) {
    let rc = app();
    let mut st = rc.borrow_mut();
    let Some(folder) = st.catalog_folder.clone() else {
        return;
    };
    if catalogue_busy(ui, &st) || st.saving.close_when_saved {
        return;
    }
    let Some(plan) = deletion::plan(&st.catalog, key) else {
        return;
    };
    if plan.keys.is_empty()
        || plan
            .keys
            .iter()
            .chain(&plan.folders)
            .any(|k| !models::valid_library_key(k))
    {
        set_status(ui, "Invalid selection. Rescan before using Delete.");
        return;
    }
    let fingerprints = plan
        .keys
        .iter()
        .map(|k| (k.clone(), *st.catalog.entries[k].fingerprint()))
        .collect();
    st.deletion.request += 1;
    let request = st.deletion.request;
    let mut selection = PendingDelete {
        plan,
        note: String::new(),
        key: key.to_owned(),
        folder,
        generation: st.catalog_generation,
        root_id: st.catalog.root_identity.clone(),
        identities: HashMap::new(),
        fingerprints,
    };
    drop(st);
    set_status(ui, "Checking the selected files…");
    in_background(ui, Interactive, move || {
        let checked = (|| -> std::io::Result<()> {
            let folder = &selection.folder;
            // An interrupted first scan may not have recorded the root yet.
            // Bind confirmation to the drive checked before showing the question.
            if selection.root_id.is_empty() {
                selection.root_id = media_identity::root_id(folder).ok_or_else(|| {
                    std::io::Error::other("The library drive could not be verified.")
                })?;
            }
            media_identity::check_root(folder, &selection.root_id)?;
            for (k, fingerprint) in &selection.fingerprints {
                let path = library_path(folder, k);
                let id = media_identity::Identity::capture(folder, &path, false)?;
                if !id.matches_catalog(fingerprint) {
                    return Err(std::io::Error::other(
                        "The video has changed. Rescan before deleting it.",
                    ));
                }
                selection.identities.insert(path, id);
            }
            let mut folders = Vec::new();
            for k in &selection.plan.folders {
                let path = library_path(folder, k);
                let id = media_identity::Identity::capture(folder, &path, true)?;
                selection.identities.insert(path.clone(), id);
                folders.push(path);
            }
            let videos = selection.plan.keys.iter().map(|k| library_path(folder, k));
            let others = OtherFiles::count(&folders, videos, Instant::now() + COUNT_FOR);
            selection.note = selection
                .plan
                .note(RECYCLE_BIN, drive_without_bin(folder), others);
            Ok(())
        })();
        move |ui: &MainWindow| {
            let rc = app();
            let mut st = rc.borrow_mut();
            if request != st.deletion.request {
                return;
            }
            if !selection.still_current(&st) {
                set_status(
                    ui,
                    "Delete cancelled. The selection changed while KinoChest was checking it.",
                );
                return;
            }
            if let Err(e) = checked {
                set_status(
                    ui,
                    format!("Delete cancelled. Could not verify the selection: {e}"),
                );
                return;
            }
            let plan = &selection.plan;
            ui.global::<DeletionData>().set_question(DeleteQuestion {
                visible: true,
                question: plan.question.as_str().into(),
                title: plan.title.as_str().into(),
                detail: plan.detail.as_str().into(),
                note: selection.note.as_str().into(),
            });
            st.deletion.pending = Some(selection);
        }
    });
}

/// Closes Delete's question, and takes back what it asked about.
pub(super) fn close_delete_question(ui: &MainWindow, st: &mut AppState) -> Option<PendingDelete> {
    let deletion = ui.global::<DeletionData>();
    let mut question = deletion.get_question();
    question.visible = false;
    deletion.set_question(question);
    st.deletion.pending.take()
}

/// Proceed: moves what Delete asked about to the Recycle Bin, one item after another (never
/// deleting anything outright): each folder the question named that still holds no other video,
/// whole, and the files in no such folder (see [`DeletePlan::bin_targets`], which checks the folders on
/// disk first). Then it takes the videos that went out of the catalog, if the same library is
/// still open, and deletes their posters that no other video shows; one that stayed (the
/// Recycle Bin would not take it, or it was not there) stays catalogued, and the message says
/// why, as it says which folders went and which stayed. The view, the counts, and an open series
/// panel follow. A video deleted while a scan runs is taken out again once the scan's results
/// are merged, should the scan have found it first.
fn delete_videos(ui: &MainWindow, pending: PendingDelete) {
    if !pending.still_current(&app().borrow()) {
        set_status(
            ui,
            "The selection changed. Review it again before deleting.",
        );
        return;
    }
    let PendingDelete {
        plan,
        folder,
        root_id,
        generation,
        identities,
        fingerprints,
        ..
    } = pending;
    let (jobs, folders, ignore_samples, libraries) = {
        let rc = app();
        let st = rc.borrow();
        let same_library = st.catalog_generation == generation
            && st.catalog_folder.as_deref() == Some(folder.as_path());
        if !same_library {
            return;
        }
        // Videos a scan took out while the question was open are no longer there to delete.
        let jobs: Vec<(String, PathBuf)> = plan
            .keys
            .iter()
            .filter(|key| st.catalog.entries.contains_key(*key))
            .map(|key| (key.clone(), library_path(&folder, key)))
            .collect();
        let folders: Vec<(String, PathBuf)> = plan
            .folders
            .iter()
            .map(|key| (key.clone(), library_path(&folder, key)))
            .collect();
        let libraries: Vec<PathBuf> = st
            .config
            .libraries
            .iter()
            .map(|library| PathBuf::from(&library.path))
            .collect();
        (
            jobs,
            folders,
            // Previously catalogued videos hidden by the filter must never
            // disappear as a side effect of recycling another video's folder.
            st.config.ignore_samples_and_trailers
                && st.hidden_extras.is_empty()
                && st.missing_videos.is_empty(),
            libraries,
        )
    };
    if jobs.is_empty() {
        return;
    }
    set_status(
        ui,
        if plan.is_series {
            format!("Moving the episodes of {} to the {RECYCLE_BIN}…", plan.name)
        } else {
            format!("Moving {} to the {RECYCLE_BIN}…", plan.name)
        },
    );
    if !start_catalogue_task(ui, CatalogueTask::Recycle) {
        return;
    }
    let started = in_background(ui, Interactive, move || {
        let paths: Vec<PathBuf> = jobs.iter().map(|(_, path)| path.clone()).collect();
        let folder_paths: Vec<PathBuf> = folders.iter().map(|(_, path)| path.clone()).collect();
        let targets = plan.bin_targets(&folder, &folder_paths, &paths, ignore_samples, &libraries);
        // The folders that go whole, then the files that go on their own.
        let mut to_move: Vec<PathBuf> = folder_paths
            .iter()
            .zip(&targets.folders)
            .filter(|(_, decision)| **decision == FolderDecision::Whole)
            .map(|(path, _)| path.clone())
            .collect();
        to_move.extend(targets.loose.iter().cloned());
        let moved = move_to_recycle_bin(&folder, &root_id, &to_move, &identities);
        // Each video went as its folder did, or on its own.
        let outcomes: Vec<(PathBuf, FileOutcome)> = paths
            .iter()
            .map(|path| {
                let outcome = moved
                    .iter()
                    .find(|(target, _)| path.starts_with(target))
                    .map_or(FileOutcome::Missing, |(_, outcome)| outcome.clone());
                (path.clone(), outcome)
            })
            .collect();
        let folder_outcomes: Vec<(String, FolderOutcome)> = folders
            .iter()
            .zip(&targets.folders)
            .map(|((key, path), decision)| {
                let outcome = match decision {
                    FolderDecision::Kept(because) => FolderOutcome::Kept(*because),
                    FolderDecision::Whole
                        if moved.contains(&(path.clone(), FileOutcome::Moved)) =>
                    {
                        FolderOutcome::Moved
                    }
                    FolderDecision::Whole => FolderOutcome::NotMoved,
                };
                (key.clone(), outcome)
            })
            .collect();
        move |ui: &MainWindow| {
            let rc = app();
            let mut st = rc.borrow_mut();
            finish_catalogue_task(ui, &mut st);
            let same_library = st.catalog_generation == generation
                && st.catalog_folder.as_deref() == Some(folder.as_path())
                && (st.catalog.root_identity.is_empty() || st.catalog.root_identity == root_id);
            if same_library {
                // The poster of each video taken out, a movie's or a show's (empty for one
                // without).
                let mut posters = Vec::new();
                for ((key, _), (_, outcome)) in jobs.iter().zip(&outcomes) {
                    if *outcome != FileOutcome::Moved {
                        continue;
                    }
                    // The extras filter may have changed while the system
                    // was moving the approved file to the Recycle Bin.
                    let current = st
                        .catalog
                        .entries
                        .get(key)
                        .or_else(|| st.hidden_extras.get(key))
                        .or_else(|| st.missing_videos.get(key));
                    if current.map(|r| r.fingerprint()) != fingerprints.get(key) {
                        continue;
                    }
                    let removed = st
                        .catalog
                        .entries
                        .remove(key)
                        .or_else(|| st.hidden_extras.remove(key))
                        .or_else(|| st.missing_videos.remove(key));
                    if let Some(record) = removed {
                        let state = &mut *st;
                        state.missing_extras.remove(key);
                        forget_recycled_video(
                            key,
                            &mut state.pending_plays,
                            &mut state.browse.last_surprise,
                        );
                        if let Some(scan) = state.scan.active.as_mut() {
                            scan.deleted.insert(key.clone());
                        }
                        posters.push((record.poster_kind(), record.poster_url().to_string()));
                    }
                }
                if outcomes
                    .iter()
                    .any(|(_, outcome)| *outcome == FileOutcome::Missing)
                {
                    check_library_files(ui, &mut st);
                }
                if !posters.is_empty() {
                    invalidate_catalog_menus(ui);
                    refresh_series_links(&mut st);
                    queue_catalog_save(ui, &mut st);
                    remember_removed_posters(&mut st, &folder, posters);
                    refresh(ui, &mut st);
                }
            }
            set_status(
                ui,
                deletion::outcome_message(&plan, &outcomes, &folder_outcomes, RECYCLE_BIN),
            );
            let deferred = st.settings.deferred.take();
            drop(st);
            if let Some((config, notice, announce)) = deferred {
                use_settings(ui, config, notice, announce);
            }
        }
    });
    if !started {
        finish_catalogue_task(ui, &mut app().borrow_mut());
    }
}
