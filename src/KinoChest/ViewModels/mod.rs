//! Slint owns the view. Everything here runs on the UI thread, holds the state behind one screen
//! or one kind of action, and hands anything that can block to Core's workers.
use self::{
    add_library::AddingState,
    browse::{BrowseState, sync_browse_and_stats, sync_catalog},
    covers::{
        PosterState, ShelfState, handle_poster_outcome, poster_pixels, save_poster_urls,
        screen_pixels,
    },
    deletion::DeletionState,
    details::{InfoState, sync_details},
    imdb_search::ImdbState,
    library::{LoadingState, OpenedBy, request_open_library, sync_libraries},
    match_review::ReviewState,
    metadata::MetadataState,
    rematch::RematchState,
    saving::{SavingState, handle_disk_outcome},
    scan::ScanState,
    selection::ViewSelection,
    series::{SeriesState, sync_series_panel},
    settings::{SettingsState, queue_config_save, start_settings_checks},
    transfer::CatalogueTask,
    visibility::FileCheck,
};
use crate::Core::{
    APP_VERSION,
    axon_store::{ConfigLoad, load_app_config},
    background,
    catalogue::Catalogue,
    disk_worker::DiskWorker,
    imdb_data,
    models::{self, AppConfig, AxonCatalogRecord, AxonDirectoryCatalog},
    parser,
    playback::PendingPlays,
    posters::{PosterKeys, PosterLookup, PosterService, posters_dir},
    regions, unix_now,
};
use crate::MainWindow::{
    bindings::*, open_splash, prompts, run_event_loop, show_native_menu_bar, watch_focus,
};
use slint::{ComponentHandle, ModelRc, SharedString};
use std::{
    cell::{OnceCell, RefCell},
    collections::BTreeMap,
    path::{Path, PathBuf},
    rc::Rc,
    sync::{Arc, Mutex},
    time::Duration,
};

mod about;
mod add_library;
mod browse;
mod covers;
mod deletion;
mod details;
mod imdb_search;
mod library;
mod match_review;
mod menus;
mod metadata;
mod paging;
mod playback;
mod rematch;
mod saving;
mod scan;
mod selection;
mod series;
mod settings;
mod shelf_choice;
mod technical;
mod tooltips;
mod transfer;
mod visibility;
mod watched;

#[cfg(test)]
mod agreement;
#[cfg(test)]
mod interaction;
#[cfg(test)]
mod session;

/// What the view models share: the settings in use, the open library and the disk worker. Each
/// screen keeps the rest of what it needs in a state of its own.
struct AppState {
    /// The settings in use.
    config: AppConfig,
    /// Every catalog and settings read and write, in one lane per library and one for the
    /// settings (a stuck drive holds up only the library on it). `None` only after shutdown.
    disk: Option<DiskWorker>,
    /// The catalogue folder shared by this profile's libraries: one document per library.
    catalog_path: PathBuf,
    /// The folder whose catalog is in `catalog` (`None` = no library open). Every catalog save
    /// is saved as this folder's, so an edit can never land in another library's catalog.
    catalog_folder: Option<PathBuf>,
    catalog: AxonDirectoryCatalog,
    /// The catalogue holds the open library (read at open, or written since).
    catalog_on_disk: bool,
    /// Bumped whenever a different catalog is loaded or the library is closed. Background work
    /// started under an older value is discarded when it returns.
    catalog_generation: u64,
    hidden_extras: BTreeMap<String, AxonCatalogRecord>,
    /// The ignored row stays in hidden_extras, protected from pruning. Remember
    /// absence separately so changing the filter cannot resurrect a deleted file.
    missing_extras: BTreeMap<String, models::FileFingerprint>,
    /// Missing files stay available for catalogue saves and reviewed moves,
    /// but no longer supply rows, series progress, posters or browse counts.
    missing_videos: BTreeMap<String, AxonCatalogRecord>,
    /// The open pages whose files have left, as they were before. The next scan can find the
    /// files under other names.
    waiting_views: Option<ViewSelection>,
    path_check: Option<FileCheck>,
    catalogue_task: Option<CatalogueTask>,
    pending_plays: PendingPlays,
    /// A native file or folder picker is open. Reads continue after it closes.
    dialog_open: bool,
    /// A question that waits for that window to close (see [`end_dialog`]).
    after_dialog: Option<Box<dyn FnOnce()>>,
    /// Messages (unreadable files) shown with the next final status line.
    notices: Vec<String>,
    loading: LoadingState,
    adding: AddingState,
    scan: ScanState,
    saving: SavingState,
    settings: SettingsState,
    browse: BrowseState,
    shelf: ShelfState,
    posters: PosterState,
    details: InfoState,
    series: SeriesState,
    rematch: RematchState,
    review: ReviewState,
    imdb: ImdbState,
    metadata: MetadataState,
    deletion: DeletionState,
}

impl AppState {
    /// Nothing is open yet. `run` opens the last library once the window answers to its view models.
    fn new(
        loaded: ConfigLoad,
        region_notice: Option<String>,
        catalog_path: PathBuf,
        disk: DiskWorker,
        shelf: ShelfState,
        posters: PosterState,
    ) -> Self {
        Self {
            config: loaded.config,
            disk: Some(disk),
            catalog_path,
            catalog_folder: None,
            catalog: AxonDirectoryCatalog::default(),
            catalog_on_disk: false,
            catalog_generation: 0,
            hidden_extras: BTreeMap::new(),
            missing_extras: BTreeMap::new(),
            missing_videos: BTreeMap::new(),
            waiting_views: None,
            path_check: None,
            catalogue_task: None,
            pending_plays: PendingPlays::default(),
            dialog_open: false,
            after_dialog: None,
            notices: loaded.notice.into_iter().chain(region_notice).collect(),
            loading: LoadingState::default(),
            adding: AddingState::default(),
            scan: ScanState::default(),
            saving: SavingState::default(),
            settings: SettingsState::new(loaded.path, loaded.read_only),
            browse: BrowseState::default(),
            shelf,
            posters,
            details: InfoState::default(),
            series: SeriesState::default(),
            rematch: RematchState::default(),
            review: ReviewState::default(),
            imdb: ImdbState::default(),
            metadata: MetadataState::default(),
            deletion: DeletionState::default(),
        }
    }
}

thread_local! {
    /// UI-thread-only handle to the application state. An `Rc` is not `Send`, so it is never
    /// captured by thread closures; event-loop closures (which run on the UI thread) look it up.
    static APP: OnceCell<Rc<RefCell<AppState>>> = const { OnceCell::new() };
}

fn app() -> Rc<RefCell<AppState>> {
    APP.with(|cell| {
        cell.get()
            .expect("application state is initialised before the UI runs")
            .clone()
    })
}

thread_local! {
    /// Puts the message away a while after it is shown (see [`set_status`]).
    static STATUS_TIMER: slint::Timer = slint::Timer::default();
}

/// Shows a message (an error, or what an action did) over the bottom of the view for a few
/// seconds, longer for a longer one; it takes no room, and a click puts it away sooner. An empty
/// message puts the one showing away.
fn set_status(ui: &MainWindow, text: impl AsRef<str>) {
    let text = text.as_ref();
    ui.set_status_origin(ui.get_dialog_layer());
    ui.set_status_text(text.into());
    ui.set_show_status(!text.is_empty());
    update_status_timer(ui);
}

fn update_status_timer(ui: &MainWindow) {
    STATUS_TIMER.with(|timer| {
        if !ui.window().is_visible() || !ui.get_show_status() || ui.get_status_deferred() {
            timer.stop();
            return;
        }
        let text = ui.get_status_text();
        let shown = Duration::from_secs((5 + text.chars().count() as u64 / 60).min(15));
        let weak = ui.as_weak();
        timer.start(slint::TimerMode::SingleShot, shown, move || {
            if let Some(ui) = weak.upgrade() {
                ui.set_show_status(false);
            }
        });
    });
}

/// Joins a status line with any pending notices.
fn with_notices(base: String, notices: Vec<String>) -> String {
    if notices.is_empty() {
        base
    } else {
        format!("{base} {}", notices.join(" "))
    }
}

/// Runs `work` on a helper thread, then the closure it returns on the UI thread. For anything
/// that can block: launching another program (Windows answers once it has found and started it)
/// or touching a file that may be on a sleeping network drive.
/// Queue or worker creation failure returns false so callers release pending state.
fn in_background<W, F>(ui: &MainWindow, kind: background::Kind, work: W) -> bool
where
    W: FnOnce() -> F + Send + 'static,
    F: FnOnce(&MainWindow) + Send + 'static,
{
    let weak = ui.as_weak();
    let spawned = background::submit(kind, move || {
        let finish = work();
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(ui) = weak.upgrade() {
                finish(&ui);
            }
        });
    });
    if let Err(err) = spawned {
        set_status(ui, format!("Could not start a background task: {err}"));
        return false;
    }
    true
}

/// Runs `work` with the application state, or, when the state is busy (a callback that Slint
/// raised from inside an update of the state), once the update is done.
fn with_state_later(
    ui: &MainWindow,
    work: impl FnOnce(&MainWindow, &mut AppState) + Send + 'static,
) {
    let rc = app();
    if let Ok(mut st) = rc.try_borrow_mut() {
        work(ui, &mut st);
        return;
    }
    let weak = ui.as_weak();
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(ui) = weak.upgrade() {
            work(&ui, &mut app().borrow_mut());
        }
    });
}

/// Marks the folder picker as open. Returns false if it already is: the picker does not block
/// the window, so a second click would otherwise open a second one.
fn begin_dialog(ui: &MainWindow) -> bool {
    let rc = app();
    let mut st = rc.borrow_mut();
    if st.dialog_open {
        set_status(ui, "A file or folder picker is already open.");
        return false;
    }
    st.dialog_open = true;
    true
}

fn end_dialog() {
    let waiting = {
        let rc = app();
        let mut st = rc.borrow_mut();
        st.dialog_open = false;
        st.after_dialog.take()
    };
    if let Some(waiting) = waiting {
        // The caller has just been given an answer, and puts it to use first.
        slint::Timer::single_shot(Duration::ZERO, waiting);
    }
}

/// After the catalog changed, or another library opened: the view, the sidebar's figures, the
/// info page, and the series panel.
fn refresh(ui: &MainWindow, st: &mut AppState) {
    refresh_view(ui, st, false);
}

fn refresh_view(ui: &MainWindow, st: &mut AppState, switch: bool) -> models::LibraryStats {
    let now = unix_now();
    let stats = sync_browse_and_stats(ui, st, now, switch);
    sync_catalog(ui, st, now);
    sync_details(ui, st);
    sync_series_panel(ui, st);
    stats
}

/// Another library was opened, or the open one removed: closes the info page, the series panel,
/// and Fix Match, and clears the cover selection, all of which belong to the library that was
/// open.
fn close_overlays(ui: &MainWindow) {
    let details_page = ui.global::<DetailsData>();
    let mut details = details_page.get_state();
    details.visible = false;
    details_page.set_state(details);
    let series = ui.global::<SeriesData>();
    let mut panel = series.get_state();
    panel.visible = false;
    series.set_state(panel);
    ui.global::<RematchData>().set_shown(false);
    ui.global::<CoversData>()
        .set_selected(SharedString::default());
}

/// Puts what the settings file holds into the window.
fn show_settings(ui: &MainWindow, config: &AppConfig) {
    let about = ui.global::<AboutData>();
    about.set_version(APP_VERSION.into());
    about.set_imdb_credit(imdb_data::CREDIT.into());
    let browse = ui.global::<BrowseData>();
    browse.set_supported_files(parser::SUPPORTED_FILES_NOTE.into());
    let settings = ui.global::<SettingsData>();
    settings.set_api_key(config.omdb_api_key.as_str().into());
    settings.set_tvdb_key(config.tvdb_api_key.as_str().into());
    settings.set_tvdb_pin(config.tvdb_pin.as_str().into());
    settings.set_tmdb_token(config.tmdb_read_access_token.as_str().into());
    settings.set_auto_scan(config.auto_scan_on_startup);
    settings.set_ignore_samples(config.ignore_samples_and_trailers);
    ui.global::<Theme>().invoke_apply(config.dark_mode);
    ui.global::<ShelfMetrics>().set_large(config.large_covers);
    browse.set_shelf_view(config.shelf_view);
}

/// Every catalog and settings read and write runs on the disk worker, in one lane per library
/// and one for the settings; outcomes come back through the event loop.
fn start_disk(ui: &MainWindow, catalogue: Arc<Catalogue>) -> DiskWorker {
    let weak = ui.as_weak();
    DiskWorker::start(catalogue, move |outcome| {
        let weak = weak.clone();
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(ui) = weak.upgrade() {
                handle_disk_outcome(&ui, outcome);
            }
        });
    })
}

/// The poster workers look up missing poster URLs on TMDB or OMDb (with the keys from
/// Settings), download posters into the profile's `posters` folder and decode
/// them; outcomes come back through the event loop.
fn start_posters(ui: &MainWindow, folder: PathBuf, keys: Arc<Mutex<PosterKeys>>) -> PosterService {
    let lookup = PosterLookup::new(keys);
    let weak = ui.as_weak();
    PosterService::start(folder, lookup, move |generation, outcome| {
        let outcome = outcome.with_pixels(screen_pixels);
        let weak = weak.clone();
        let _ = slint::invoke_from_event_loop(move || {
            let current = app()
                .borrow()
                .posters
                .service
                .as_ref()
                .is_some_and(|posters| posters.is_current(generation));
            if current && let Some(ui) = weak.upgrade() {
                handle_poster_outcome(&ui, outcome);
            }
        });
    })
}

/// The window's lists are models this thread keeps and refills in place.
fn show_models(ui: &MainWindow, state: &AppState) {
    let browse = ui.global::<BrowseData>();
    browse.set_rows(ModelRc::from(state.browse.rows.clone()));
    ui.global::<CoversData>()
        .set_lines(ModelRc::from(state.shelf.lines.clone()));
    ui.global::<SeriesData>()
        .set_rows(ModelRc::from(state.series.rows.clone()));
    browse.set_movie_genres(ModelRc::from(state.browse.movie_genres.clone()));
    browse.set_tv_genres(ModelRc::from(state.browse.tv_genres.clone()));
    browse.set_unwatched_movie_genres(ModelRc::from(state.browse.unwatched_movie_genres.clone()));
    browse.set_unwatched_tv_genres(ModelRc::from(state.browse.unwatched_tv_genres.clone()));
    browse.set_watched_movie_genres(ModelRc::from(state.browse.watched_movie_genres.clone()));
    browse.set_watched_tv_genres(ModelRc::from(state.browse.watched_tv_genres.clone()));
    browse.set_recent_movie_genres(ModelRc::from(state.browse.recent_movie_genres.clone()));
    browse.set_recent_tv_genres(ModelRc::from(state.browse.recent_tv_genres.clone()));
}

/// Every view model handles its own part of the window.
fn register(ui: &MainWindow) {
    imdb_search::register(ui);
    match_review::register(ui);
    transfer::register(ui);
    saving::register(ui);
    scan::register(ui);
    about::register(ui);
    add_library::register(ui);
    library::register(ui);
    browse::register(ui);
    settings::register(ui);
    watched::register(ui);
    details::register(ui);
    series::register(ui);
    rematch::register(ui);
    menus::register(ui);
    playback::register(ui);
    deletion::register(ui);
    covers::register(ui);
    shelf_choice::register(ui);
}

/// Opens the library that was open last, or shows what startup had to say when there is none.
fn open_last_library(ui: &MainWindow, config: &AppConfig) {
    match config.active_directory.as_deref() {
        Some(dir) => request_open_library(
            ui,
            PathBuf::from(dir),
            config.auto_scan_on_startup,
            OpenedBy::Startup,
        ),
        None => {
            let rc = app();
            let mut st = rc.borrow_mut();
            let notices = std::mem::take(&mut st.notices);
            if !notices.is_empty() {
                set_status(ui, notices.join(" "));
            }
        }
    }
}

/// The window has closed. Poster URLs found but not yet written are queued now. The poster
/// workers stop after their current job (posters are only a cache). Then queued saves finish
/// before the process exits, so an edit made just before closing is not lost. The wait is
/// bounded: a folder on a drive that stopped responding must not keep the process alive (its
/// file stays as it was; writes are atomic).
fn finish_queued_work(ui: &MainWindow) {
    let (disk, posters) = {
        let rc = app();
        let mut st = rc.borrow_mut();
        save_poster_urls(ui, &mut st);
        (st.disk.take(), st.posters.service.take())
    };
    drop(posters);
    if let Some(disk) = disk
        && !disk.shutdown()
    {
        prompts::warning(
            "The drive did not finish all queued operations before the shutdown deadline.",
        );
    }
}

/// Opens the window on the library that was open last and runs until it is closed. The caller
/// holds the library writer lock until this returns.
pub(crate) fn run(
    program: &Path,
    catalog_path: PathBuf,
    catalogue: Arc<Catalogue>,
) -> Result<(), slint::PlatformError> {
    // The splash screen comes first; the main window opens in its place, by which time the
    // library opened last has been read and is shown.
    let splash = open_splash()?;
    let ui = MainWindow::new()?;
    let _menu_bar = show_native_menu_bar(&ui);
    watch_focus(&ui);
    paging::register(&ui);
    let status_window = ui.as_weak();
    ui.on_status_visibility_changed(move || {
        if let Some(ui) = status_window.upgrade() {
            update_status_timer(&ui);
        }
    });
    // Read before the window is shown (after the splash screen), so this cannot freeze it.
    let loaded = load_app_config(program);
    let config = loaded.config.clone();
    let first_start = loaded.missing;
    show_settings(&ui, &config);

    let disk = start_disk(&ui, catalogue);
    let keys = Arc::new(Mutex::new(PosterKeys {
        omdb: config.omdb_api_key.clone(),
        tmdb: config.tmdb_read_access_token.clone(),
        revision: 0,
    }));
    let service = start_posters(&ui, posters_dir(&loaded.path), keys.clone());
    let columns = usize::try_from(ui.get_shelf_columns()).unwrap_or(1).max(1);
    let state = AppState::new(
        loaded,
        regions::initialise(program),
        catalog_path,
        disk,
        ShelfState::new(columns),
        PosterState::new(service, poster_pixels(&ui), keys),
    );
    show_models(&ui, &state);
    APP.with(|cell| {
        let _ = cell.set(Rc::new(RefCell::new(state)));
    });
    {
        let rc = app();
        let mut st = rc.borrow_mut();
        if first_start {
            // On first launch, write settings.axn2 to the profile at once.
            let _ = queue_config_save(&mut st, false);
        }
        sync_libraries(&ui, &mut st);
        refresh(&ui, &mut st);
    }
    register(&ui);
    start_settings_checks(&ui);
    open_last_library(&ui, &config);

    let result = run_event_loop(&ui, splash, update_status_timer);
    finish_queued_work(&ui);
    result
}
