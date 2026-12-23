mod changes;
mod files;
mod folders;
mod installed_settings;
mod keys;
mod layout;
mod preferences;
mod salvage;
#[cfg(test)]
mod tests;

use crate::Core::{
    media_identity,
    models::{AppConfig, LibraryEntry},
    update,
};
use changes::{
    LibraryState, SettingsSeen, remember_settings_text, settings_seen, settings_seen_in,
};
pub(crate) use changes::{Setting, SettingsChanges, SettingsPatch};
use files::{
    atomic_write, backup_unreadable_file, new_sibling, open_settings_file, read_axon_text,
    read_if_present, same_file_bytes, verify_revision, write_backup,
};
pub(crate) use files::{owns_sibling, read_axon_bytes, sync_parent};
use folders::keys_file_path;
pub(crate) use folders::{app_dir, app_folders};
#[cfg(test)]
use folders::{executable_directory, resolve_folders};
pub use installed_settings::{
    initialise_installed_settings, recover_installed_settings, replace_installed_settings,
};
pub(crate) use keys::{ImportedKeys, read_keys_from};
use keys::{KEY_SERVICES, KEYS_NODE, KeyField, has_keys, keys_text, parse_keys, with_all_keys};
#[cfg(test)]
pub(crate) use layout::document_text;
use layout::write_comment;
pub(crate) use layout::{
    DOCUMENT_HEADER, new_line, spelled, stored_time, unix_secs_of, utc_date_time, write_attributes,
    write_node,
};
#[cfg(test)]
use preferences::moment;
use preferences::{
    CONFIG_NODE, config_text, has_library_group, is_config_setting, mixed_settings_layout,
    normalize_libraries, parse_config, recovered_setting_value, set_config_setting, text_setting,
};
use salvage::{
    Salvage, parser_requires_preservation, protected_settings, repair_damaged, salvage_config,
    salvage_keys, unread_part, without_empty_settings,
};
#[cfg(test)]
use serde::Serialize;
use serde_axon::Value;
use serde_axon::value::NodeStyle;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub const CONFIG_AXN2_FILE: &str = "settings.axn2";

pub const KEYS_AXN2_FILE: &str = "keys.axn2";

/// `serde_axon` parser options with the Document Link and Graph profiles enabled, honouring
/// AXON 2026 header directives (`axon{require:[..]}`). `Options` is `Copy` and passed by value.
pub fn axon_parser_options() -> serde_axon::Options {
    serde_axon::Options {
        doc_link: true,
        graph: true,
        allow_header_profiles: true,
        ..serde_axon::Options::default()
    }
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn without_bom(text: &str) -> &str {
    text.strip_prefix('\u{feff}').unwrap_or(text)
}

/// Serde reads anchored values transparently. Apply the same rule before
/// inspecting paths, checking duplicates and decoding settings by hand.
/// A reference cannot be saved as an independent value without graph expansion.
fn stored_document(text: &str) -> serde_axon::Result<Value> {
    fn visit(value: &mut Value) -> serde_axon::Result<()> {
        while let Value::Anchor(anchor) = value {
            *value = std::mem::replace(&mut anchor.value, Value::Null);
        }
        match value {
            Value::Node(node) => {
                for (_, field) in &mut node.attributes {
                    visit(field)?;
                }
                for child in &mut node.children {
                    visit(child)?;
                }
            }
            Value::Map(fields) | Value::OrderedMap(fields) => {
                for (_, field) in fields {
                    visit(field)?;
                }
            }
            Value::List(items) | Value::Tuple(items) | Value::Set(items) => {
                for item in items {
                    visit(item)?;
                }
            }
            Value::Ref(_) => {
                return Err(serde_axon::Error::new(
                    serde_axon::Category::UnsupportedProfileFeature,
                    "cannot rewrite shared AXON values",
                    0,
                    0,
                ));
            }
            _ => {}
        }
        Ok(())
    }
    let mut value = serde_axon::from_str_value_with(text, axon_parser_options())?;
    if text.contains(['&', '*']) {
        visit(&mut value)?;
    }
    Ok(value)
}

/// Parse the original bytes first. The empty-field recovery tokenizer cannot
/// distinguish field names from text inside every AXON string syntax.
fn settings_document(text: &str) -> serde_axon::Result<Value> {
    let text = without_bom(text);
    let original = stored_document(text);
    if let Err(error) = &original
        && !parser_requires_preservation(error)
        && let Some(cut) = without_empty_settings(text)
    {
        return stored_document(&cut);
    }
    original
}

/// Why `err` stopped a file being read, as the user is told: what kind of fault, and where. Not
/// the parser's own words, which can quote a key written without its quotes.
pub(crate) fn parse_fault(err: &serde_axon::Error) -> String {
    if err.line > 0 {
        format!("{} at line {}", err.category().as_str(), err.line)
    } else {
        err.category().as_str().to_string()
    }
}

fn check_revision(path: &Path, expected: Option<&str>) -> Result<(), String> {
    verify_revision(path, expected.map(str::as_bytes))
        .map_err(|e| format!("Could not verify {}: {e}", path.display()))
}

fn verify_settings_revision(
    path: &Path,
    text: Option<&str>,
    recovered: Option<&Path>,
) -> Result<(), String> {
    if let Some(backup) = recovered {
        if !same_file_bytes(path, backup).map_err(|e| e.to_string())? {
            return Err(format!(
                "{} changed after its recovery copy was made; retry",
                path.display()
            ));
        }
        return Ok(());
    }
    check_revision(path, text)
}

/// Confirm the exact source revision immediately before each replacement.
/// An identical file may already have been committed by a previous attempt.
fn write_settings_revision(
    path: &Path,
    previous: Option<&str>,
    recovered: Option<&Path>,
    next: &str,
    verify_peer: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    let verify = || {
        verify_peer()?;
        verify_settings_revision(path, previous, recovered)
    };
    if previous == Some(next) {
        return verify();
    }
    atomic_write(path, next.as_bytes(), || verify().map_err(io::Error::other))
        .map_err(|e| format!("Failed to write {}: {e}", path.display()))
}

/// The two files a copy's settings are kept in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SettingsFile {
    /// Library and display preferences in settings.axn2.
    Config,
    /// `keys.axn2`: the keys.
    Keys,
}

impl SettingsFile {
    /// The file, named at the start of a sentence.
    fn label(self) -> &'static str {
        match self {
            SettingsFile::Config => "Settings file",
            SettingsFile::Keys => "Keys file",
        }
    }

    /// The file, named in a sentence.
    fn lower(self) -> &'static str {
        match self {
            SettingsFile::Config => "settings file",
            SettingsFile::Keys => "keys file",
        }
    }

    /// What is in use while the file cannot be read.
    fn instead(self) -> &'static str {
        match self {
            SettingsFile::Config => "defaults are in use",
            SettingsFile::Keys => "its keys are not in use",
        }
    }

    /// The file's text for a repair.
    fn text_for(self, config: &AppConfig) -> Result<String, String> {
        match self {
            SettingsFile::Config => config_text(config),
            SettingsFile::Keys => keys_text(config),
        }
    }

    /// The settings in the file's `text`, or why it does not parse, as the user is told.
    fn parse(self, text: &str) -> Result<AppConfig, String> {
        match self {
            SettingsFile::Config => parse_config(text),
            SettingsFile::Keys => parse_keys(text),
        }
    }

    /// What can be read of the file's `text` when it does not parse.
    fn salvage(self, text: &str) -> Option<Salvage> {
        match self {
            SettingsFile::Config => salvage_config(text),
            SettingsFile::Keys => salvage_keys(text),
        }
    }
}

/// Result of reading the settings file.
#[derive(Debug, Clone)]
pub struct ConfigLoad {
    pub config: AppConfig,
    pub path: PathBuf,
    /// There was no settings file yet (the first start): it is written at once, with the
    /// defaults.
    pub missing: bool,
    /// Something the user should know about (an unreadable settings file).
    pub notice: Option<String>,
    /// True when an existing settings file could not be read *or* backed up. Saving would then
    /// destroy it, so saves are refused for the rest of the session.
    pub read_only: bool,
}

pub fn load_app_config(app_dir: &Path) -> ConfigLoad {
    load_app_config_from(&app_dir.join(CONFIG_AXN2_FILE))
}

/// Read preferences from settings.axn2 and credentials from data/keys.axn2.
/// Back up damaged documents before attempting repair. Protect unreadable files
/// that cannot be backed up by making settings read-only.
pub fn load_app_config_from(path: &Path) -> ConfigLoad {
    let config = load_settings_file(path, SettingsFile::Config);
    if !config.missing
        && let Some(known) = settings_seen().get_mut(path)
    {
        known.libraries = Some(LibraryState::from_config(&config.config));
    }
    let keys = load_settings_file(&keys_file_path(path), SettingsFile::Keys);
    let read_only = config.read_only || keys.read_only;
    let settings = with_all_keys(config.config, &keys.config);
    let notices: Vec<String> = [config.notice, keys.notice].into_iter().flatten().collect();
    ConfigLoad {
        config: settings,
        path: path.to_path_buf(),
        missing: config.missing,
        notice: (!notices.is_empty()).then(|| notices.join(" ")),
        read_only,
    }
}

/// What one settings file held at startup.
struct FileLoad {
    /// Its settings, or what could be read of them; the defaults where there is nothing.
    config: AppConfig,
    missing: bool,
    notice: Option<String>,
    read_only: bool,
}

/// Reads one of the settings files at startup (see [`load_app_config_from`]).
fn load_settings_file(path: &Path, kind: SettingsFile) -> FileLoad {
    let mut load = FileLoad {
        config: AppConfig::default(),
        missing: false,
        notice: None,
        read_only: false,
    };
    let text = match read_axon_text(path) {
        Ok(text) => text,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            remember_settings_text(path, None);
            load.missing = true;
            return load;
        }
        Err(err) if err.kind() == io::ErrorKind::InvalidData => {
            remember_settings_text(path, None);
            if let Some(known) = settings_seen().get_mut(path) {
                known.unavailable = true;
                known.reported_read_error = Some(err.kind());
            }
            load.notice = Some(match backup_unreadable_file(path) {
                Ok(backup) => {
                    if let Some(known) = settings_seen().get_mut(path) {
                        known.invalid_backup = Some(backup.clone());
                    }
                    format!(
                        "{} is not UTF-8. The original was copied to {}. A save changing this file can replace the backed-up revision.",
                        path.display(),
                        backup.display()
                    )
                }
                Err(e) => format!(
                    "{} is not UTF-8 and could not be backed up ({e}). Correct or move the original to enable changes to that file.",
                    path.display()
                ),
            });
            return load;
        }
        Err(err) => {
            load.notice = Some(format!(
                "{} {} could not be read ({err}); {} and settings will not be saved this session.",
                kind.label(),
                path.display(),
                kind.instead()
            ));
            load.read_only = true;
            return load;
        }
    };
    match kind.parse(&text) {
        Ok(config) => {
            remember_settings_text(path, Some(text));
            load.config = config;
        }
        // What can be read of it is used, and written back so the file parses from now on.
        Err(reason) if protected_settings(kind, &text, &reason) => {
            remember_settings_text(path, Some(text.clone()));
            if let Some(known) = settings_seen().get_mut(path) {
                known.rejected = Some(text);
            }
            load.notice = Some(format!(
                "{} could not be parsed ({reason}); it is preserved. Correct or replace the file to enable saving.",
                path.display()
            ));
        }
        Err(reason) => {
            match kind.salvage(&text) {
                Some(salvage) => {
                    let repair = repair_damaged(path, kind, text.clone(), &reason, salvage, false);
                    load.config = repair.config;
                    load.notice = Some(repair.notice);
                    match repair.on_disk {
                        Some(on_disk) => remember_settings_text(path, Some(on_disk)),
                        None => {
                            remember_settings_text(path, Some(text));
                            load.read_only = true;
                            if let Some(notice) = &mut load.notice {
                                notice.push_str(" Settings will not be saved this session.");
                            }
                        }
                    }
                }
                // An unreadable file is remembered too: it is backed up here, and the next save
                // replaces it as the app's own.
                None => {
                    load.notice = Some(unreadable_config_notice(
                        path,
                        kind,
                        &reason,
                        &text,
                        &mut load.read_only,
                    ));
                    remember_settings_text(path, Some(text));
                }
            }
        }
    }
    load
}

const KEYS_REMOVED_NOTICE: &str = "keys.axn2 was removed. Its saved credentials have been cleared.";

const CONFIG_REMOVED_NOTICE: &str =
    "settings.axn2 was removed. Preferences have been reset and the library list retained.";

/// What became of a settings file since the app last read or wrote it.
pub enum ConfigCheck {
    /// Unchanged, not readable just now, or still the text already reported.
    Unchanged,
    /// Changed by someone else, into these settings: the ones to use from now on (with the
    /// app's changes not yet written made over them). With a notice when only part of the file
    /// could be read.
    Changed(AppConfig, Option<String>),
    /// Changed into something none of which can be read (why); it is left as it is.
    Unreadable(String),
}

/// Checks whether someone else changed `settings.axn2` (at `path`) or `keys.axn2` since the app
/// last read or wrote them (see [`ConfigCheck`]). The settings a change gives are both files' as
/// they are now. A file the app has never read is not checked.
pub fn check_app_config(path: &Path) -> ConfigCheck {
    let keys_path = keys_file_path(path);
    let mut seen = settings_seen();
    let config = check_settings_file(&mut seen, path, SettingsFile::Config);
    let keys = check_settings_file(&mut seen, &keys_path, SettingsFile::Keys);
    let named = |file: &Path, reason: String| {
        let name = file.file_name().map(|n| n.to_string_lossy().into_owned());
        format!("{}: {reason}", name.unwrap_or_default())
    };
    match (config, keys) {
        (FileCheck::Unchanged, FileCheck::Unchanged) => ConfigCheck::Unchanged,
        (FileCheck::Unreadable(reason), FileCheck::Unchanged) => {
            ConfigCheck::Unreadable(named(path, reason))
        }
        (FileCheck::Unchanged, FileCheck::Unreadable(reason)) => {
            ConfigCheck::Unreadable(named(&keys_path, reason))
        }
        (FileCheck::Unreadable(first), FileCheck::Unreadable(second)) => ConfigCheck::Unreadable(
            format!("{}; {}", named(path, first), named(&keys_path, second)),
        ),
        (config, keys) => {
            let mut notices = Vec::new();
            let mut settings_of = |check: FileCheck, file: &Path, kind: SettingsFile| match check {
                FileCheck::Changed(settings, notice) => {
                    notices.extend(notice);
                    Some(settings)
                }
                FileCheck::Unreadable(reason) => {
                    // The other file changed successfully. Report this rejection
                    // now because the next poll skips an already rejected revision.
                    notices.push(format!(
                        "{}. The previous values remain in use.",
                        named(file, reason)
                    ));
                    settings_seen_in(&seen, file, kind)
                }
                FileCheck::Unchanged => settings_seen_in(&seen, file, kind),
            };
            let config = settings_of(config, path, SettingsFile::Config).unwrap_or_default();
            let keys = settings_of(keys, &keys_path, SettingsFile::Keys).unwrap_or_default();
            let theirs = with_all_keys(config, &keys);
            ConfigCheck::Changed(theirs, (!notices.is_empty()).then(|| notices.join(" ")))
        }
    }
}

/// What became of one of the settings files since the app last read or wrote it.
enum FileCheck {
    Unchanged,
    Changed(AppConfig, Option<String>),
    Unreadable(String),
}

/// Checks one of the settings files (see [`check_app_config`]).
fn check_settings_file(
    seen: &mut BTreeMap<PathBuf, SettingsSeen>,
    path: &Path,
    kind: SettingsFile,
) -> FileCheck {
    let Some(known) = seen.get_mut(path) else {
        return FileCheck::Unchanged;
    };
    let was_present = known.text.is_some();
    let current = match read_if_present(path, was_present) {
        Ok(Some(text)) => text,
        Ok(None) if was_present && kind == SettingsFile::Keys => {
            *known = SettingsSeen {
                keys_removed: true,
                ..SettingsSeen::default()
            };
            return FileCheck::Changed(AppConfig::default(), Some(KEYS_REMOVED_NOTICE.into()));
        }
        Ok(None) if was_present => {
            let mut config = AppConfig::default();
            if let Some(libraries) = &known.libraries {
                libraries.restore(&mut config);
            }
            *known = SettingsSeen {
                libraries: Some(LibraryState::from_config(&config)),
                ..SettingsSeen::default()
            };
            return FileCheck::Changed(config, Some(CONFIG_REMOVED_NOTICE.into()));
        }
        Ok(None) => {
            known.unavailable = known.text.is_some();
            known.suspect = None;
            known.reported_read_error = None;
            return FileCheck::Unchanged;
        }
        Err(err) => {
            known.unavailable = true;
            known.suspect = None;
            if matches!(
                err.kind(),
                io::ErrorKind::InvalidData | io::ErrorKind::FileTooLarge
            ) && known.reported_read_error.replace(err.kind()) != Some(err.kind())
            {
                return FileCheck::Unreadable(err.to_string());
            }
            return FileCheck::Unchanged;
        }
    };
    let readable_again = std::mem::take(&mut known.unavailable);
    known.reported_read_error = None;
    if known.rejected.as_ref() == Some(&current) {
        known.suspect = None;
        return FileCheck::Unchanged;
    }
    if known.text.as_ref() == Some(&current)
        && known.suspect.is_none()
        && known.rejected.is_none()
        && !readable_again
    {
        return FileCheck::Unchanged;
    }
    match kind.parse(&current) {
        Ok(mut config) => {
            if kind == SettingsFile::Config
                && config.libraries.is_empty()
                && config.active_directory.is_none()
                && !has_library_group(&current)
                && let Some(libraries) = &known.libraries
            {
                libraries.restore(&mut config);
            }
            *known = SettingsSeen {
                text: Some(current),
                libraries: (kind == SettingsFile::Config)
                    .then(|| LibraryState::from_config(&config)),
                ..SettingsSeen::default()
            };
            FileCheck::Changed(config, None)
        }
        // Still there at the second check, so not a file caught half-copied.
        Err(reason) if known.suspect.as_ref() == Some(&current) => {
            known.suspect = None;
            if protected_settings(kind, &current, &reason) {
                known.rejected = Some(current);
                return FileCheck::Unreadable(reason);
            }
            match kind.salvage(&current) {
                Some(mut salvage) => {
                    if kind == SettingsFile::Config
                        && salvage.config.libraries.is_empty()
                        && salvage.config.active_directory.is_none()
                        && !has_library_group(&current)
                        && let Some(libraries) = &known.libraries
                    {
                        libraries.restore(&mut salvage.config);
                    }
                    let repair =
                        repair_damaged(path, kind, current.clone(), &reason, salvage, true);
                    match repair.on_disk {
                        Some(on_disk) => {
                            *known = SettingsSeen {
                                text: Some(on_disk),
                                libraries: (kind == SettingsFile::Config)
                                    .then(|| LibraryState::from_config(&repair.config)),
                                ..SettingsSeen::default()
                            };
                        }
                        None => known.rejected = Some(current),
                    }
                    FileCheck::Changed(repair.config, Some(repair.notice))
                }
                None => {
                    known.rejected = Some(current);
                    FileCheck::Unreadable(reason)
                }
            }
        }
        Err(_) => {
            known.suspect = Some(current);
            FileCheck::Unchanged
        }
    }
}

/// Writes settings as another copy of the app would, past the record of what this one wrote:
/// `settings.axn2` at `path`, and `keys.axn2` beside it when there are keys.
#[cfg(test)]
pub fn save_app_config_unchecked_for_test(config: &AppConfig, path: &Path) {
    fs::write(path, config_text(config).unwrap()).unwrap();
    if has_keys(config) {
        fs::create_dir_all(path.with_file_name("data")).unwrap();
        fs::write(keys_file_path(path), keys_text(config).unwrap()).unwrap();
    }
}

fn unreadable_config_notice(
    path: &Path,
    kind: SettingsFile,
    reason: &str,
    damaged: &str,
    read_only: &mut bool,
) -> String {
    match write_backup(path, "unreadable", damaged.as_bytes()) {
        Ok(backup) => format!(
            "{} {} could not be parsed ({reason}); a copy was saved as {} and {}.",
            kind.label(),
            path.display(),
            backup.display(),
            kind.instead()
        ),
        Err(err) => {
            *read_only = true;
            format!(
                "{} {} could not be parsed ({reason}) or backed up ({err}); {} and settings will not be saved this session.",
                kind.label(),
                path.display(),
                kind.instead()
            )
        }
    }
}

/// A settings save that went through.
pub struct SavedSettings {
    /// The settings in the files now: the app's changes made over what the files held.
    pub config: AppConfig,
    /// A file held settings someone else wrote since the app last read or wrote it (copied in
    /// from another copy of KinoChest, or edited while the app ran); what the app did not change
    /// of them was kept. Only the tests ask: the app compares the settings themselves.
    #[cfg_attr(not(test), allow(dead_code))]
    pub found_changed: bool,
    /// Something the user should know about: what of the file could not be read, or that none of
    /// it could, and where the original was copied.
    pub notice: Option<String>,
}

impl fmt::Debug for SavedSettings {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // The settings hold the keys.
        f.write_str("SavedSettings(..)")
    }
}

/// How often a save reads a settings file that does not parse, or cannot be read just now, before
/// it takes the file as it is: a file being copied in can be caught half-written, or held open by
/// whatever is writing it.
const SETTINGS_READ_ATTEMPTS: u32 = 5;

/// The pause between those reads.
const SETTINGS_READ_PAUSE: Duration = Duration::from_millis(200);

/// Reads one of the settings files (`kind`, at `path`) for a save (see
/// [`SETTINGS_READ_ATTEMPTS`]).
fn read_settings_for_save(
    path: &Path,
    kind: SettingsFile,
    confirm_removal: bool,
) -> io::Result<Option<String>> {
    let mut attempt = 1;
    loop {
        let read = read_if_present(path, confirm_removal);
        let settled = match &read {
            Ok(Some(text)) => kind.parse(text).is_ok(),
            Ok(None) => true,
            Err(_) => false,
        };
        if settled || attempt == SETTINGS_READ_ATTEMPTS {
            return read;
        }
        attempt += 1;
        thread::sleep(SETTINGS_READ_PAUSE);
    }
}

/// What a save reads of one of the settings files that is there.
struct ReadForSave {
    /// Its settings, or what can be read of them; `None` when none of it can be read (it was
    /// copied aside, and the settings in use are written over it).
    config: Option<AppConfig>,
    notice: Option<String>,
}

/// Reads one of the settings files for a save. A file that can only be read in part is copied
/// aside, and what can be read of it is kept; one none of which can be read is copied aside. A
/// file that cannot be copied aside stops the save, so it is left as it is.
fn read_for_save(path: &Path, kind: SettingsFile, text: &str) -> Result<ReadForSave, String> {
    let reason = match kind.parse(text) {
        Ok(theirs) => {
            return Ok(ReadForSave {
                config: Some(theirs),
                notice: None,
            });
        }
        Err(reason) if protected_settings(kind, text, &reason) => {
            return Err(format!(
                "{} is preserved ({reason}); correct or replace it before saving",
                path.display()
            ));
        }
        Err(reason) => reason,
    };
    match kind.salvage(text) {
        // What can be read of it is kept, as when a check finds it.
        Some(salvage) => {
            let backup = write_backup(path, "unreadable", text.as_bytes()).map_err(|e| {
                format!(
                    "{} cannot be read in full ({reason}) and could not be copied aside ({e}), \
                     so it was left as it is",
                    path.display()
                )
            })?;
            let (what, in_use, rewritten) = unread_part(&salvage, &reason);
            Ok(ReadForSave {
                config: Some(salvage.config),
                notice: Some(format!(
                    "The {} was changed, but KinoChest cannot read {what}. {in_use}, and \
                     {rewritten}; the original was saved as {}.",
                    kind.lower(),
                    backup.display()
                )),
            })
        }
        None => {
            let backup = write_backup(path, "unreadable", text.as_bytes()).map_err(|e| {
                format!(
                    "{} was changed into something that cannot be read ({reason}) and could not \
                     be backed up ({e}), so it was left as it is",
                    path.display()
                )
            })?;
            Ok(ReadForSave {
                config: None,
                notice: Some(format!(
                    "{} {} had been changed into something KinoChest cannot read ({reason}); a \
                     copy was saved as {} and the settings in use were written.",
                    kind.label(),
                    path.display(),
                    backup.display()
                )),
            })
        }
    }
}

/// Merge app edits into the latest settings and key documents. Write credentials
/// only to keys.axn2. Back up damaged documents before replacing them.
pub fn save_app_config(patch: &SettingsPatch, path: &Path) -> Result<SavedSettings, String> {
    save_settings_pair(patch, path, || {})
}

fn save_settings_pair(
    patch: &SettingsPatch,
    path: &Path,
    before_preferences: impl FnOnce(),
) -> Result<SavedSettings, String> {
    let keys_path = keys_file_path(path);
    let mut seen = settings_seen();
    // A previous queued save may have finished before this one starts.
    // Replaying its edits could overwrite a newer external revision.
    // Each document advances only after its own revision is committed.
    let first = patch.disk_next.load(Ordering::Relaxed);
    let first_key = patch.keys_next.load(Ordering::Relaxed);
    let had_keys_file = seen
        .get(&keys_path)
        .is_some_and(|known| known.text.is_some());
    let had_config_file = seen.get(path).is_some_and(|known| known.text.is_some());
    let previously_removed = seen.get(&keys_path).is_some_and(|known| known.keys_removed);
    let mut read = |file: &Path,
                    kind: SettingsFile,
                    changed: bool|
     -> Result<(Option<String>, bool, Option<PathBuf>), String> {
        let was_present = if kind == SettingsFile::Keys {
            had_keys_file
        } else {
            had_config_file
        };
        match read_settings_for_save(file, kind, was_present) {
            Ok(text) => Ok((text, false, None)),
            Err(err) if err.kind() == io::ErrorKind::InvalidData && !changed => {
                Ok((None, true, None))
            }
            Err(err) if err.kind() == io::ErrorKind::InvalidData => {
                let known = seen.entry(file.to_path_buf()).or_default();
                let backup = match known.invalid_backup.as_deref() {
                    Some(backup) if same_file_bytes(file, backup).unwrap_or(false) => {
                        backup.to_owned()
                    }
                    _ => {
                        // Check the current bytes again: a valid revision arriving after the failed read must be parsed.
                        if !matches!(read_axon_text(file), Err(ref err) if err.kind() == io::ErrorKind::InvalidData)
                        {
                            return Err(format!(
                                "{} changed during recovery; retry",
                                file.display()
                            ));
                        }
                        let path = backup_unreadable_file(file)
                            .map_err(|e| format!("Could not back up {}: {e}", file.display()))?;
                        if !matches!(read_axon_text(&path), Err(ref err) if err.kind() == io::ErrorKind::InvalidData)
                        {
                            return Err(format!(
                                "{} changed during recovery; retry",
                                file.display()
                            ));
                        }
                        known.invalid_backup = Some(path.clone());
                        path
                    }
                };
                Ok((None, false, Some(backup)))
            }
            Err(err) => Err(format!("Failed to read {}: {err}", file.display())),
        }
    };
    let (current, keep_config, recover_config) = read(
        path,
        SettingsFile::Config,
        patch.libraries.iter().any(|(number, _)| *number >= first)
            || patch
                .settings
                .iter()
                .any(|(s, &number)| number >= first && !s.is_credential()),
    )?;
    let (current_keys, keep_keys, recover_keys) = read(
        &keys_path,
        SettingsFile::Keys,
        patch
            .settings
            .iter()
            .any(|(s, &number)| number >= first_key && s.is_credential()),
    )?;
    let changed_since_seen = |file: &Path, text: &Option<String>| {
        text.is_some() && seen.get(file).and_then(|known| known.text.as_ref()) != text.as_ref()
    };
    let config_changed = changed_since_seen(path, &current);
    let keys_changed = changed_since_seen(&keys_path, &current_keys);
    let keys_missing = current_keys.is_none() && !keep_keys && recover_keys.is_none();
    let keys_removed = keys_missing && (had_keys_file || previously_removed);
    let mut notices = Vec::new();
    for backup in [&recover_config, &recover_keys].into_iter().flatten() {
        notices.push(format!(
            "The previous non-UTF-8 revision is kept at {}.",
            backup.display()
        ));
    }
    let mut found_changed = keys_missing && had_keys_file;
    if found_changed {
        notices.push(KEYS_REMOVED_NOTICE.to_owned());
    }
    let prior_libraries = seen.get(path).and_then(|known| known.libraries.as_ref());
    let config_removed = current.is_none()
        && !keep_config
        && recover_config.is_none()
        && (had_config_file || prior_libraries.is_some());
    if config_removed && had_config_file {
        notices.push(CONFIG_REMOVED_NOTICE.to_owned());
        found_changed = true;
    }
    let config_part = match &current {
        Some(text) => {
            let read = read_for_save(path, SettingsFile::Config, text)?;
            notices.extend(read.notice);
            found_changed |= config_changed && read.config.is_some();
            read.config
        }
        None if config_removed => Some(AppConfig::default()),
        None => None,
    };
    // A queued snapshot can predate a confirmed removal. Even an unreadable
    // replacement must not bring the removed credentials back.
    let fallback_keys = || {
        if previously_removed {
            AppConfig::default()
        } else if had_keys_file {
            // The queue may still hold the previous credentials after a
            // successful poll or save cleared or replaced them. Recover the
            // last accepted version, then apply only pending key edits.
            settings_seen_in(&seen, &keys_path, SettingsFile::Keys).unwrap_or_default()
        } else {
            patch.in_use.clone()
        }
    };
    let keys_part = match &current_keys {
        Some(text) => {
            let read = read_for_save(&keys_path, SettingsFile::Keys, text)?;
            notices.extend(read.notice);
            found_changed |= keys_changed && read.config.is_some();
            Some(read.config.unwrap_or_else(fallback_keys))
        }
        None if keep_keys || recover_keys.is_some() => Some(fallback_keys()),
        // Missing preferences may also fall back to an older snapshot. Clear its
        // credentials before applying the user's explicitly pending edits.
        None if keys_removed => Some(AppConfig::default()),
        None => None,
    };
    let mut config = config_part.unwrap_or_else(|| patch.in_use.clone());
    if config.libraries.is_empty()
        && config.active_directory.is_none()
        && (config_removed
            || current
                .as_deref()
                .is_some_and(|text| !has_library_group(text)))
        && let Some(libraries) = prior_libraries
    {
        libraries.restore(&mut config);
    }
    let theirs = match keys_part {
        Some(keys) => with_all_keys(config, &keys),
        None => config,
    };
    let saved = SavedSettings {
        config: patch.apply_from(&theirs, first, first_key),
        found_changed,
        notice: (!notices.is_empty()).then(|| notices.join(" ")),
    };
    // Prepare and read back all proposed documents before the first replacement.
    let config_on_disk = (!keep_config)
        .then(|| config_text(&saved.config))
        .transpose()?;
    let write_keys =
        !keep_keys && (current_keys.is_some() || recover_keys.is_some() || has_keys(&saved.config));
    let keys_on_disk = write_keys.then(|| keys_text(&saved.config)).transpose()?;
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)
            .map_err(|e| format!("Could not create {}: {e}", parent.display()))?;
    }
    if write_keys {
        let data = path.with_file_name("data");
        update::ensure_data(&data)
            .map_err(|e| format!("Could not prepare {}: {e}", data.display()))?;
    }
    // The keys first: should writing the settings file then fail, the keys are not lost.
    if !keep_config {
        verify_settings_revision(path, current.as_deref(), recover_config.as_deref())?;
    }
    if !keep_keys {
        verify_settings_revision(&keys_path, current_keys.as_deref(), recover_keys.as_deref())?;
    }
    if let Some(keys) = &keys_on_disk {
        write_settings_revision(
            &keys_path,
            current_keys.as_deref(),
            recover_keys.as_deref(),
            keys,
            || {
                if keep_config {
                    return Ok(());
                }
                verify_settings_revision(path, current.as_deref(), recover_config.as_deref())
            },
        )?;
    }
    before_preferences();
    let preferences = if let Some(text) = &config_on_disk {
        write_settings_revision(
            path,
            current.as_deref(),
            recover_config.as_deref(),
            text,
            || {
                if keep_keys {
                    return Ok(());
                }
                check_revision(&keys_path, keys_on_disk.as_deref())
            },
        )
    } else {
        Ok(())
    };
    // A retry must merge against any newer key edits, even when this pair
    // received no UI acknowledgement because the preferences write failed.
    if !keep_keys {
        patch
            .keys_next
            .fetch_max(patch.number + 1, Ordering::Relaxed);
        seen.insert(
            keys_path,
            SettingsSeen {
                keys_removed: keys_removed && keys_on_disk.is_none(),
                text: keys_on_disk,
                unavailable: preferences.is_err(),
                ..SettingsSeen::default()
            },
        );
    }
    preferences?;
    if !keep_config {
        seen.insert(
            path.to_path_buf(),
            SettingsSeen {
                text: config_on_disk,
                libraries: Some(LibraryState::from_config(&saved.config)),
                ..SettingsSeen::default()
            },
        );
    }
    patch
        .disk_next
        .fetch_max(patch.number + 1, Ordering::Relaxed);
    Ok(saved)
}

/// A picker may supply an ordinary path while canonicalize adds a verbatim
/// prefix. Drop that prefix only when Win32 would resolve the same components.
#[cfg(any(windows, test))]
pub(crate) fn windows_folder_key(path: &str) -> String {
    use crate::Core::models::ordinary_windows_component as ordinary;
    let normal = if let Some(tail) = path.strip_prefix(r"\\?\") {
        if tail
            .get(..4)
            .is_some_and(|s| s.eq_ignore_ascii_case(r"UNC\"))
        {
            let share = tail[4..].strip_suffix('\\').unwrap_or(&tail[4..]);
            if !share.contains('\\') || !share.split('\\').all(ordinary) {
                return path.to_owned();
            }
            format!(r"\\{share}")
        } else if matches!(tail.as_bytes(), [drive, b':', b'\\', ..] if drive.is_ascii_alphabetic())
        {
            let rest = &tail[3..];
            if !rest.is_empty()
                && !rest
                    .strip_suffix('\\')
                    .unwrap_or(rest)
                    .split('\\')
                    .all(ordinary)
            {
                return path.to_owned();
            }
            tail.to_owned()
        } else {
            return path.to_owned();
        }
    } else {
        path.replace('/', "\\")
    };
    let folded = normal.to_lowercase();
    let trimmed = folded.trim_end_matches('\\');
    if trimmed.is_empty() || trimmed.ends_with(':') {
        folded
    } else {
        trimmed.to_owned()
    }
}

/// Use the same lexical identity for the file, queued work and unsaved snapshots.
/// Path comparisons ignore ordinary trailing separators but keep roots distinct
/// from relative paths. Never fold invalid Unicode into a replacement character.
pub(crate) fn catalog_folder_key(folder: &Path) -> PathBuf {
    #[cfg(windows)]
    if let Some(text) = folder.to_str() {
        return PathBuf::from(windows_folder_key(text));
    }
    folder.to_path_buf()
}

fn library_key(root: &str) -> PathBuf {
    catalog_folder_key(Path::new(root))
}
