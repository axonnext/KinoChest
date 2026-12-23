use crate::Core::{
    axon_store::{self, CONFIG_AXN2_FILE},
    help, resources,
};
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

/// Preserve personal files separately from the program and Help files.
/// Backups include the catalogue folder and any standalone data files.
const PERSONAL: [&str; 2] = [axon_store::KEYS_AXN2_FILE, "media_catalog.axn2"];

pub(crate) fn update_question(target: &Path) -> String {
    format!(
        "Back up and update {} to {}? Close KinoChest first. Your settings, keys and catalogue will be kept.",
        target.display(),
        crate::Core::APP_VERSION
    )
}

const REFERENCE_FILES: &[(&str, &[u8])] = &[
    ("KinoChest-GPLv3.txt", include_bytes!("../../../../LICENSE")),
    (
        "THIRD-PARTY-NOTICES.txt",
        include_bytes!("../../../../THIRD-PARTY-NOTICES.txt"),
    ),
    (
        "resources/region-codes.axn2",
        include_bytes!("../../../../resources/region-codes.axn2"),
    ),
    (
        "resources/LICENSE-UNICODE.txt",
        include_bytes!("../../../../resources/LICENSE-UNICODE.txt"),
    ),
];

fn program_files() -> impl Iterator<Item = &'static str> {
    REFERENCE_FILES
        .iter()
        .map(|&(name, _)| name)
        .chain(help::files().map(|(name, _)| name))
        .chain(["kinochest.exe"])
}

// Keep the working buffer independent of the file size and check one byte
// beyond the expected end. A short read alone does not mean end of file.
fn matches_bytes(mut file: impl Read, mut expected: &[u8]) -> io::Result<bool> {
    let mut buffer = [0_u8; 16 * 1024];
    loop {
        let size = buffer.len().min(expected.len().saturating_add(1));
        match file.read(&mut buffer[..size]) {
            Ok(0) => return Ok(expected.is_empty()),
            Ok(n) => match expected.strip_prefix(&buffer[..n]) {
                Some(rest) => expected = rest,
                None => return Ok(false),
            },
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
}

pub(super) fn matches_files<'a>(
    root: &Path,
    files: impl IntoIterator<Item = (&'a str, &'a [u8])>,
) -> io::Result<bool> {
    let check = |&(name, expected): &(&str, &[u8])| {
        let path = root.join(name);
        if !present(&path, false)? {
            return Ok(false);
        }
        let file = File::open(path)?;
        #[cfg(any(unix, windows))]
        if !crate::Core::media_identity::single_link(&file)? {
            return Ok(false);
        }
        matches_bytes(file, expected)
    };
    // Small resource sets need no drive probe. For
    // Help, check the first entry before scheduling a whole window.
    let mut files = files.into_iter();
    if let Some(first) = files.next()
        && !check(&first)?
    {
        return Ok(false);
    }
    if files.size_hint().1.is_some_and(|n| n < 32) {
        for item in files {
            if !check(&item)? {
                return Ok(false);
            }
        }
        return Ok(true);
    }
    let files: Vec<_> = files.collect();
    let limit = resources::io_limit(root);
    let cancel = AtomicBool::new(false);
    for result in crate::Core::parallel::ordered(&files, limit, &cancel, &check) {
        if !result? {
            return Ok(false);
        }
    }
    Ok(true)
}

fn matches_resources(root: &Path) -> io::Result<bool> {
    Ok(present(&root.join("resources"), true)?
        && matches_files(root, REFERENCE_FILES.iter().copied())?)
}

pub(super) fn present(path: &Path, directory: bool) -> io::Result<bool> {
    let meta = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e),
    };
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return Err(io::Error::other(format!(
                "Cannot use a redirected path: {}",
                path.display()
            )));
        }
    }
    if if directory {
        !meta.is_dir()
    } else {
        !meta.is_file()
    } {
        return Err(io::Error::other(format!(
            "Unexpected file type: {}",
            path.display()
        )));
    }
    Ok(true)
}

pub(crate) fn ensure_data(data: &Path) -> io::Result<()> {
    if !present(data, true)? {
        fs::create_dir(data)?;
    }
    Ok(())
}

fn migration_plan(root: &Path) -> io::Result<Vec<(PathBuf, PathBuf)>> {
    let data = root.join("data");
    ensure_data(&data)?;
    let mut moves = Vec::new();
    present(&root.join(CONFIG_AXN2_FILE), false)?;
    for name in PERSONAL {
        let old = root.join(name);
        let new = data.join(name);
        let exists = present(&new, false)?;
        if present(&old, false)? {
            if exists {
                return Err(io::Error::other(format!(
                    "There are two copies of {name}. Keep both safe and move the unwanted copy outside the KinoChest folder before restarting."
                )));
            }
            moves.push((old, new));
        }
    }
    Ok(moves)
}

// Hold the application lock throughout preparation.
// Individual same-volume moves are restartable after an interrupted upgrade.
pub fn prepare(root: &Path) -> io::Result<PathBuf> {
    for (old, new) in migration_plan(root)? {
        if present(&new, false)? {
            return Err(io::Error::other(
                "The destination changed during migration.",
            ));
        }
        fs::rename(&old, &new).map_err(|e| {
            io::Error::other(format!(
                "Could not move {} to {}. {e}",
                old.display(),
                new.display()
            ))
        })?;
    }
    Ok(root.join("data"))
}

fn copy_new(from: &Path, to: &Path) -> io::Result<()> {
    let mut input = File::open(from)?;
    let mut output = File::create_new(to)?;
    let len = input.metadata()?.len();
    if io::copy(&mut input, &mut output)? != len {
        return Err(io::Error::other("A file changed during the update."));
    }
    output.sync_all()
}

fn require_unmanaged_folder(target: &Path) -> io::Result<()> {
    // Setup may have temporarily moved the marker, or it may need repair.
    if present(&target.join("KinoChest.install"), false)?
        || present(&target.join("KinoChest.owner"), false)?
        || present(&target.join(".KinoChest-transaction"), true)?
    {
        return Err(io::Error::other(
            "Run the Windows installer to update this copy.",
        ));
    }
    Ok(())
}

pub(crate) fn install(source: &Path, target: &Path) -> io::Result<PathBuf> {
    if !present(source, true)?
        || !present(target, true)?
        || source.canonicalize()? == target.canonicalize()?
        || !present(&target.join("kinochest.exe"), false)?
    {
        return Err(io::Error::other(
            "Choose the existing KinoChest folder, separate from the extracted update.",
        ));
    }
    require_unmanaged_folder(target)?;
    if !matches_resources(source)? || !help::matches_bundle(source)? {
        return Err(io::Error::other(
            "The extracted update has missing resources or a mismatched Help guide.",
        ));
    }
    let lock_path = target.join("kinochest.lock");
    present(&lock_path, false)?;
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(lock_path)?;
    lock.try_lock()
        .map_err(|_| io::Error::other("Close KinoChest before updating."))?;
    // Setup can have claimed the target folder while the source was being read.
    require_unmanaged_folder(target)?;
    migration_plan(target)?;
    let had_help = present(&target.join("Help"), true)?;
    let had_resources = present(&target.join("resources"), true)?;
    let program: Vec<_> = program_files().collect();
    // Both drives constrain this read-only pass. Finish it and surface
    // errors in program order before creating any backup or staging files.
    let limit = resources::io_limit(source).min(resources::io_limit(target));
    let check = |&name: &&str| {
        let path = source.join(name);
        if !present(&path, false)? || fs::metadata(path)?.len() == 0 {
            return Err(io::Error::other(format!(
                "The extracted update is missing {name}."
            )));
        }
        present(&target.join(name), false)?;
        Ok(())
    };
    let cancel = AtomicBool::new(false);
    for result in crate::Core::parallel::ordered(&program, limit, &cancel, &check) {
        result?;
    }
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let backup = target.join(format!("KinoChest-backup-{stamp}"));
    fs::create_dir(&backup)?;
    let stage = backup.join("new");
    fs::create_dir(&stage)?;
    fs::create_dir(backup.join("data"))?;
    for dir in ["resources", "Help"] {
        fs::create_dir(backup.join(dir))?;
        fs::create_dir(stage.join(dir))?;
    }
    // Finish all backups and staging before publishing any replacement.
    for name in program
        .iter()
        .copied()
        .chain([CONFIG_AXN2_FILE])
        .chain(PERSONAL)
    {
        let rel = Path::new(name);
        if present(&target.join(rel), false)? {
            copy_new(&target.join(rel), &backup.join(rel))?;
        }
        if PERSONAL.contains(&name) {
            let rel = Path::new("data").join(name);
            if present(&target.join(&rel), false)? {
                copy_new(&target.join(&rel), &backup.join(rel))?;
            }
        }
    }
    backup_catalogue(target, &backup)?;
    for &name in &program {
        copy_new(&source.join(name), &stage.join(name))?;
    }
    if !matches_resources(&stage)? {
        return Err(io::Error::other("A file changed during the update."));
    }
    if !help::matches_bundle(&stage)? {
        return Err(io::Error::other(
            "Help changed while the update was being prepared.",
        ));
    }
    publish(target, &backup, &stage, &program, had_help, had_resources)?;
    let _ = fs::remove_dir(stage.join("resources"));
    let _ = fs::remove_dir(stage.join("Help"));
    let _ = fs::remove_dir(stage);
    Ok(backup)
}

/// Copies the library documents of `target`'s catalogue folder, if it has one, into the same
/// place in `backup`.
fn backup_catalogue(target: &Path, backup: &Path) -> io::Result<()> {
    let rel = Path::new("data").join(crate::Core::catalogue::CATALOGUE_FOLDER);
    let catalogue = target.join(&rel);
    if !present(&catalogue, true)? {
        return Ok(());
    }
    let saved = backup.join(rel);
    fs::create_dir(&saved)?;
    for entry in fs::read_dir(&catalogue)? {
        let entry = entry?;
        let name = entry.file_name();
        let document = name
            .to_str()
            .is_some_and(|name| !name.starts_with('.') && name.ends_with(".axn2"));
        if document && entry.file_type()?.is_file() {
            copy_new(&entry.path(), &saved.join(name))?;
        }
    }
    Ok(())
}

// Either program directory can be missing. Only replace
// individual bundled files, keeping any unrelated files in existing folders.
fn publish(
    target: &Path,
    backup: &Path,
    stage: &Path,
    program: &[&str],
    had_help: bool,
    had_resources: bool,
) -> io::Result<()> {
    require_unmanaged_folder(target)?;
    let mut created = Vec::new();
    for (folder, existed) in [("Help", had_help), ("resources", had_resources)] {
        let path = target.join(folder);
        let result = if existed {
            present(&path, true).and_then(|found| {
                if found {
                    Ok(())
                } else {
                    Err(io::Error::other(format!(
                        "The {folder} folder disappeared during update."
                    )))
                }
            })
        } else {
            fs::create_dir(&path).map(|_| created.push(path))
        };
        if let Err(err) = result {
            for dir in created {
                let _ = fs::remove_dir(dir);
            }
            return Err(err);
        }
    }
    // Publish the executable last. Never replace the data directory.
    for (idx, name) in program.iter().enumerate() {
        if let Err(err) = fs::rename(stage.join(name), target.join(name)) {
            let mut restored = true;
            for rel in program[..idx].iter().rev() {
                let prior = backup.join(rel);
                let dest = target.join(rel);
                let result = if prior.is_file() {
                    copy_new(&prior, &stage.join(rel))
                        .and_then(|_| fs::rename(stage.join(rel), dest))
                } else {
                    fs::remove_file(dest)
                };
                restored &= result.is_ok();
            }
            for dir in created {
                restored &= fs::remove_dir(dir).is_ok();
            }
            return Err(io::Error::other(format!(
                "Could not replace {name}. {err} Rollback complete: {restored}. Backup: {}",
                backup.display()
            )));
        }
    }
    Ok(())
}

// Called with the installed library's exclusive writer lock held. Setup
// creates the protected settings file, but all library reads and writes
// run in the normal Windows account that owns the installation.
pub(crate) fn prepare_installed_library(
    root: &Path,
    transfer: impl FnOnce(&Path) -> io::Result<bool>,
) -> io::Result<Option<PathBuf>> {
    axon_store::recover_installed_settings(root)?;
    if !transfer(root)? {
        return Ok(None);
    }
    axon_store::initialise_installed_settings(root)?;
    Ok(Some(root.join("data")))
}

mod transfer;
pub(crate) use transfer::{Recovery, launch_with};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundle_comparison_handles_short_reads_interrupts_and_exact_end() {
        struct Short<'a>(&'a [u8], bool);
        impl Read for Short<'_> {
            fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
                self.1 = !self.1;
                if self.1 {
                    return Err(io::ErrorKind::Interrupted.into());
                }
                let n = out.len().min(29);
                self.0.read(&mut out[..n])
            }
        }
        for len in [0, 1, 16383, 16384, 16385, 65537] {
            let data = vec![42; len + 8];
            let expected = &data[..len];
            assert!(matches_bytes(Short(expected, false), expected).unwrap());
            assert!(matches_bytes(expected, expected).unwrap());
            let mut longer = &data[..];
            assert!(!matches_bytes(&mut longer, expected).unwrap());
            assert_eq!(longer.len(), 7);
            if len != 0 {
                assert!(!matches_bytes(&data[..len - 1], expected).unwrap());
                let mut wrong = expected.to_vec();
                wrong[len - 1] = 0;
                assert!(!matches_bytes(wrong.as_slice(), expected).unwrap());
            }
        }
    }

    #[test]
    fn bundle_checks_keep_the_first_failure_across_windows() {
        let (s, _) = pair("bundle-order");
        let bundle: Vec<_> = help::files().collect();
        let mut files: Vec<_> = bundle.iter().copied().cycle().take(291).collect();
        assert!(matches_files(&s, files.iter().copied()).unwrap());
        let original = files[177];
        files[177] = ("missing-page", b"");
        files[178] = ("Help", b"");
        assert!(!matches_files(&s, files.iter().copied()).unwrap());
        files[177] = original;
        assert!(matches_files(&s, files.iter().copied()).is_err());
        fs::remove_dir_all(s.parent().unwrap()).unwrap();
    }

    #[test]
    fn update_rejects_late_invalid_targets_before_creating_a_backup() {
        let (s, t) = pair("late-target");
        let exe = t.join("kinochest.exe");
        fs::remove_file(&exe).unwrap();
        fs::create_dir(&exe).unwrap();
        let error = install(&s, &t).unwrap_err();
        assert!(error.to_string().contains("kinochest.exe"));
        assert!(!fs::read_dir(&t).unwrap().any(|item| {
            item.unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with("KinoChest-backup-")
        }));
        assert_eq!(fs::read(t.join("KCW_Help.html")).unwrap(), b"old");
        fs::remove_dir_all(t.parent().unwrap()).unwrap();
    }

    fn pair(tag: &str) -> (PathBuf, PathBuf) {
        let base = std::env::temp_dir().join(format!("kc-update-{}-{tag}", std::process::id()));
        fs::create_dir(&base).unwrap();
        let s = base.join("source");
        let t = base.join("target");
        for d in [&s, &t] {
            fs::create_dir_all(d.join("data")).unwrap();
            fs::create_dir_all(d.join("resources")).unwrap();
            fs::create_dir_all(d.join("Help")).unwrap();
            for name in program_files() {
                fs::write(d.join(name), if d == &s { "new" } else { "old" }).unwrap();
            }
        }
        for (name, bytes) in help::files().chain(REFERENCE_FILES.iter().copied()) {
            fs::write(s.join(name), bytes).unwrap();
        }
        for name in PERSONAL.into_iter().chain(["settings.axn2"]) {
            fs::write(t.join(name), name).unwrap();
        }
        (s, t)
    }
    #[test]
    fn damaged_reference_files_do_not_replace_an_existing_copy() {
        let (s, t) = pair("bad-reference");
        for &(name, _) in REFERENCE_FILES {
            let original = fs::read(s.join(name)).unwrap();
            let mut corrupt = original.clone();
            corrupt[0] ^= 1;
            let mut extra = original.clone();
            extra.push(b'!');
            for bytes in [&corrupt[..], &original[1..], &extra[..]] {
                fs::write(s.join(name), bytes).unwrap();
                assert!(install(&s, &t).is_err(), "{name}");
                assert!(!t.join("kinochest.lock").exists());
                assert_eq!(fs::read(t.join(name)).unwrap(), b"old");
                assert_eq!(fs::read(t.join("kinochest.exe")).unwrap(), b"old");
                assert_eq!(fs::read(t.join("settings.axn2")).unwrap(), b"settings.axn2");
            }
            fs::write(s.join(name), original).unwrap();
        }
        fs::remove_dir_all(t.parent().unwrap()).unwrap();
    }

    fn setup_records(target: &Path, mut check: impl FnMut()) {
        for name in [
            "KinoChest.install",
            "KinoChest.owner",
            ".KinoChest-transaction",
        ] {
            let path = target.join(name);
            if name == ".KinoChest-transaction" {
                fs::create_dir(&path).unwrap();
                check();
                fs::remove_dir(path).unwrap();
            } else {
                fs::write(&path, "record").unwrap();
                check();
                fs::remove_file(path).unwrap();
            }
        }
    }

    #[test]
    fn folder_update_defers_to_setup_when_the_installation_marker_is_missing() {
        let (s, t) = pair("damaged-record");
        setup_records(&t, || {
            assert!(install(&s, &t).is_err());
            assert!(!t.join("kinochest.lock").exists());
            assert_eq!(fs::read(t.join("kinochest.exe")).unwrap(), b"old");
            assert_eq!(fs::read(t.join("settings.axn2")).unwrap(), b"settings.axn2");
        });
        fs::remove_dir_all(t.parent().unwrap()).unwrap();
    }

    #[test]
    fn setup_starting_during_staging_stops_publication() {
        let (stage, target) = pair("setup-during-stage");
        require_unmanaged_folder(&target).unwrap();
        let backup = target.join("backup");
        fs::create_dir(&backup).unwrap();
        let files: Vec<_> = program_files().collect();
        setup_records(&target, || {
            assert!(publish(&target, &backup, &stage, &files, true, true).is_err());
            for file in &files {
                assert_eq!(fs::read(target.join(file)).unwrap(), b"old");
                assert!(stage.join(file).is_file());
            }
            assert_eq!(
                fs::read(target.join("settings.axn2")).unwrap(),
                b"settings.axn2"
            );
        });
        fs::remove_dir_all(target.parent().unwrap()).unwrap();
    }

    #[test]
    fn update_and_second_launch_keep_every_personal_file() {
        let (s, t) = pair("preserve");
        let b = install(&s, &t).unwrap();
        for name in program_files() {
            assert_eq!(fs::read_to_string(b.join(name)).unwrap(), "old");
            assert_eq!(
                fs::read(t.join(name)).unwrap(),
                fs::read(s.join(name)).unwrap()
            );
        }
        prepare(&t).unwrap();
        prepare(&t).unwrap();
        let next = install(&s, &t).unwrap();
        for name in PERSONAL {
            assert_eq!(fs::read_to_string(t.join("data").join(name)).unwrap(), name);
            assert_eq!(fs::read_to_string(b.join(name)).unwrap(), name);
            assert_eq!(
                fs::read_to_string(next.join("data").join(name)).unwrap(),
                name
            );
            assert!(!t.join(name).exists());
        }
        assert_eq!(
            fs::read_to_string(t.join("settings.axn2")).unwrap(),
            "settings.axn2"
        );
        fs::remove_dir_all(t.parent().unwrap()).unwrap();
    }
    #[test]
    fn update_backs_up_the_catalogue_documents_and_leaves_them_in_place() {
        let (s, t) = pair("catalogue");
        let catalogue = t
            .join("data")
            .join(crate::Core::catalogue::CATALOGUE_FOLDER);
        fs::create_dir(&catalogue).unwrap();
        fs::write(catalogue.join("videos-0123456789abcdef.axn2"), "library").unwrap();
        fs::write(catalogue.join(".kinochest-1-2.tmp"), "cut short").unwrap();
        fs::create_dir(catalogue.join("notes")).unwrap();
        let backup = install(&s, &t).unwrap();
        let saved = backup
            .join("data")
            .join(crate::Core::catalogue::CATALOGUE_FOLDER);
        assert_eq!(
            fs::read_to_string(saved.join("videos-0123456789abcdef.axn2")).unwrap(),
            "library"
        );
        assert_eq!(fs::read_dir(&saved).unwrap().count(), 1);
        assert_eq!(
            fs::read_to_string(catalogue.join("videos-0123456789abcdef.axn2")).unwrap(),
            "library"
        );
        assert_eq!(fs::read_dir(&catalogue).unwrap().count(), 3);
        fs::remove_dir_all(t.parent().unwrap()).unwrap();
    }

    #[test]
    fn update_confirmation_identifies_the_folder_version_and_preserved_data() {
        let target = Path::new("Mes vidéos").join("KinoChest");
        let question = update_question(&target);
        assert!(question.contains(&target.display().to_string()));
        assert!(question.contains(env!("CARGO_PKG_VERSION")));
        assert!(question.contains("Close KinoChest first."));
        assert!(question.contains("Your settings, keys and catalogue will be kept."));
    }

    #[test]
    fn update_requires_the_axon_table_and_preserves_unmanaged_data() {
        let (s, t) = pair("regions");
        let table = "resources/region-codes.axn2";
        let other = "data/region-codes.tsv";
        fs::remove_dir_all(t.join("resources")).unwrap();
        fs::write(t.join(other), "personal").unwrap();
        fs::rename(s.join(table), s.join(other)).unwrap();
        assert!(install(&s, &t).is_err());
        assert_eq!(fs::read(t.join("kinochest.exe")).unwrap(), b"old");
        let bundled = include_bytes!("../../../../resources/region-codes.axn2");
        fs::write(s.join(table), bundled).unwrap();
        install(&s, &t).unwrap();
        assert_eq!(fs::read(t.join(table)).unwrap(), bundled.as_slice());
        assert_eq!(fs::read(t.join(other)).unwrap(), b"personal");
        fs::remove_dir_all(t.parent().unwrap()).unwrap();
    }

    #[test]
    fn update_restores_missing_topics_and_backs_up_the_help_home() {
        let (s, t) = pair("single-page");
        fs::remove_dir_all(t.join("Help")).unwrap();
        let backup = install(&s, &t).unwrap();
        assert!(help::matches_bundle(&t).unwrap());
        assert_eq!(
            fs::read_to_string(backup.join("KCW_Help.html")).unwrap(),
            "old"
        );
        fs::remove_dir_all(t.parent().unwrap()).unwrap();
    }

    #[test]
    fn mismatched_or_missing_topic_stops_before_publication() {
        let (s, t) = pair("missing-topic");
        let topic = help::files()
            .find(|(name, _)| name.starts_with("Help/") && name.ends_with(".html"))
            .unwrap()
            .0;
        fs::write(s.join(topic), "stale").unwrap();
        assert!(install(&s, &t).is_err());
        fs::remove_file(s.join(topic)).unwrap();
        assert!(install(&s, &t).is_err());
        for name in program_files() {
            assert_eq!(fs::read_to_string(t.join(name)).unwrap(), "old");
        }
        fs::remove_dir_all(t.parent().unwrap()).unwrap();
    }

    #[test]
    fn failed_executable_replacement_rolls_back_all_pages() {
        for had_help in [true, false] {
            let (stage, target) = pair(if had_help {
                "rollback"
            } else {
                "rollback-no-help"
            });
            let backup = target.join("backup");
            fs::create_dir_all(backup.join("resources")).unwrap();
            if had_help {
                fs::create_dir(backup.join("Help")).unwrap();
                fs::write(target.join("Help/personal.txt"), "keep").unwrap();
            } else {
                fs::remove_dir_all(target.join("Help")).unwrap();
                fs::remove_dir_all(target.join("resources")).unwrap();
            }
            let program: Vec<_> = program_files().collect();
            for &name in &program {
                if target.join(name).exists() {
                    copy_new(&target.join(name), &backup.join(name)).unwrap();
                }
            }
            fs::remove_file(stage.join("kinochest.exe")).unwrap();
            assert!(publish(&target, &backup, &stage, &program, had_help, had_help).is_err());
            for &name in &program {
                if had_help || (!name.starts_with("Help/") && !name.starts_with("resources/")) {
                    assert_eq!(fs::read_to_string(target.join(name)).unwrap(), "old");
                }
            }
            if had_help {
                assert_eq!(
                    fs::read_to_string(target.join("Help/personal.txt")).unwrap(),
                    "keep"
                );
            } else {
                assert!(!target.join("Help").exists());
                assert!(!target.join("resources").exists());
            }
            fs::remove_dir_all(target.parent().unwrap()).unwrap();
        }
    }

    #[cfg(unix)]
    #[test]
    fn update_rejects_redirected_topic_folder() {
        let (s, t) = pair("redirected");
        let other = t.join("other");
        fs::rename(t.join("Help"), &other).unwrap();
        std::os::unix::fs::symlink(&other, t.join("Help")).unwrap();
        assert!(install(&s, &t).is_err());
        for name in program_files() {
            assert_eq!(fs::read_to_string(t.join(name)).unwrap(), "old");
        }
        fs::remove_dir_all(t.parent().unwrap()).unwrap();
    }

    #[test]
    fn conflicts_stop_before_any_move() {
        let (s, t) = pair("conflict");
        fs::write(t.join("data/keys.axn2"), "different").unwrap();
        assert!(install(&s, &t).is_err());
        assert!(prepare(&t).is_err());
        assert!(t.join("media_catalog.axn2").exists());
        assert_eq!(
            fs::read_to_string(t.join("data/keys.axn2")).unwrap(),
            "different"
        );
        fs::remove_dir_all(t.parent().unwrap()).unwrap();
    }
    #[test]
    fn running_copy_is_untouched() {
        let (s, t) = pair("locked");
        let f = File::create(t.join("kinochest.lock")).unwrap();
        f.lock().unwrap();
        assert!(install(&s, &t).is_err());
        drop(f);
        assert_eq!(fs::read_to_string(t.join("kinochest.exe")).unwrap(), "old");
        fs::remove_dir_all(t.parent().unwrap()).unwrap();
    }
    #[test]
    fn interrupted_migration_resumes() {
        let (_, t) = pair("resume");
        fs::rename(t.join("keys.axn2"), t.join("data/keys.axn2")).unwrap();
        let d = prepare(&t).unwrap();
        for name in PERSONAL {
            assert_eq!(fs::read_to_string(d.join(name)).unwrap(), name);
        }
        fs::remove_dir_all(t.parent().unwrap()).unwrap();
    }
    #[test]
    fn incomplete_package_leaves_executable_alone() {
        let (s, t) = pair("missing");
        fs::remove_file(s.join("KCW_Help.html")).unwrap();
        assert!(install(&s, &t).is_err());
        assert_eq!(fs::read_to_string(t.join("kinochest.exe")).unwrap(), "old");
        fs::remove_dir_all(t.parent().unwrap()).unwrap();
    }

    #[test]
    fn upgrade_preserves_original_settings_bytes_and_backup() {
        let (s, t) = pair("settings");
        let current = t.join(CONFIG_AXN2_FILE);
        let bytes = b"# Personal preferences\r\nkinochest/config{view{layout:list}}\r\n";
        fs::write(&current, bytes).unwrap();
        let backup = install(&s, &t).unwrap();
        assert_eq!(fs::read(backup.join(CONFIG_AXN2_FILE)).unwrap(), bytes);
        prepare(&t).unwrap();
        prepare(&t).unwrap();
        assert_eq!(fs::read(current).unwrap(), bytes);
        fs::remove_dir_all(t.parent().unwrap()).unwrap();
    }

    #[test]
    fn invalid_settings_path_blocks_publication_before_any_personal_files_move() {
        let (s, t) = pair("settings-conflict");
        let settings = t.join(CONFIG_AXN2_FILE);
        fs::remove_file(&settings).unwrap();
        fs::create_dir(&settings).unwrap();
        fs::write(settings.join("private"), "keep").unwrap();
        assert!(install(&s, &t).is_err());
        assert!(prepare(&t).is_err());
        assert_eq!(fs::read(settings.join("private")).unwrap(), b"keep");
        assert_eq!(fs::read(t.join("kinochest.exe")).unwrap(), b"old");
        assert!(t.join("media_catalog.axn2").exists());
        fs::remove_dir_all(t.parent().unwrap()).unwrap();
    }
}
