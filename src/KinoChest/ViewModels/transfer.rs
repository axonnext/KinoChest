//! Export and import of the open library's catalogue. One such task, or a move to the Recycle Bin,
//! runs at a time.
use super::{
    AppState, DeletionData, LibraryData, MainWindow, app, begin_dialog,
    details::refresh_after_matches,
    end_dialog, in_background,
    metadata::stop_enrichment,
    saving::{pending_user_edit, save_record_edits},
    scan::schedule_pending_rescan,
    selection::ViewSelection,
    set_status,
    visibility::{check_library_files, refresh_series_links},
};
use crate::Core::{
    background::Kind::Interactive, catalogue::records::SaveRecords, exchange, imdb_data,
    merge::RecordEdits, models::AxonDirectoryCatalog, visibility::import_needs_path_check,
};
use rfd::AsyncFileDialog;
use slint::ComponentHandle;

/// A recycle completion must be reconciled before an import can change
/// generations. A staged export must finish publishing before the app exits.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum CatalogueTask {
    Import,
    Export,
    Recycle,
}

pub(super) fn register(ui: &MainWindow) {
    let weak = ui.as_weak();
    let library = ui.global::<LibraryData>();
    library.on_export_catalogue(move || {
        if let Some(ui) = weak.upgrade() {
            transfer_catalogue(&ui, false);
        }
    });
    let weak = ui.as_weak();
    library.on_import_catalogue(move || {
        if let Some(ui) = weak.upgrade() {
            transfer_catalogue(&ui, true);
        }
    });
}

pub(super) fn catalogue_busy(ui: &MainWindow, st: &AppState) -> bool {
    let Some(task) = st.catalogue_task else {
        return false;
    };
    set_status(
        ui,
        match task {
            CatalogueTask::Import => "Please wait for the catalogue import to finish.",
            CatalogueTask::Export => "Please wait for the catalogue export to finish.",
            CatalogueTask::Recycle => {
                "Please wait for the files to finish moving to the Recycle Bin."
            }
        },
    );
    true
}

pub(super) fn start_catalogue_task(ui: &MainWindow, task: CatalogueTask) -> bool {
    let rc = app();
    let mut st = rc.borrow_mut();
    if catalogue_busy(ui, &st) || st.saving.close_when_saved {
        return false;
    }
    if task == CatalogueTask::Recycle && st.loading.pending.is_some() {
        set_status(
            ui,
            "A library is opening. Wait for it to finish and review the selection again.",
        );
        return false;
    }
    // Invalidate any delete confirmation still being prepared on a worker.
    st.deletion.request += 1;
    st.catalogue_task = Some(task);
    ui.global::<LibraryData>().set_catalogue_busy(true);
    ui.global::<DeletionData>()
        .set_recycling(task == CatalogueTask::Recycle);
    true
}

pub(super) fn finish_catalogue_task(ui: &MainWindow, st: &mut AppState) {
    st.catalogue_task = None;
    ui.global::<LibraryData>().set_catalogue_busy(false);
    ui.global::<DeletionData>().set_recycling(false);
    schedule_pending_rescan(ui, st);
}

pub(super) fn can_transfer(st: &AppState, generation: u64, importing: bool) -> bool {
    !st.saving.close_when_saved && library_ready(st, generation, importing)
}

// Completion of an already approved edit is allowed while closing. Starting
// a new operation still goes through can_transfer.
pub(super) fn library_ready(st: &AppState, generation: u64, importing: bool) -> bool {
    same_open_library(st, generation)
        && st.catalogue_task.is_none()
        && (!importing || !pending_user_edit(st))
}

pub(super) fn same_open_library(st: &AppState, generation: u64) -> bool {
    st.catalog_generation == generation
        && st.catalog_folder.is_some()
        && st.loading.pending.is_none()
        && st.scan.active.is_none()
        && st.deletion.pending.is_none()
        && st.scan.drive_review.is_none()
}

/// A background import may take long enough for another edit, scan or
/// library switch to finish. Never overwrite the user's more recent work.
fn same_records(st: &AppState, previous: &AxonDirectoryCatalog) -> bool {
    SaveRecords::of(st).unchanged(previous)
}

fn transfer_catalogue(ui: &MainWindow, importing: bool) {
    let generation = app().borrow().catalog_generation;
    if !can_transfer(&app().borrow(), generation, importing) {
        set_status(
            ui,
            "The library is busy. Please try again when it finishes.",
        );
        return;
    }
    if !begin_dialog(ui) {
        return;
    }
    let data = app().borrow().settings.path.with_file_name("data");
    let dialog = AsyncFileDialog::new()
        .set_directory(data)
        .set_title(if importing {
            "Import Catalogue"
        } else {
            "Export Catalogue"
        })
        .add_filter("AXON Next catalogue", &["axn2"])
        .set_parent(&ui.window().window_handle());
    let weak = ui.as_weak();
    let started = slint::spawn_local(async move {
        let picked = if importing {
            dialog.pick_file().await
        } else {
            dialog.set_file_name("media_catalog.axn2").save_file().await
        };
        end_dialog();
        let (Some(ui), Some(handle)) = (weak.upgrade(), picked) else {
            return;
        };
        let previous = {
            let rc = app();
            let st = rc.borrow();
            if !can_transfer(&st, generation, importing) {
                set_status(&ui, "The library changed or is busy. Please try again.");
                return;
            }
            SaveRecords::of(&st).snapshot()
        };
        let task = if importing {
            CatalogueTask::Import
        } else {
            CatalogueTask::Export
        };
        if !start_catalogue_task(&ui, task) {
            return;
        }
        let path = handle.path().to_path_buf();
        set_status(
            &ui,
            if importing {
                "Reading catalogue…"
            } else {
                "Exporting catalogue…"
            },
        );
        let started = in_background(&ui, Interactive, move || {
            let result = if importing {
                exchange::import(&path, &previous).map(Some)
            } else {
                exchange::export(&path, &previous).map(|_| None)
            };
            move |ui: &MainWindow| {
                let rc = app();
                let mut st = rc.borrow_mut();
                finish_catalogue_task(ui, &mut st);
                match result {
                    Err(err) => set_status(ui, err),
                    Ok(None) => {
                        set_status(ui, format!("Catalogue exported to {}.", path.display()))
                    }
                    Ok(Some(transfer)) => {
                        if !can_transfer(&st, generation, true) || !same_records(&st, &previous) {
                            set_status(
                                ui,
                                "The library changed during import. Nothing was applied.",
                            );
                            return;
                        }
                        let recheck = import_needs_path_check(
                            &transfer.matched,
                            &st.missing_videos,
                            &st.missing_extras,
                        );
                        let matched = transfer.matched.len();
                        let selection = ViewSelection::open(ui, &st);
                        let mut edits = RecordEdits::default();
                        let state = &mut *st;
                        for (key, record) in transfer.matched {
                            let live = state
                                .catalog
                                .entries
                                .get_mut(&key)
                                .or_else(|| state.hidden_extras.get_mut(&key))
                                .or_else(|| state.missing_videos.get_mut(&key));
                            // Every key came from the verified snapshot above.
                            if let Some(row) = live
                                && *row != record
                            {
                                edits.note(&key, row, &record);
                                *row = record;
                            }
                        }
                        if !edits.keys.is_empty() {
                            stop_enrichment(ui, &mut st);
                            if let Some(posters) = &st.posters.service {
                                posters.forget_queued();
                            }
                            st.posters.alias.clear();
                            st.catalog_generation += 1;
                            st.imdb.notes = imdb_data::RatingNotes::default();
                            // Keep the original watch and its pending batch of removed paths.
                            refresh_series_links(&mut st);
                            save_record_edits(ui, &mut st, &mut edits, false);
                            refresh_after_matches(ui, &mut st, selection);
                        }
                        if recheck {
                            check_library_files(ui, &mut st);
                        }
                        set_status(
                            ui,
                            format!(
                                "Catalogue import — {matched} matched, {} updated, {} skipped.",
                                edits.keys.len(),
                                transfer.skipped
                            ),
                        );
                    }
                }
            }
        });
        if !started {
            finish_catalogue_task(&ui, &mut app().borrow_mut());
        }
    });
    if let Err(err) = started {
        end_dialog();
        set_status(ui, format!("Could not show the file picker: {err}"));
    }
}
