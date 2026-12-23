//! Add Library: the Scan popup looks through a chosen folder before anything is added, then follows
//! the library's opening and first scan. What each stage says is in `scan::popup`.
use super::{
    AppState, LibraryData, MainWindow, ScanData, ScanDetail, app, begin_dialog, end_dialog,
    library::{OpenedBy, request_open_library},
    scan::popup,
    set_status,
};
use crate::Core::{
    axon_store::catalog_folder_key,
    models::folder_display,
    resources,
    scanner::{LibrarySurvey, survey_library},
};
use rfd::AsyncFileDialog;
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

/// The Scan popup's stages (`ScanData.stage`): looking through the chosen folder, ready
/// to add it with Scan, following its opening and scan, and showing how that ended.
const POPUP_LOOKING: i32 = 0;
const POPUP_READY: i32 = 1;
const POPUP_SCANNING: i32 = 2;
const POPUP_DONE: i32 = 3;

/// A folder chosen with Add Library, from then until the popup's Scan opens it as a library (or
/// the popup is closed): it is looked through first, to show what it holds.
pub(super) struct Adding {
    id: u64,
    folder: PathBuf,
    /// File counts depend on this filter. Service names and sidebar status do not.
    ignore_samples: bool,
    survey: Option<LibrarySurvey>,
    /// Stops the look through the folder.
    cancel: Arc<AtomicBool>,
}

/// The folder chosen with Add Library, until it becomes a library.
#[derive(Default)]
pub(super) struct AddingState {
    /// The folder the Scan popup is looking through or showing, before its Scan.
    current: Option<Adding>,
    next_id: u64,
}

pub(super) fn register(ui: &MainWindow) {
    {
        let weak = ui.as_weak();
        ui.global::<LibraryData>().on_add(move || {
            let Some(ui) = weak.upgrade() else { return };
            choose_folder(&ui);
        });
    }

    {
        let weak = ui.as_weak();
        ui.global::<ScanData>().on_start(move || {
            let Some(ui) = weak.upgrade() else { return };
            start(&ui);
        });
    }

    // The Scan popup's Cancel (before Scan: nothing is added), Hide (while the library is
    // opened or scanned, which goes on, showing in the progress bar under the toolbar and ending
    // with a message), or Close.
    {
        let weak = ui.as_weak();
        ui.global::<ScanData>().on_close(move || {
            let Some(ui) = weak.upgrade() else { return };
            if let Some(adding) = app().borrow_mut().adding.current.take() {
                adding.cancel.store(true, Ordering::Relaxed);
            }
            ui.global::<ScanData>().set_shown(false);
        });
    }
}

/// The Scan popup's Scan: the folder it shows becomes a library, opened and scanned with the popup
/// following.
fn start(ui: &MainWindow) {
    let Some(adding) = app()
        .borrow_mut()
        .adding
        .current
        .take_if(|a| a.survey.is_some())
    else {
        return;
    };
    let scan = ui.global::<ScanData>();
    scan.set_following(false);
    scan.set_popup_progress(0.0);
    scan.set_doing("Opening the library…".into());
    set_popup_details(ui, popup::scan_progress_details(0, 0, 0, Duration::ZERO));
    scan.set_text(SharedString::default());
    if let Some(active) = app().borrow_mut().scan.active.as_mut() {
        active.in_popup = false;
    }
    scan.set_stage(POPUP_SCANNING);
    request_open_library(ui, adding.folder, true, OpenedBy::Adding);
}

/// Adds a library folder via the system folder picker. The picker is asynchronous: the window keeps
/// drawing, scanning and saving while it is open.
fn choose_folder(ui: &MainWindow) {
    if !begin_dialog(ui) {
        return;
    }
    let dialog = AsyncFileDialog::new()
        .set_title("Add Library")
        .set_parent(&ui.window().window_handle());
    let weak = ui.as_weak();
    let started = slint::spawn_local(async move {
        let picked = dialog.pick_folder().await;
        end_dialog();
        if let (Some(ui), Some(handle)) = (weak.upgrade(), picked) {
            begin_adding(&ui, handle.path().to_path_buf());
        }
    });
    if let Err(err) = started {
        end_dialog();
        set_status(ui, format!("Could not show the folder picker: {err}"));
    }
}

/// Fills the Scan popup's lines.
pub(super) fn set_popup_details(ui: &MainWindow, details: Vec<popup::Detail>) {
    let rows: Vec<ScanDetail> = details
        .into_iter()
        .map(|detail| ScanDetail {
            label: detail.label.into(),
            value: detail.value.into(),
            item: detail.item,
        })
        .collect();
    ui.global::<ScanData>()
        .set_details(ModelRc::new(VecModel::from(rows)));
}

/// The Scan popup is open and following the library being added (after its Scan).
pub(super) fn popup_follows(ui: &MainWindow) -> bool {
    let scan = ui.global::<ScanData>();
    scan.get_shown() && scan.get_stage() == POPUP_SCANNING
}

/// Shows what a library's opening or scan is doing (the file being checked, say) in the Scan
/// popup's line under its progress bar, when it is about the library being added and the popup
/// follows it; otherwise the progress bar under the toolbar is all that shows it.
pub(super) fn report_progress(ui: &MainWindow, in_popup: bool, text: impl AsRef<str>) {
    if in_popup && popup_follows(ui) {
        ui.global::<ScanData>().set_doing(text.as_ref().into());
    }
}

/// Shows something to know about a library's opening or scan (it is slow, say): under the Scan
/// popup's lines when it follows the library being added, else as a message.
pub(crate) fn report(ui: &MainWindow, in_popup: bool, text: impl AsRef<str>) {
    if in_popup && popup_follows(ui) {
        ui.global::<ScanData>().set_text(text.as_ref().into());
    } else {
        set_status(ui, text);
    }
}

/// Shows how adding a library ended in the Scan popup, which keeps it until it is closed:
/// `outcome` under the progress bar ("Done."), `details` (what the scan found; none when the
/// library could not be opened or scanned), and `text` under them. Without the popup following
/// it, `text` is shown as a message.
pub(super) fn report_end(
    ui: &MainWindow,
    in_popup: bool,
    outcome: &str,
    details: Vec<popup::Detail>,
    text: impl AsRef<str>,
) {
    let scan = ui.global::<ScanData>();
    if in_popup && popup_follows(ui) {
        scan.set_following(false);
        scan.set_doing(outcome.into());
        set_popup_details(ui, details);
        scan.set_text(text.as_ref().into());
        scan.set_stage(POPUP_DONE);
    } else {
        set_status(ui, text);
    }
}

/// What the Scan popup says under its progress bar when a library could not be opened or
/// scanned (why is said under its lines).
pub(super) const COULD_NOT_SCAN: &str = "Could not scan this folder.";

/// Opens the Scan popup for a folder chosen with Add Library and looks through it on its own
/// thread (see [`survey_library`]), to show what adding it would bring in; nothing is added
/// until Scan.
fn begin_adding(ui: &MainWindow, folder: PathBuf) {
    if folder.to_str().is_none() || !folder.is_absolute() {
        set_status(
            ui,
            "Choose an absolute library path that can be saved as UTF-8.",
        );
        return;
    }
    let scan = ui.global::<ScanData>();
    scan.set_folder(folder_display(&folder).into());
    start_survey(ui, &mut app().borrow_mut(), folder);
    scan.set_shown(true);
}

/// A filter change can restart the survey inside the same popup. Its new ID
/// keeps late progress and completion callbacks from replacing the new preview.
fn start_survey(ui: &MainWindow, st: &mut AppState, folder: PathBuf) {
    if let Some(previous) = st.adding.current.take() {
        previous.cancel.store(true, Ordering::Relaxed);
    }
    st.adding.next_id += 1;
    let id = st.adding.next_id;
    let cancel = Arc::new(AtomicBool::new(false));
    let ignore_samples = st.config.ignore_samples_and_trailers;
    st.adding.current = Some(Adding {
        id,
        folder: folder.clone(),
        ignore_samples,
        survey: None,
        cancel: cancel.clone(),
    });

    let scan = ui.global::<ScanData>();
    scan.set_doing("Looking through the folder…".into());
    scan.set_following(false);
    scan.set_popup_progress(0.0);
    set_popup_details(ui, popup::scan_progress_details(0, 0, 0, Duration::ZERO));
    scan.set_text(SharedString::default());
    if st.scan.active.is_none() {
        scan.set_progress(0.0);
    }
    scan.set_stage(POPUP_LOOKING);

    let weak = ui.as_weak();
    let started = Instant::now();
    let worker = thread::Builder::new()
        .name("library-survey".into())
        .spawn(move || {
            let _activity = resources::activity();
            let progress_ui = weak.clone();
            let survey = survey_library(&folder, ignore_samples, &cancel, |found| {
                let handle = progress_ui.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = handle.upgrade() {
                        show_survey_progress(&ui, id, found, started.elapsed());
                    }
                });
            });
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = weak.upgrade() {
                    finish_survey(&ui, id, survey);
                }
            });
        });
    if let Err(error) = worker {
        st.adding.current = None;
        scan.set_doing(COULD_NOT_SCAN.into());
        set_popup_details(ui, Vec::new());
        scan.set_text(
            format!("Could not start the folder preview. Nothing was added. {error}").into(),
        );
        scan.set_stage(POPUP_DONE);
    }
}

/// Shows how many video files the look through a chosen folder has found so far.
fn show_survey_progress(ui: &MainWindow, id: u64, found: usize, time: Duration) {
    let current = app()
        .borrow()
        .adding
        .current
        .as_ref()
        .is_some_and(|a| a.id == id);
    let scan = ui.global::<ScanData>();
    if current && scan.get_shown() && scan.get_stage() == POPUP_LOOKING {
        set_popup_details(ui, popup::scan_progress_details(found, 0, 0, time));
    }
}

/// Shows what a chosen folder holds, with Scan to add it, or that it cannot be added.
fn finish_survey(ui: &MainWindow, id: u64, survey: LibrarySurvey) {
    let rc = app();
    let mut st = rc.borrow_mut();
    let Some(adding) = st.adding.current.as_mut().filter(|a| a.id == id) else {
        // The popup was closed, or another folder was chosen.
        return;
    };
    if survey.cancelled {
        return;
    }
    let scan = ui.global::<ScanData>();
    if survey.folder_missing {
        let folder = adding.folder.clone();
        st.adding.current = None;
        drop(st);
        scan.set_doing(COULD_NOT_SCAN.into());
        set_popup_details(ui, Vec::new());
        scan.set_text(
            format!(
                "The folder was not found, or cannot be read: {}. Nothing was added.",
                folder.display()
            )
            .into(),
        );
        scan.set_stage(POPUP_DONE);
        return;
    }
    adding.survey = Some(survey);
    sync_add_preview(ui, &mut st);
}

/// Settings can be opened over Add Library. Refresh the provider information
/// from the completed survey and walk the folder again only if its filter changed.
pub(super) fn sync_add_preview(ui: &MainWindow, st: &mut AppState) {
    let Some(adding) = st.adding.current.as_ref() else {
        return;
    };
    if adding.ignore_samples != st.config.ignore_samples_and_trailers {
        let folder = adding.folder.clone();
        start_survey(ui, st, folder);
        return;
    }
    let Some(survey) = adding.survey.as_ref() else {
        return;
    };
    let key = catalog_folder_key(&adding.folder);
    let in_sidebar = st
        .config
        .libraries
        .iter()
        .any(|lib| catalog_folder_key(Path::new(&lib.path)) == key);
    let services = popup::Services::of(&st.config);
    let (details, note) = popup::survey_details(survey, in_sidebar, services);
    let scan = ui.global::<ScanData>();
    scan.set_doing("Ready to scan.".into());
    set_popup_details(ui, details);
    scan.set_text(note.into());
    scan.set_stage(POPUP_READY);
}
