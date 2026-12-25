//! Settings: edits in the window, changes someone else made to the file, and imported keys. A save
//! writes only what KinoChest changed over whatever the file holds by then.
use super::{
    AppState, BrowseData, MainWindow, RematchData, SavingData, ScanData, SettingsData, Theme,
    add_library::{popup_follows, report_end, sync_add_preview},
    app, begin_dialog,
    browse::refresh_recent_if_due,
    covers::{use_cover_size, use_poster_keys},
    end_dialog, imdb_search, in_background,
    library::{OpenedBy, cancel_pending_load, close_library, request_open_library, sync_libraries},
    metadata::retire_keys,
    refresh, refresh_view,
    scan::{put_off_rescan, start_scan},
    set_status,
    transfer::CatalogueTask,
    visibility::update_extra_visibility,
    with_notices,
};
use crate::Core::{
    axon_store::{self, Setting, SettingsChanges, catalog_folder_key},
    background::Kind::Interactive,
    disk_worker::Job,
    models::AppConfig,
    tmdb::{self, PastedToken},
    unix_now,
};
use rfd::AsyncFileDialog;
use slint::{ComponentHandle, SharedString};
use std::{
    path::{Path, PathBuf},
    sync::atomic::Ordering,
    time::Duration,
};

/// The settings file, and what of it is still to be written or put to use.
#[derive(Default)]
pub(super) struct SettingsState {
    pub(super) path: PathBuf,
    /// The settings file exists but could not be read or backed up; saving would destroy it.
    pub(super) read_only: bool,
    /// What of `config` the app changed and has not yet seen written: a save writes these over
    /// whatever the settings file holds, and nothing else, so settings copied into the file
    /// while the app runs (keys from another copy of KinoChest) are kept.
    pub(super) changes: SettingsChanges,
    pub(super) pending: Option<u64>,
    /// Apply a settings-driven switch only after the confirmed moves are recorded.
    pub(super) deferred: Option<(AppConfig, Option<String>, bool)>,
    /// Only the most recent key import may update the open Settings session.
    key_import: u64,
    /// Looks every [`SETTINGS_CHECK_INTERVAL`] for settings someone else wrote to the settings
    /// file.
    check_timer: slint::Timer,
}

impl SettingsState {
    pub(super) fn new(path: PathBuf, read_only: bool) -> Self {
        Self {
            path,
            read_only,
            ..Self::default()
        }
    }
}

pub(super) fn register(ui: &MainWindow) {
    // Settings modal (the settings file is written by the disk worker).
    {
        let weak = ui.as_weak();
        ui.global::<SettingsData>().on_save(
            move |api_key: SharedString,
                  tvdb_key: SharedString,
                  tvdb_pin: SharedString,
                  tmdb_token: SharedString,
                  auto_scan: bool,
                  ignore_samples: bool,
                  dark_mode: bool,
                  large_covers: bool| {
                let Some(ui) = weak.upgrade() else { return };
                let entered = EnteredSettings {
                    omdb_api_key: api_key.to_string(),
                    tvdb_api_key: tvdb_key.to_string(),
                    tvdb_pin: tvdb_pin.to_string(),
                    tmdb_token: tmdb_token.to_string(),
                    auto_scan,
                    ignore_samples,
                    dark_mode,
                    large_covers,
                };
                put_settings_to_use(&ui, entered, &[]);
            },
        );
    }

    {
        let weak = ui.as_weak();
        ui.global::<SettingsData>().on_import_keys(move || {
            let Some(ui) = weak.upgrade() else { return };
            choose_keys_file(&ui);
        });
    }
}

/// Imports credentials from another keys.axn2 file.
fn choose_keys_file(ui: &MainWindow) {
    let settings = ui.global::<SettingsData>();
    if !settings.get_shown() || !begin_dialog(ui) {
        return;
    }
    let session = settings.get_session();
    let revision = settings.get_key_revision();
    let request = {
        let rc = app();
        let mut st = rc.borrow_mut();
        st.settings.key_import += 1;
        st.settings.key_import
    };
    let dialog = AsyncFileDialog::new()
        .set_title("Import Keys")
        .add_filter("KinoChest keys (keys.axn2)", &["axn2"])
        .set_parent(&ui.window().window_handle());
    let weak = ui.as_weak();
    let started = slint::spawn_local(async move {
        let picked = dialog.pick_file().await;
        end_dialog();
        let (Some(ui), Some(handle)) = (weak.upgrade(), picked) else {
            return;
        };
        if !current_key_import(&ui, session, revision, request) {
            return;
        }
        let path = handle.path().to_path_buf();
        set_status(&ui, "Reading the selected keys file…");
        in_background(&ui, Interactive, move || {
            let read = axon_store::read_keys_from(&path);
            move |ui: &MainWindow| {
                if current_key_import(ui, session, revision, request) {
                    import_keys(ui, &path, read);
                }
            }
        });
    });
    if let Err(err) = started {
        end_dialog();
        set_status(ui, format!("Could not show the file picker: {err}"));
    }
}

/// Queues a settings save on the disk worker: the changes in `st.settings.changes`, written over
/// what the settings file holds when the save runs. `announce` reports success in the status bar.
pub(super) fn queue_config_save(st: &mut AppState, announce: bool) -> Result<(), String> {
    if st.settings.read_only {
        return Err(
            "settings are read-only this session because the settings file could not be read"
                .to_string(),
        );
    }
    let (number, patch) = st.settings.changes.save(&st.config);
    if let Some(disk) = &st.disk {
        st.settings.pending = Some(number);
        disk.submit(Job::SaveConfig {
            path: st.settings.path.clone(),
            patch,
            number,
            announce,
        });
    }
    Ok(())
}

/// How often the settings file is checked for settings someone else wrote to it.
const SETTINGS_CHECK_INTERVAL: Duration = Duration::from_secs(2);

/// Starts checking the settings file for settings someone else writes to it (settings copied in
/// from another copy of KinoChest, or edited while the app runs). A session whose settings file
/// could not be read still checks for a move to a display with another scale and for changes
/// to the Recently Added window.
pub(super) fn start_settings_checks(ui: &MainWindow) {
    let rc = app();
    let st = rc.borrow();
    let weak = ui.as_weak();
    st.settings.check_timer.start(
        slint::TimerMode::Repeated,
        SETTINGS_CHECK_INTERVAL,
        move || {
            let Some(ui) = weak.upgrade() else { return };
            let rc = app();
            let Ok(mut st) = rc.try_borrow_mut() else {
                return;
            };
            use_cover_size(&ui, &mut st);
            refresh_recent_if_due(&ui, &mut st, unix_now());
            if !st.settings.read_only
                && let Some(disk) = &st.disk
            {
                disk.submit(Job::CheckConfig {
                    path: st.settings.path.clone(),
                });
            }
        },
    );
}

fn provider_changes(st: &mut AppState, previous: &AppConfig) {
    let now = unix_now();
    if previous.omdb_api_key != st.config.omdb_api_key && !st.config.omdb_api_key.is_empty() {
        st.config.omdb_key_added_unix_secs = now;
        st.settings.changes.changed(Setting::OmdbKeyAdded);
    }
    if (previous.tvdb_api_key != st.config.tvdb_api_key || previous.tvdb_pin != st.config.tvdb_pin)
        && !st.config.tvdb_api_key.is_empty()
    {
        st.config.tvdb_key_added_unix_secs = now;
        st.settings.changes.changed(Setting::TvdbKeyAdded);
    }
    if previous.tmdb_read_access_token != st.config.tmdb_read_access_token
        && !st.config.tmdb_read_access_token.is_empty()
    {
        st.config.tmdb_token_added_unix_secs = now;
        st.settings.changes.changed(Setting::TmdbTokenAdded);
    }
}

fn tvdb_pair(config: &AppConfig) -> (&str, &str) {
    (&config.tvdb_api_key, &config.tvdb_pin)
}

/// The TVDb project key and subscriber PIN must refer to the same settings
/// revision. A concurrent file edit must not supply half of the submitted pair.
fn record_settings_edits(changes: &mut SettingsChanges, before: &AppConfig, after: &AppConfig) {
    changes.changed_from(before, after);
    if tvdb_pair(before) != tvdb_pair(after) {
        changes.changed(Setting::TvdbApiKey);
        changes.changed(Setting::TvdbPin);
    }
}

/// Merge one field (or one credential pair) with pending Settings edits.
/// Report a conflict only when the two edits have different results.
fn merge_pending_edit<T: Eq>(
    editing: bool,
    previous: T,
    pending: T,
    incoming: T,
    accept: impl FnOnce(),
) -> bool {
    if pending == incoming {
        return false;
    }
    if !editing || pending == previous {
        accept();
        return false;
    }
    incoming != previous
}

/// An unrelated settings edit must leave a sidebar selection alone. A newer
/// active folder supersedes a different load even when it is already open.
fn settings_replace_load(previous: Option<&str>, current: Option<&str>, pending: &Path) -> bool {
    let previous = previous.map(|path| catalog_folder_key(Path::new(path)));
    let current = current.map(|path| catalog_folder_key(Path::new(path)));
    previous != current && current.as_ref() != Some(&catalog_folder_key(pending))
}

/// A newly picked folder need not be in the sidebar yet. Only a previously
/// listed folder that is no longer selected can have been removed externally.
fn removed_from_settings(before: &AppConfig, after: &AppConfig, folder: &Path) -> bool {
    let key = catalog_folder_key(folder);
    let listed = |config: &AppConfig| {
        config
            .libraries
            .iter()
            .any(|lib| catalog_folder_key(Path::new(&lib.path)) == key)
    };
    listed(before)
        && !listed(after)
        && !after
            .active_directory
            .as_deref()
            .is_some_and(|p| catalog_folder_key(Path::new(p)) == key)
}

/// Settings read from the settings file: by a check that found it changed by someone else
/// (settings copied in from another copy of KinoChest, or edited while the app runs), or by a
/// save, which wrote the app's changes over what it found there. They become the settings in
/// use, with the app's changes not yet written made over them, and any that change are put to
/// use as if they had been saved in Settings: new or changed keys at once, and the library they
/// name is opened when another one is open. `notice`: what of the file could not be read.
/// `announce`: a save from Settings, reported as saved.
pub(super) fn use_settings(
    ui: &MainWindow,
    theirs: AppConfig,
    notice: Option<String>,
    announce: bool,
) {
    let rc = app();
    let mut st = rc.borrow_mut();
    if st.catalogue_task == Some(CatalogueTask::Recycle) || st.review.checking.is_some() {
        // Each worker response is a complete settings snapshot. Keep the most
        // recent one, including any outstanding request to announce a save.
        let announce = announce || st.settings.deferred.as_ref().is_some_and(|s| s.2);
        st.settings.deferred = Some((theirs, notice, announce));
        return;
    }
    let settings = st.settings.changes.over(&st.config, &theirs);
    let ours = std::mem::replace(&mut st.config, settings);
    provider_changes(&mut st, &ours);
    if !st.settings.changes.is_empty() && st.config != theirs {
        // The app's changes are not all in the file yet. (Read-only settings are reported when
        // they are first read.)
        let _ = queue_config_save(&mut st, false);
    }
    let mut message = Vec::new();
    if announce {
        // Notices from saving in Settings (a TMDB API Key pasted for the token) stay in view.
        message.push("Settings saved.".to_string());
        message.extend(std::mem::take(&mut st.notices));
    }
    let changed = st.config != ours;
    message.extend(notice.or_else(|| {
        changed.then(|| {
            "The settings file was changed: KinoChest now uses the settings in it.".to_string()
        })
    }));
    if !changed {
        drop(st);
        if !message.is_empty() {
            set_status(ui, message.join(" "));
        }
        return;
    }
    let message = message.join(" ");
    let settings_page = ui.global::<SettingsData>();
    settings_page.set_api_key(st.config.omdb_api_key.as_str().into());
    settings_page.set_tvdb_key(st.config.tvdb_api_key.as_str().into());
    settings_page.set_tvdb_pin(st.config.tvdb_pin.as_str().into());
    settings_page.set_tmdb_token(st.config.tmdb_read_access_token.as_str().into());
    settings_page.set_auto_scan(st.config.auto_scan_on_startup);
    settings_page.set_ignore_samples(st.config.ignore_samples_and_trailers);
    ui.global::<Theme>().invoke_apply(st.config.dark_mode);
    // An external edit can arrive while the user is still typing. Only
    // replace fields the user has left at their previous values.
    let editing = settings_page.get_shown();
    let mut conflict = merge_pending_edit(
        editing,
        ours.omdb_api_key.as_str(),
        settings_page.get_pending_api_key().as_str(),
        st.config.omdb_api_key.as_str(),
        || {
            ui.global::<SettingsData>()
                .set_pending_api_key(st.config.omdb_api_key.as_str().into())
        },
    );
    conflict |= merge_pending_edit(
        editing,
        tvdb_pair(&ours),
        (
            settings_page.get_pending_tvdb_key().as_str(),
            settings_page.get_pending_tvdb_pin().as_str(),
        ),
        tvdb_pair(&st.config),
        || {
            let settings_data = ui.global::<SettingsData>();
            settings_data.set_pending_tvdb_key(st.config.tvdb_api_key.as_str().into());
            settings_data.set_pending_tvdb_pin(st.config.tvdb_pin.as_str().into());
        },
    );
    conflict |= merge_pending_edit(
        editing,
        ours.tmdb_read_access_token.as_str(),
        settings_page.get_pending_tmdb_token().as_str(),
        st.config.tmdb_read_access_token.as_str(),
        || {
            ui.global::<SettingsData>()
                .set_pending_tmdb_token(st.config.tmdb_read_access_token.as_str().into())
        },
    );
    conflict |= merge_pending_edit(
        editing,
        ours.auto_scan_on_startup,
        settings_page.get_pending_auto_scan(),
        st.config.auto_scan_on_startup,
        || {
            ui.global::<SettingsData>()
                .set_pending_auto_scan(st.config.auto_scan_on_startup)
        },
    );
    conflict |= merge_pending_edit(
        editing,
        ours.ignore_samples_and_trailers,
        settings_page.get_pending_ignore_samples(),
        st.config.ignore_samples_and_trailers,
        || {
            ui.global::<SettingsData>()
                .set_pending_ignore_samples(st.config.ignore_samples_and_trailers)
        },
    );
    conflict |= merge_pending_edit(
        editing,
        ours.dark_mode,
        settings_page.get_pending_dark_mode(),
        st.config.dark_mode,
        || {
            ui.global::<SettingsData>()
                .set_pending_dark_mode(st.config.dark_mode)
        },
    );
    conflict |= merge_pending_edit(
        editing,
        ours.large_covers,
        settings_page.get_pending_large_covers(),
        st.config.large_covers,
        || {
            ui.global::<SettingsData>()
                .set_pending_large_covers(st.config.large_covers)
        },
    );
    let message = if conflict {
        format!(
            "{message} Your unsaved edits were kept. Save to use them or cancel to use the external settings."
        )
    } else {
        message
    };
    sync_libraries(ui, &mut st);
    let keys_changed = ours.omdb_api_key != st.config.omdb_api_key
        || ours.tvdb_api_key != st.config.tvdb_api_key
        || ours.tvdb_pin != st.config.tvdb_pin
        || ours.tmdb_read_access_token != st.config.tmdb_read_access_token;
    let filter_changed = ours.ignore_samples_and_trailers != st.config.ignore_samples_and_trailers;
    let mut search_stopped = false;
    if keys_changed {
        search_stopped = retire_keys(ui, &mut st, &ours);
        ui.global::<RematchData>().invoke_credentials_changed();
    }
    if ours.omdb_api_key != st.config.omdb_api_key
        || ours.tmdb_read_access_token != st.config.tmdb_read_access_token
    {
        use_poster_keys(&mut st);
    }
    if filter_changed {
        update_extra_visibility(ui, &mut st);
    }
    if ours.shelf_view != st.config.shelf_view {
        ui.global::<BrowseData>()
            .set_shelf_view(st.config.shelf_view);
    }
    let look_up = keys_changed || filter_changed;
    if st.loading.pending.as_ref().is_some_and(|load| {
        settings_replace_load(
            ours.active_directory.as_deref(),
            st.config.active_directory.as_deref(),
            &load.folder,
        ) || removed_from_settings(&ours, &st.config, &load.folder)
    }) {
        cancel_pending_load(ui, &mut st, false);
    }
    // The settings reader already distinguishes omitted library settings
    // from an explicit empty list. Close a removed library even if opening
    // its replacement will take time or fail.
    if st.catalog_folder.as_deref().is_some_and(|folder| {
        (ours.active_directory.is_some() && st.config.active_directory.is_none())
            || removed_from_settings(&ours, &st.config, folder)
    }) {
        close_library(ui, &mut st);
        sync_libraries(ui, &mut st);
        use_cover_size(ui, &mut st);
        refresh_view(ui, &mut st, true);
        if st.config.active_directory.is_none() {
            drop(st);
            set_status(ui, message);
            return;
        }
    }
    if look_up && let Some(load) = &mut st.loading.pending {
        load.scan = true;
    }
    let previous_size = st.posters.size;
    use_cover_size(ui, &mut st);
    if previous_size == st.posters.size && (look_up || ours.shelf_view != st.config.shelf_view) {
        refresh(ui, &mut st);
    }
    let open = st.catalog_folder.clone();
    let other_library = st
        .config
        .active_directory
        .as_deref()
        .map(PathBuf::from)
        .filter(|wanted| {
            // Any load still pending either matches this selection or was
            // chosen explicitly while an unrelated setting changed.
            st.loading.pending.is_none()
                && open
                    .as_deref()
                    .is_none_or(|p| catalog_folder_key(p) != catalog_folder_key(wanted))
        });
    if other_library.is_none() && !(look_up && open.is_some()) {
        drop(st);
        set_status(ui, message);
        return;
    }
    // A pending switch can fail or take minutes. A scan with the old
    // filter must never merge a cancelled, partial result in the meantime.
    let scan = ui.global::<ScanData>();
    if look_up
        && other_library.is_some()
        && let Some(active) = st.scan.active.take()
    {
        active.cancel.store(true, Ordering::Relaxed);
        st.scan.timer.stop();
        st.scan.again = false;
        st.scan.drive_review = None;
        scan.set_drive_question(SharedString::default());
        scan.set_running(false);
        if active.in_popup && popup_follows(ui) {
            report_end(
                ui,
                true,
                "Stopped.",
                Vec::new(),
                "Library settings changed.",
            );
        }
    }
    if other_library.is_none()
        && let Some(put_off) = put_off_rescan(&mut st)
    {
        drop(st);
        set_status(ui, format!("{message} {put_off}"));
        return;
    }
    // Shown with what the opening or the scan reports.
    st.notices.push(message);
    drop(st);
    match other_library {
        Some(folder) => request_open_library(ui, folder, look_up, OpenedBy::Chosen),
        None => scan_with_new_settings(ui, search_stopped),
    }
}

/// Changed keys and a changed filter take effect with a scan of the open library.
fn scan_with_new_settings(ui: &MainWindow, search_stopped: bool) {
    if search_stopped {
        set_status(ui, imdb_search::KEY_CHANGED);
    }
    start_scan(ui, false);
}

// Check when the picker closes and again when its file read finishes. A newer
// import can supersede a slow read without copying credentials into a worker.
fn current_key_import(ui: &MainWindow, session: i32, revision: i32, request: u64) -> bool {
    let settings = ui.global::<SettingsData>();
    if !settings.get_shown()
        || settings.get_session() != session
        || app().borrow().settings.key_import != request
    {
        return false;
    }
    if settings.get_key_revision() != revision {
        set_status(
            ui,
            "The keys changed during import. Your edits were kept. Choose the file again to import it.",
        );
        return false;
    }
    true
}

/// Settings as entered: typed in Settings and saved, or keys imported from another copy's
/// settings file with the rest as they are (see [`import_keys`]).
struct EnteredSettings {
    omdb_api_key: String,
    tvdb_api_key: String,
    tvdb_pin: String,
    /// As pasted: TMDB's API Key pasted for the token is not taken (see
    /// `tmdb::read_pasted_token`).
    tmdb_token: String,
    auto_scan: bool,
    ignore_samples: bool,
    dark_mode: bool,
    large_covers: bool,
}

/// Puts settings entered in Settings, or imported, to use and saves them. What changed is
/// written, and so is everything in `written` even if it did not change (imported keys go into
/// the settings file whatever it holds). A new or changed key is put to use at once.
fn put_settings_to_use(ui: &MainWindow, entered: EnteredSettings, written: &[Setting]) {
    let rc = app();
    let mut st = rc.borrow_mut();
    let api_key = entered.omdb_api_key.trim();
    let tvdb_key = entered.tvdb_api_key.trim();
    let tvdb_pin = entered.tvdb_pin.trim();
    // TMDB's API Key would have to be sent in URLs, so it is not taken: the token stays as it
    // was, and the status bar says what to paste instead.
    let (tmdb_token, api_key_pasted) = match tmdb::read_pasted_token(&entered.tmdb_token) {
        PastedToken::Empty => (String::new(), false),
        PastedToken::Token(token) => (token, false),
        PastedToken::MissingToken => {
            st.notices.push(
                "The TMDB token is missing after Bearer. KinoChest kept your previous token."
                    .to_string(),
            );
            (st.config.tmdb_read_access_token.clone(), false)
        }
        PastedToken::ApiKey => (st.config.tmdb_read_access_token.clone(), true),
    };
    if api_key_pasted {
        st.notices.push(
            "That is TMDB's API Key, which KinoChest does not use: paste the API Read Access \
             Token (the long one) in Settings instead."
                .to_string(),
        );
    }
    let key_changed = st.config.omdb_api_key != api_key;
    let token_changed = st.config.tmdb_read_access_token != tmdb_token;
    let keys_changed = key_changed
        || token_changed
        || st.config.tvdb_api_key != tvdb_key
        || st.config.tvdb_pin != tvdb_pin;
    let before = st.config.clone();
    st.config.omdb_api_key = api_key.to_string();
    st.config.tvdb_api_key = tvdb_key.to_string();
    st.config.tvdb_pin = tvdb_pin.to_string();
    st.config.tmdb_read_access_token = tmdb_token;
    st.config.auto_scan_on_startup = entered.auto_scan;
    st.config.ignore_samples_and_trailers = entered.ignore_samples;
    st.config.dark_mode = entered.dark_mode;
    st.config.large_covers = entered.large_covers;
    provider_changes(&mut st, &before);
    let filter_changed =
        before.ignore_samples_and_trailers != st.config.ignore_samples_and_trailers;
    if keys_changed || filter_changed {
        sync_add_preview(ui, &mut st);
    }
    let mut search_stopped = false;
    if keys_changed {
        search_stopped = retire_keys(ui, &mut st, &before);
        ui.global::<RematchData>().invoke_credentials_changed();
    }
    if filter_changed {
        update_extra_visibility(ui, &mut st);
    }
    if (keys_changed || filter_changed)
        && let Some(load) = &mut st.loading.pending
    {
        load.scan = true;
    }
    // Only what was changed here is written: the rest stays as the file has it.
    let after = st.config.clone();
    record_settings_edits(&mut st.settings.changes, &before, &after);
    for &setting in written {
        st.settings.changes.changed(setting);
    }
    let settings = ui.global::<SettingsData>();
    settings.set_api_key(st.config.omdb_api_key.as_str().into());
    settings.set_tvdb_key(st.config.tvdb_api_key.as_str().into());
    settings.set_tvdb_pin(st.config.tvdb_pin.as_str().into());
    settings.set_tmdb_token(st.config.tmdb_read_access_token.as_str().into());
    if key_changed || token_changed {
        use_poster_keys(&mut st);
    }
    let previous_size = st.posters.size;
    use_cover_size(ui, &mut st);
    if previous_size == st.posters.size && (keys_changed || filter_changed) {
        refresh(ui, &mut st);
    }
    // A new or changed key is put to use at once: the open library is scanned, so the titles
    // not yet identified are looked up with it (no Rescan needed). The scan's own status
    // replaces "Saving settings…"; a save that cannot even be queued is reported with the scan's
    // result. Only a search that goes on and an open Review Matches come first: their results
    // are for the library as it is, so the scan waits and the save's outcome says so.
    let mut look_up_now = (keys_changed || filter_changed) && st.catalog_folder.is_some();
    if look_up_now && let Some(put_off) = put_off_rescan(&mut st) {
        st.notices.push(put_off.to_string());
        look_up_now = false;
    }
    let saved = queue_config_save(&mut st, !look_up_now);
    if look_up_now {
        if let Err(err) = saved {
            st.notices.push(format!(
                "Settings changed for this session but not saved: {err}."
            ));
        }
        drop(st);
        scan_with_new_settings(ui, search_stopped);
        return;
    }
    match saved {
        // Pending notices are shown with the save's outcome.
        Ok(()) => set_status(ui, "Saving settings…"),
        Err(err) => {
            let notices = std::mem::take(&mut st.notices);
            set_status(
                ui,
                with_notices(
                    format!("Settings changed for this session but not saved: {err}."),
                    notices,
                ),
            );
        }
    }
}

/// `names` as a list in a sentence: `OMDb`, `OMDb and TMDB`, `OMDb, TVDb, and TMDB`.
fn names_in_a_sentence(names: &[&str]) -> String {
    match names {
        [] => String::new(),
        [one] => (*one).to_string(),
        [first, second] => format!("{first} and {second}"),
        [rest @ .., last] => format!("{}, and {last}", rest.join(", ")),
    }
}

/// Validate before choosing which provider fields to write, announce or replace in Settings.
fn validated_import(
    mut keys: axon_store::ImportedKeys,
) -> Result<(axon_store::ImportedKeys, Option<&'static str>), String> {
    let mut notice = None;
    keys.tmdb_read_access_token = match tmdb::read_pasted_token(&keys.tmdb_read_access_token) {
        PastedToken::Token(token) => token,
        PastedToken::Empty => String::new(),
        PastedToken::MissingToken => {
            notice = Some("Skipped TMDB because the token is missing after Bearer");
            String::new()
        }
        PastedToken::ApiKey => {
            notice = Some(
                "Skipped TMDB because the file contains an API key. Use the API Read Access Token",
            );
            String::new()
        }
    };
    if keys.names().is_empty() {
        return Err(notice
            .unwrap_or("the file contains no provider credentials")
            .to_owned());
    }
    Ok((keys, notice))
}

/// Apply the selected keys.axn2 immediately, retaining any existing keys
/// that are absent from the selected file.
fn import_keys(ui: &MainWindow, from: &Path, read: Result<axon_store::ImportedKeys, String>) {
    let (keys, notice) = match read.and_then(validated_import) {
        Ok(import) => import,
        Err(reason) => {
            set_status(
                ui,
                format!("No keys were imported from {}: {reason}.", from.display()),
            );
            return;
        }
    };
    let names = keys.names();
    let entered = {
        let rc = app();
        let mut st = rc.borrow_mut();
        st.notices.push(format!(
            "The {} {} imported from {}.",
            names_in_a_sentence(&names),
            if names.len() == 1 {
                "key was"
            } else {
                "keys were"
            },
            from.display()
        ));
        if let Some(notice) = notice {
            st.notices.push(format!("{notice}."));
        }
        let config = &st.config;
        let or_ours =
            |theirs: &str, ours: &str| if theirs.is_empty() { ours } else { theirs }.to_string();
        let (tvdb_api_key, tvdb_pin) = if keys.tvdb_api_key.is_empty() {
            (config.tvdb_api_key.clone(), config.tvdb_pin.clone())
        } else {
            (keys.tvdb_api_key.clone(), keys.tvdb_pin.clone())
        };
        EnteredSettings {
            omdb_api_key: or_ours(&keys.omdb_api_key, &config.omdb_api_key),
            tvdb_api_key,
            tvdb_pin,
            tmdb_token: or_ours(&keys.tmdb_read_access_token, &config.tmdb_read_access_token),
            auto_scan: config.auto_scan_on_startup,
            ignore_samples: config.ignore_samples_and_trailers,
            dark_mode: config.dark_mode,
            large_covers: config.large_covers,
        }
    };
    let mut written = Vec::new();
    if !keys.omdb_api_key.is_empty() {
        written.push(Setting::OmdbApiKey);
    }
    if !keys.tvdb_api_key.is_empty() {
        written.extend([Setting::TvdbApiKey, Setting::TvdbPin]);
    }
    if !keys.tmdb_read_access_token.is_empty() {
        written.push(Setting::TmdbReadAccessToken);
    }
    put_settings_to_use(ui, entered, &written);
    // Imported fields replace their pending values. Unrelated edits stay untouched.
    let rc = app();
    let st = rc.borrow();
    let settings = ui.global::<SettingsData>();
    if !keys.omdb_api_key.is_empty() {
        settings.set_pending_api_key(st.config.omdb_api_key.as_str().into());
    }
    if !keys.tvdb_api_key.is_empty() {
        settings.set_pending_tvdb_key(st.config.tvdb_api_key.as_str().into());
        settings.set_pending_tvdb_pin(st.config.tvdb_pin.as_str().into());
    }
    if !keys.tmdb_read_access_token.is_empty() {
        settings.set_pending_tmdb_token(st.config.tmdb_read_access_token.as_str().into());
    }
}

/// Unsaved settings live in the window until Save. A disk acknowledgement
/// cannot commit them, so return to Settings before allowing an exit.
pub(super) fn keep_pending_settings(ui: &MainWindow, st: &mut AppState) -> bool {
    let config = &st.config;
    let settings = ui.global::<SettingsData>();
    if !settings.get_shown()
        || (settings.get_pending_api_key().as_str() == config.omdb_api_key.as_str()
            && settings.get_pending_tvdb_key().as_str() == config.tvdb_api_key.as_str()
            && settings.get_pending_tvdb_pin().as_str() == config.tvdb_pin.as_str()
            && settings.get_pending_tmdb_token().as_str() == config.tmdb_read_access_token.as_str()
            && settings.get_pending_auto_scan() == config.auto_scan_on_startup
            && settings.get_pending_ignore_samples() == config.ignore_samples_and_trailers
            && settings.get_pending_dark_mode() == config.dark_mode
            && settings.get_pending_large_covers() == config.large_covers)
    {
        return false;
    }
    st.saving.close_when_saved = false;
    ui.global::<SavingData>()
        .set_warning(SharedString::default());
    set_status(
        ui,
        "You have unsaved settings. Choose Save or Cancel in Settings before closing.",
    );
    true
}

#[cfg(test)]
mod tests {
    use super::{super::session::Session, *};
    use crate::Core::models::LibraryEntry;
    use std::sync::{Arc, atomic::AtomicBool};

    /// Save in Settings, after `change` of what is in use.
    fn save(ui: &MainWindow, change: impl FnOnce(&mut EnteredSettings)) {
        let mut entered = {
            let rc = app();
            let config = &rc.borrow().config;
            EnteredSettings {
                omdb_api_key: config.omdb_api_key.clone(),
                tvdb_api_key: config.tvdb_api_key.clone(),
                tvdb_pin: config.tvdb_pin.clone(),
                tmdb_token: config.tmdb_read_access_token.clone(),
                auto_scan: config.auto_scan_on_startup,
                ignore_samples: config.ignore_samples_and_trailers,
                dark_mode: config.dark_mode,
                large_covers: config.large_covers,
            }
        };
        change(&mut entered);
        put_settings_to_use(ui, entered, &[]);
    }

    /// The save has reached the settings file.
    fn saved(ui: &MainWindow) {
        let config = {
            let rc = app();
            let mut st = rc.borrow_mut();
            let number = st.settings.pending.take().unwrap();
            st.settings.changes.written(number);
            st.config.clone()
        };
        use_settings(ui, config, None, true);
    }

    #[test]
    fn a_changed_filter_waits_for_a_running_search() {
        let session = Session::start("filter-search");
        let ui = &session.ui;
        let search = Arc::new(AtomicBool::new(false));
        app().borrow_mut().imdb.running = Some(search.clone());
        save(ui, |entered| {
            entered.ignore_samples = !entered.ignore_samples
        });
        let waits = "Rescan queued. It will start after the IMDb search and any match review.";
        {
            let rc = app();
            let st = rc.borrow();
            assert!(st.scan.active.is_none());
            assert!(st.scan.again);
            assert!(st.imdb.running.is_some());
            assert_eq!(st.notices, [waits]);
        }
        assert!(!search.load(Ordering::Relaxed));
        // The save's own message says what happens next.
        saved(ui);
        assert_eq!(ui.get_status_text(), format!("Settings saved. {waits}"));
        assert!(app().borrow().notices.is_empty());

        // The same change made in the file by someone else.
        let mut theirs = app().borrow().config.clone();
        theirs.ignore_samples_and_trailers = !theirs.ignore_samples_and_trailers;
        use_settings(ui, theirs, None, false);
        assert_eq!(
            ui.get_status_text(),
            "The settings file was changed: KinoChest now uses the settings in it. A rescan is \
             already queued for this library."
        );
        assert!(app().borrow().scan.active.is_none());

        // With no search in the way, the scan starts at once.
        app().borrow_mut().imdb.running = None;
        save(ui, |entered| {
            entered.ignore_samples = !entered.ignore_samples
        });
        assert!(app().borrow().scan.active.is_some());
        assert!(!app().borrow().scan.again);
    }

    #[test]
    fn a_changed_key_stops_only_the_search_that_uses_it() {
        let session = Session::start("key-search");
        let ui = &session.ui;
        type Change = fn(&mut EnteredSettings);
        let omdb: Change = |entered| entered.omdb_api_key.push('1');
        let tmdb: Change = |entered| entered.tmdb_token.push_str("eyJ.eyJ.x");
        let tvdb: Change = |entered| entered.tvdb_pin.push('1');
        // Which services the search asks, the key that changes, and whether the search stops.
        for (asks_omdb, asks_tmdb, change, stops) in [
            (false, false, omdb, false),
            (false, false, tmdb, false),
            (true, false, omdb, true),
            (true, false, tmdb, false),
            (true, true, tmdb, true),
            (true, true, tvdb, false),
        ] {
            let search = Arc::new(AtomicBool::new(false));
            {
                let rc = app();
                let mut st = rc.borrow_mut();
                st.scan.active = None;
                st.scan.again = false;
                st.imdb.start_as_if(search.clone(), asks_omdb, asks_tmdb);
            }
            set_status(ui, "");
            save(ui, change);
            let rc = app();
            let mut st = rc.borrow_mut();
            assert_eq!(search.load(Ordering::Relaxed), stops);
            assert_eq!(st.imdb.running.is_none(), stops);
            assert_eq!(st.scan.active.is_some(), stops);
            assert_eq!(st.scan.again, !stops);
            assert_eq!(st.notices.len(), usize::from(!stops));
            st.notices.clear();
            let said = ui.get_status_text();
            assert_eq!(said == imdb_search::KEY_CHANGED, stops, "{said}");
        }
    }

    #[test]
    fn tvdb_key_and_pin_stay_together_during_a_concurrent_save() {
        let make = |key: &str, pin: &str| AppConfig {
            tvdb_api_key: key.into(),
            tvdb_pin: pin.into(),
            ..AppConfig::default()
        };
        let before = make("original", "1111");
        let external = AppConfig {
            dark_mode: false,
            ..make("external", "2222")
        };
        for after in [
            make("original", "3333"),
            make("replacement", "1111"),
            make("original", ""),
        ] {
            let mut changes = SettingsChanges::default();
            record_settings_edits(&mut changes, &before, &after);
            let (seq, pending) = changes.save(&after);
            let written = pending.apply(&external);
            assert!(tvdb_pair(&written) == tvdb_pair(&after));
            assert!(!written.dark_mode);
            changes.written(seq);
            assert!(changes.is_empty());
        }
        let mut unrelated = SettingsChanges::default();
        let after = AppConfig {
            shelf_view: false,
            ..before.clone()
        };
        record_settings_edits(&mut unrelated, &before, &after);
        assert!(tvdb_pair(&unrelated.over(&after, &external)) == tvdb_pair(&external));
    }

    #[test]
    fn settings_conflicts_require_two_different_edits() {
        for previous in [false, true] {
            for pending in [false, true] {
                for incoming in [false, true] {
                    let mut value = pending;
                    assert!(!merge_pending_edit(
                        true,
                        previous,
                        pending,
                        incoming,
                        || value = incoming
                    ));
                    assert_eq!(
                        value,
                        if pending == previous {
                            incoming
                        } else {
                            pending
                        }
                    );
                }
            }
        }
        let old = ("one", "111");
        let typed = ("one", "222");
        let changed = ("two", "333");
        assert!(merge_pending_edit(true, old, typed, changed, || panic!(
            "lost pending edit"
        )));
        assert!(!merge_pending_edit(true, old, typed, typed, || panic!(
            "unneeded update"
        )));
        assert!(!merge_pending_edit(true, old, typed, old, || panic!(
            "lost pending edit"
        )));
        let mut value = typed;
        assert!(!merge_pending_edit(false, old, typed, changed, || value = changed));
        assert_eq!(value, changed);
    }

    #[test]
    fn settings_can_restore_the_open_library_while_another_load_is_pending() {
        let pending = Path::new("second");
        assert!(settings_replace_load(
            Some("second"),
            Some("first"),
            pending
        ));
        assert!(settings_replace_load(Some("second"), None, pending));
        assert!(!settings_replace_load(
            Some("first"),
            Some("first"),
            pending
        ));
        assert!(!settings_replace_load(
            Some("first"),
            Some("second"),
            pending
        ));
        assert!(!settings_replace_load(None, None, pending));
    }

    #[test]
    fn external_removal_cancels_only_the_affected_library() {
        let mut before = AppConfig::default();
        before.libraries.push(LibraryEntry {
            name: "Films".into(),
            path: "films".into(),
        });
        let mut after = AppConfig::default();
        let folder = Path::new("films");
        assert!(removed_from_settings(&before, &after, folder));
        assert!(!removed_from_settings(&before, &before, folder));
        assert!(!removed_from_settings(&before, &after, Path::new("new")));
        after.active_directory = Some("films".into());
        assert!(!removed_from_settings(&before, &after, folder));
        after.active_directory = Some("second".into());
        assert!(removed_from_settings(&before, &after, folder));
    }

    #[test]
    fn an_import_with_only_a_tmdb_api_key_does_not_reach_settings() {
        let reason = validated_import(axon_store::ImportedKeys {
            tmdb_read_access_token: "0123456789abcdef0123456789abcdef".into(),
            ..Default::default()
        })
        .unwrap_err();
        assert!(reason.contains("API Read Access Token"));
        assert!(!reason.contains("01234567"));
    }

    #[test]
    fn rejected_tmdb_credentials_stay_out_of_imported_and_pending_fields() {
        let (keys, notice) = validated_import(axon_store::ImportedKeys {
            omdb_api_key: "movie-key".into(),
            tmdb_read_access_token: "Bearer 0123456789abcdef0123456789abcdef".into(),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(keys.names(), ["OMDb"]);
        assert!(keys.tmdb_read_access_token.is_empty());
        assert!(notice.unwrap().contains("Skipped TMDB"));
    }
}
