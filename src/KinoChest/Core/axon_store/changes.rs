//! What KinoChest changed since the settings were read. A save writes that, and keeps the rest of
//! the file.
use super::*;

/// A setting the app changes, other than the list of libraries (see [`LibraryChange`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Setting {
    OmdbApiKey,
    OmdbKeyAdded,
    ActiveDirectory,
    AutoScanOnStartup,
    IgnoreSamplesAndTrailers,
    ShelfView,
    DarkMode,
    LargeCovers,
    TvdbApiKey,
    TvdbPin,
    TvdbKeyAdded,
    TmdbReadAccessToken,
    TmdbTokenAdded,
}

impl Setting {
    pub(super) fn is_credential(self) -> bool {
        matches!(
            self,
            Self::OmdbApiKey | Self::TmdbReadAccessToken | Self::TvdbApiKey | Self::TvdbPin
        )
    }

    /// Every setting.
    const ALL: [Setting; 13] = [
        Setting::OmdbApiKey,
        Setting::OmdbKeyAdded,
        Setting::ActiveDirectory,
        Setting::AutoScanOnStartup,
        Setting::IgnoreSamplesAndTrailers,
        Setting::ShelfView,
        Setting::DarkMode,
        Setting::LargeCovers,
        Setting::TvdbApiKey,
        Setting::TvdbPin,
        Setting::TvdbKeyAdded,
        Setting::TmdbReadAccessToken,
        Setting::TmdbTokenAdded,
    ];

    /// Sets this setting in `to` to its value in `from`.
    fn copy(self, from: &AppConfig, to: &mut AppConfig) {
        match self {
            Setting::OmdbApiKey => to.omdb_api_key.clone_from(&from.omdb_api_key),
            Setting::OmdbKeyAdded => to.omdb_key_added_unix_secs = from.omdb_key_added_unix_secs,
            Setting::ActiveDirectory => to.active_directory.clone_from(&from.active_directory),
            Setting::AutoScanOnStartup => to.auto_scan_on_startup = from.auto_scan_on_startup,
            Setting::IgnoreSamplesAndTrailers => {
                to.ignore_samples_and_trailers = from.ignore_samples_and_trailers;
            }
            Setting::ShelfView => to.shelf_view = from.shelf_view,
            Setting::DarkMode => to.dark_mode = from.dark_mode,
            Setting::LargeCovers => to.large_covers = from.large_covers,
            Setting::TvdbApiKey => to.tvdb_api_key.clone_from(&from.tvdb_api_key),
            Setting::TvdbPin => to.tvdb_pin.clone_from(&from.tvdb_pin),
            Setting::TvdbKeyAdded => to.tvdb_key_added_unix_secs = from.tvdb_key_added_unix_secs,
            Setting::TmdbReadAccessToken => {
                to.tmdb_read_access_token
                    .clone_from(&from.tmdb_read_access_token);
            }
            Setting::TmdbTokenAdded => {
                to.tmdb_token_added_unix_secs = from.tmdb_token_added_unix_secs;
            }
        }
    }
}

/// A library added to the sidebar, or removed from it (by its folder).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LibraryChange {
    Added(LibraryEntry),
    Removed(String),
}

/// The changes the app made to its settings that it has not yet seen written to the settings
/// file. A save writes these over whatever the file holds at that moment, and nothing else: a
/// setting the app did not change keeps the value in the file. So keys copied into the file while
/// the app runs (from another copy of KinoChest, or typed in by hand) are never written over with
/// the app's older settings, whichever comes first of the save and the check that reads them.
#[derive(Default)]
pub struct SettingsChanges {
    /// Each setting changed, with the number of the first save that writes its value.
    settings: BTreeMap<Setting, u64>,
    /// The libraries added and removed, in order, each with the number of the first save that
    /// writes it.
    libraries: Vec<(u64, LibraryChange)>,
    /// The number the next save gets.
    next_save: u64,
    /// The first save still outstanding on disk. The UI may not yet have
    /// received the acknowledgement when it queues an unrelated change.
    disk_next: Arc<AtomicU64>,
    /// The keys file can commit even when the following preferences write fails.
    keys_next: Arc<AtomicU64>,
}

impl SettingsChanges {
    /// `setting` was changed in the settings in use.
    pub fn changed(&mut self, setting: Setting) {
        self.settings.insert(setting, self.next_save);
    }

    /// The settings in use went from `before` to `after` (the libraries aside): each setting
    /// whose value is not the same is changed.
    pub fn changed_from(&mut self, before: &AppConfig, after: &AppConfig) {
        for setting in Setting::ALL {
            let mut moved = before.clone();
            setting.copy(after, &mut moved);
            if moved != *before {
                self.changed(setting);
            }
        }
    }

    pub fn library_added(&mut self, library: LibraryEntry) {
        self.libraries
            .push((self.next_save, LibraryChange::Added(library)));
    }

    pub fn library_removed(&mut self, path: &str) {
        self.libraries
            .push((self.next_save, LibraryChange::Removed(path.to_string())));
    }

    /// True when every change has been written.
    pub fn is_empty(&self) -> bool {
        self.settings.is_empty() && self.libraries.is_empty()
    }

    /// What a save writes: every change not yet written, with its value in `in_use` (the
    /// settings in use). Returns the save's number, for [`SettingsChanges::written`].
    pub fn save(&mut self, in_use: &AppConfig) -> (u64, SettingsPatch) {
        let number = self.next_save;
        let patch = self.patch(in_use);
        self.next_save += 1;
        (number, patch)
    }

    /// The save numbered `number` was written. Every save writes all the changes made before it,
    /// so those are written now, an earlier save's that failed included.
    pub fn written(&mut self, number: u64) {
        self.settings.retain(|_, first| *first > number);
        self.libraries.retain(|(first, _)| *first > number);
    }

    /// A failed preferences write may follow a committed keys file. Stop
    /// overlaying those credentials on external edits. A later save may already
    /// be on disk, but this acknowledgement cannot retire that save's edits.
    pub fn save_failed(&mut self, number: u64) {
        let first_key = self.keys_next.load(Ordering::Relaxed);
        self.settings.retain(|setting, first| {
            !setting.is_credential() || *first > number || *first >= first_key
        });
    }

    /// The settings to use when the settings file holds `theirs`: theirs, with the changes not
    /// yet written made over them (values from `in_use`).
    pub fn over(&self, in_use: &AppConfig, theirs: &AppConfig) -> AppConfig {
        self.patch(in_use).apply(theirs)
    }

    fn patch(&self, in_use: &AppConfig) -> SettingsPatch {
        SettingsPatch {
            in_use: in_use.clone(),
            settings: self.settings.clone(),
            libraries: self.libraries.clone(),
            number: self.next_save,
            disk_next: Arc::clone(&self.disk_next),
            keys_next: Arc::clone(&self.keys_next),
        }
    }
}

/// What a settings save writes over the settings file: the settings the app changed, with their
/// values in the settings in use, and the libraries it added or removed. (No `Debug`: it carries
/// the keys.)
#[derive(Clone)]
pub struct SettingsPatch {
    /// The settings in use, whole: written as they are where there is no settings file.
    pub(super) in_use: AppConfig,
    pub(super) settings: BTreeMap<Setting, u64>,
    pub(super) libraries: Vec<(u64, LibraryChange)>,
    pub(super) number: u64,
    pub(super) disk_next: Arc<AtomicU64>,
    pub(super) keys_next: Arc<AtomicU64>,
}

impl SettingsPatch {
    /// `theirs`, with these changes made over it.
    pub fn apply(&self, theirs: &AppConfig) -> AppConfig {
        self.apply_from(theirs, 0, 0)
    }

    pub(super) fn apply_from(&self, theirs: &AppConfig, first: u64, first_key: u64) -> AppConfig {
        let mut config = theirs.clone();
        for (setting, &number) in &self.settings {
            let pending = if setting.is_credential() {
                first_key
            } else {
                first
            };
            // Apply selections only after external and local lists are merged.
            if number >= pending && *setting != Setting::ActiveDirectory {
                setting.copy(&self.in_use, &mut config);
            }
        }
        let mut removed_selected = false;
        let mut removed_any = false;
        for (number, change) in &self.libraries {
            if *number < first {
                continue;
            }
            match change {
                LibraryChange::Added(library) => {
                    let key = library_key(&library.path);
                    if !config.libraries.iter().any(|l| library_key(&l.path) == key) {
                        config.libraries.push(library.clone());
                    }
                }
                LibraryChange::Removed(path) => {
                    removed_any = true;
                    let key = library_key(path);
                    config.libraries.retain(|l| library_key(&l.path) != key);
                    if config
                        .active_directory
                        .as_deref()
                        .is_some_and(|p| library_key(p) == key)
                    {
                        config.active_directory = None;
                        removed_selected = true;
                    }
                }
            }
        }
        // A pending switch must not revive a removed path. Keep a different
        // selection made externally when a sidebar item is removed.
        let selection_changed = self
            .settings
            .get(&Setting::ActiveDirectory)
            .is_some_and(|n| *n >= first);
        if removed_selected || selection_changed {
            match self.in_use.active_directory.as_deref() {
                Some(active)
                    if config
                        .libraries
                        .iter()
                        .any(|entry| library_key(&entry.path) == library_key(active)) =>
                {
                    config.active_directory = Some(active.to_owned());
                }
                None if !removed_any => config.active_directory = None,
                _ => {}
            }
        }
        normalize_libraries(&mut config);
        config
    }
}

/// What the app last read from or wrote to a settings file, so a file changed by someone else
/// (settings copied in from another copy of KinoChest, or edited while the app runs) is told
/// apart from the app's own writes and its settings are read.
#[derive(Default)]
pub(super) struct SettingsSeen {
    /// The text last read or written; `None` when there was no file.
    pub(super) text: Option<String>,
    /// Effective list when an external preferences file omits the library group.
    pub(super) libraries: Option<LibraryState>,
    /// A queued save may still carry credentials from before the file was removed.
    pub(super) keys_removed: bool,
    /// Text found unreadable once: reported if it is still there at the next check, as a file
    /// can be caught half-copied.
    pub(super) suspect: Option<String>,
    /// Text reported as unreadable, so it is reported once.
    pub(super) rejected: Option<String>,
    /// A byte-exact copy against which a later deliberate replacement is verified.
    pub(super) invalid_backup: Option<PathBuf>,
    /// Check a file again after a temporary read failure.
    pub(super) unavailable: bool,
    /// Avoid repeating the same read failure on every poll. Parsing never sees these errors.
    pub(super) reported_read_error: Option<io::ErrorKind>,
}

#[derive(Clone)]
pub(super) struct LibraryState {
    entries: Vec<LibraryEntry>,
    open: Option<String>,
}

impl LibraryState {
    pub(super) fn from_config(config: &AppConfig) -> Self {
        Self {
            entries: config.libraries.clone(),
            open: config.active_directory.clone(),
        }
    }

    pub(super) fn restore(&self, config: &mut AppConfig) {
        config.libraries.clone_from(&self.entries);
        config.active_directory.clone_from(&self.open);
    }
}

static SETTINGS_SEEN: Mutex<BTreeMap<PathBuf, SettingsSeen>> = Mutex::new(BTreeMap::new());

pub(super) fn settings_seen() -> MutexGuard<'static, BTreeMap<PathBuf, SettingsSeen>> {
    SETTINGS_SEEN.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(super) fn remember_settings_text(path: &Path, text: Option<String>) {
    settings_seen().insert(
        path.to_path_buf(),
        SettingsSeen {
            text,
            ..SettingsSeen::default()
        },
    );
}

/// The last known settings, including libraries retained across a preferences-only update.
pub(super) fn settings_seen_in(
    seen: &BTreeMap<PathBuf, SettingsSeen>,
    path: &Path,
    kind: SettingsFile,
) -> Option<AppConfig> {
    let known = seen.get(path)?;
    let mut config = match known.text.as_deref() {
        Some(text) => match kind.parse(text) {
            Ok(config) => Some(config),
            Err(reason) if !protected_settings(kind, text, &reason) => {
                kind.salvage(text).map(|salvage| salvage.config)
            }
            Err(_) => None,
        }?,
        None => AppConfig::default(),
    };
    if let Some(libraries) = &known.libraries {
        libraries.restore(&mut config);
    }
    Some(config)
}
