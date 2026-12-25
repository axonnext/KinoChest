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

enum TransferResult {
    Import(exchange::Imported),
    Export(exchange::ExportReport),
}

fn export_summary(report: exchange::ExportReport, path: &std::path::Path) -> String {
    let counts = transfer_summary(report.counts);
    if report.unverified == 0 {
        return format!("Exported {counts} to {}.", path.display());
    }
    let label = if report.unverified == 1 {
        "video"
    } else {
        "videos"
    };
    format!(
        "Missing timestamps for {} {label} ({} watched). Import will skip them. Rescan and export again. Exported {counts} to {}.",
        report.unverified,
        report.unverified_watched,
        path.display()
    )
}

#[test]
fn export_warns_about_missing_timestamps_before_a_long_path() {
    use exchange::{ExportReport, TransferCounts};
    let path = std::path::Path::new("Movies/backup");
    let mut report = ExportReport {
        counts: TransferCounts {
            movies: 1,
            episodes: 2,
            watched: 2,
        },
        unverified: 1,
        unverified_watched: 1,
    };
    let warning = export_summary(report, path);
    assert!(warning.starts_with("Missing timestamps for 1 video (1 watched)."));
    assert!(warning.ends_with("Exported 1 movie, 2 TV episodes (2 watched) to Movies/backup."));
    report = ExportReport {
        counts: TransferCounts {
            movies: 1,
            episodes: 0,
            watched: 1,
        },
        ..Default::default()
    };
    assert_eq!(
        export_summary(report, path),
        "Exported 1 movie (1 watched) to Movies/backup."
    );
}

fn transfer_summary(counts: exchange::TransferCounts) -> String {
    let media = super::imdb_search::media_counts(counts.movies, counts.episodes).join(", ");
    format!("{media} ({} watched)", counts.watched)
}

#[test]
fn transfer_summary_distinguishes_movies_episodes_and_watched_marks() {
    use exchange::TransferCounts;
    let label = |movies, episodes, watched| {
        transfer_summary(TransferCounts {
            movies,
            episodes,
            watched,
        })
    };
    assert_eq!(label(1, 0, 1), "1 movie (1 watched)");
    assert_eq!(label(0, 1, 0), "1 TV episode (0 watched)");
    assert_eq!(label(2, 4, 3), "2 movies, 4 TV episodes (3 watched)");
}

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

/// Whether what was read for `previous` still belongs to the library as it is.
fn import_fits(st: &AppState, generation: u64, previous: &AxonDirectoryCatalog) -> bool {
    !st.saving.close_when_saved
        && same_open_library(st, generation)
        && !pending_user_edit(st)
        && same_records(st, previous)
}

/// A backup that takes watched marks away: it is applied only after a question.
struct ReviewedImport {
    generation: u64,
    path: std::path::PathBuf,
    previous: AxonDirectoryCatalog,
    transfer: exchange::Imported,
}

/// Asks the question. The import counts as running until it is answered: a waiting rescan would
/// change the library under it, and the answer would no longer count.
fn review_import(ui: &MainWindow, import: ReviewedImport) {
    {
        let rc = app();
        let mut st = rc.borrow_mut();
        if !import_fits(&st, import.generation, &import.previous) {
            finish_catalogue_task(ui, &mut st);
            set_status(
                ui,
                "The library changed during import. Nothing was applied.",
            );
            return;
        }
        if st.dialog_open {
            // One native window at a time.
            let weak = ui.as_weak();
            st.after_dialog = Some(Box::new(move || {
                if let Some(ui) = weak.upgrade() {
                    review_import(&ui, import);
                }
            }));
            set_status(
                ui,
                "This backup will change your watched history. KinoChest asks about it when the other window is closed.",
            );
            return;
        }
        st.dialog_open = true;
    }
    let transfer = &import.transfer;
    let message = format!(
        "This backup will change your watched history.\n\nWatched marks to clear — {}\nWatched marks to add — {}\n\n{}\n\nChoose OK to import these changes or Cancel to leave the library as it is.",
        transfer.cleared,
        transfer.added,
        exchange::import_skips(
            transfer.skipped,
            transfer.absent,
            transfer.conflicts,
            transfer.skipped_watched
        )
    );
    let dialog = rfd::AsyncMessageDialog::new()
        .set_parent(&ui.window().window_handle())
        .set_title("Import Catalogue")
        .set_level(rfd::MessageLevel::Warning)
        .set_buttons(rfd::MessageButtons::OkCancel)
        .set_description(message);
    let weak = ui.as_weak();
    if slint::spawn_local(async move {
        let answer = dialog.show().await;
        end_dialog();
        if let Some(ui) = weak.upgrade() {
            import_answered(&ui, import, answer == rfd::MessageDialogResult::Ok);
        }
    })
    .is_err()
    {
        end_dialog();
        finish_catalogue_task(ui, &mut app().borrow_mut());
        set_status(ui, "Could not open the confirmation. Nothing was imported.");
    }
}

fn import_answered(ui: &MainWindow, import: ReviewedImport, accepted: bool) {
    {
        let rc = app();
        let mut st = rc.borrow_mut();
        finish_catalogue_task(ui, &mut st);
        if !accepted {
            set_status(ui, "Import cancelled. Nothing was applied.");
            return;
        }
        if !import_fits(&st, import.generation, &import.previous) {
            set_status(
                ui,
                "The library changed during confirmation. Nothing was applied.",
            );
            return;
        }
    }
    let ReviewedImport {
        generation,
        path,
        previous,
        transfer,
    } = import;
    run_transfer(ui, generation, path, previous, true, Some(transfer));
}

fn run_transfer(
    ui: &MainWindow,
    generation: u64,
    path: std::path::PathBuf,
    previous: AxonDirectoryCatalog,
    importing: bool,
    approved: Option<exchange::Imported>,
) {
    let confirmed = approved.is_some();
    let task = if importing {
        CatalogueTask::Import
    } else {
        CatalogueTask::Export
    };
    if !start_catalogue_task(ui, task) {
        return;
    }
    set_status(
        ui,
        if importing {
            "Reading catalogue…"
        } else {
            "Exporting catalogue…"
        },
    );
    let started = in_background(ui, Interactive, move || {
        let result = if let Some(approved) = approved {
            exchange::recheck_import(&path, &previous, approved).map(TransferResult::Import)
        } else if importing {
            exchange::import(&path, &previous).map(TransferResult::Import)
        } else {
            exchange::export(&path, &previous).map(TransferResult::Export)
        };
        move |ui: &MainWindow| {
            let result = match result {
                Ok(TransferResult::Import(transfer)) if !confirmed && transfer.cleared > 0 => {
                    let import = ReviewedImport {
                        generation,
                        path,
                        previous,
                        transfer,
                    };
                    review_import(ui, import);
                    return;
                }
                other => other,
            };
            let rc = app();
            let mut st = rc.borrow_mut();
            finish_catalogue_task(ui, &mut st);
            match result {
                Err(err) => set_status(ui, err),
                Ok(TransferResult::Export(report)) => set_status(ui, export_summary(report, &path)),
                Ok(TransferResult::Import(transfer)) => {
                    if !import_fits(&st, generation, &previous) {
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
                    let matched = transfer.direct_matches;
                    let related = transfer.matched.len() - matched;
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
                    let mut status = format!(
                        "Matched {} · {} updated, {}",
                        transfer_summary(transfer.counts),
                        edits.keys.len().saturating_sub(related),
                        exchange::import_skips(
                            transfer.skipped,
                            transfer.absent,
                            transfer.conflicts,
                            transfer.skipped_watched,
                        )
                    );
                    if transfer.added != 0 || transfer.cleared != 0 {
                        status.push_str(&format!(
                            " Watched marks · {} added, {} cleared.",
                            transfer.added, transfer.cleared
                        ));
                    }
                    if related == 1 {
                        status.push_str(" The series genre also applied to one other episode.");
                    } else if related > 1 {
                        status.push_str(&format!(
                            " Series genres also applied to {related} other episodes."
                        ));
                    }
                    set_status(ui, status);
                }
            }
        }
    });
    if !started {
        finish_catalogue_task(ui, &mut app().borrow_mut());
    }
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
        run_transfer(
            &ui,
            generation,
            handle.path().to_path_buf(),
            previous,
            importing,
            None,
        );
    });
    if let Err(err) = started {
        end_dialog();
        set_status(ui, format!("Could not show the file picker: {err}"));
    }
}

#[cfg(test)]
mod tests {
    use super::{super::session::Session, *};

    /// A backup for the open library that clears one watched mark, as it comes back from reading.
    fn read_backup(ui: &MainWindow) -> ReviewedImport {
        assert!(start_catalogue_task(ui, CatalogueTask::Import));
        let rc = app();
        let st = rc.borrow();
        ReviewedImport {
            generation: st.catalog_generation,
            path: "backup.axn2".into(),
            previous: SaveRecords::of(&st).snapshot(),
            transfer: exchange::Imported {
                counts: exchange::TransferCounts::default(),
                matched: Default::default(),
                direct_matches: 0,
                skipped: 0,
                skipped_watched: 0,
                absent: 0,
                conflicts: 0,
                added: 0,
                cleared: 1,
            },
        }
    }

    /// Whether a rescan that has been waiting gets to run now.
    fn waiting_rescan_starts() -> bool {
        slint::platform::update_timers_and_animations();
        app().borrow().scan.active.is_some()
    }

    #[test]
    fn a_question_about_an_import_waits_for_an_open_window() {
        let session = Session::start("import-window");
        let ui = &session.ui;
        let import = read_backup(ui);
        {
            // Add Library was chosen while the backup was read, and a video was deleted.
            let rc = app();
            let mut st = rc.borrow_mut();
            st.dialog_open = true;
            st.scan.again = true;
        }
        review_import(ui, import);
        assert!(
            ui.get_status_text()
                .contains("KinoChest asks about it when")
        );
        assert!(app().borrow().after_dialog.is_some());
        assert!(app().borrow().catalogue_task == Some(CatalogueTask::Import));
        assert!(!waiting_rescan_starts());

        // The other window opened another library, so there is nothing left to ask.
        app().borrow_mut().catalog_generation += 1;
        end_dialog();
        slint::platform::update_timers_and_animations();
        assert_eq!(
            ui.get_status_text(),
            "The library changed during import. Nothing was applied."
        );
        assert!(app().borrow().after_dialog.is_none());
        assert!(app().borrow().catalogue_task.is_none());
        assert!(waiting_rescan_starts());
    }

    #[test]
    fn a_waiting_rescan_starts_only_after_the_answer_and_the_import() {
        let session = Session::start("import-answer");
        let ui = &session.ui;
        for accepted in [true, false] {
            let import = read_backup(ui);
            app().borrow_mut().scan.again = true;
            schedule_pending_rescan(ui, &app().borrow());
            assert!(!waiting_rescan_starts());
            import_answered(ui, import, accepted);
            if accepted {
                assert_eq!(ui.get_status_text(), "Reading catalogue…");
                assert!(!waiting_rescan_starts());
                finish_catalogue_task(ui, &mut app().borrow_mut());
            } else {
                assert_eq!(
                    ui.get_status_text(),
                    "Import cancelled. Nothing was applied."
                );
            }
            assert!(waiting_rescan_starts());
            app().borrow_mut().scan.active = None;
        }
    }
}
