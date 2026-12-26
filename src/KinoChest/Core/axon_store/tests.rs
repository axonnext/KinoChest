use super::*;
use crate::Core::posters;

#[test]
fn windows_folder_aliases_cover_normal_drives_and_unc_shares_only() {
    for (ordinary, verbatim) in [
        (r"C:\", r"\\?\C:\"),
        ("d:/Films/", r"\\?\D:\Films"),
        (r"\\Host\Share", r"\\?\UNC\HOST\Share\"),
        (r"\\host\share\", r"\\?\UNC\host\share"),
        ("//host/share/TV", r"\\?\UNC\Host\Share\TV\"),
    ] {
        assert_eq!(windows_folder_key(ordinary), windows_folder_key(verbatim));
    }
    assert_ne!(windows_folder_key("C:"), windows_folder_key(r"C:\"));
    for path in [
        r"\\?\C:",
        r"\\?\UNC\host",
        r"\\?\Volume{abc}\",
        r"\\?\GLOBALROOT\Device",
        r"\\?\C:\a\..\Films",
        r"\\?\C:\a\.\Films",
        r"\\?\C:\Films.",
        r"\\?\C:\Films ",
        r"\\?\C:\aux.txt",
        r"\\?\C:\COM1",
        r"\\?\C:\a/b",
        r"\\?\UNC\host\share\name.",
        r"\\?\C:\\Films",
        r"\\?\C:\Films:stream",
    ] {
        assert_eq!(windows_folder_key(path), path);
    }
}

#[test]
fn missing_or_relative_executable_never_selects_the_working_directory() {
    let failure = io::Error::from(io::ErrorKind::NotFound);
    assert_eq!(
        executable_directory(Err(failure)).unwrap_err().kind(),
        io::ErrorKind::NotFound
    );
    for path in ["", ".", "kinochest", "other/kinochest"] {
        assert_eq!(
            executable_directory(Ok(PathBuf::from(path)))
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidData,
        );
    }
}

#[test]
fn installed_copy_uses_program_directory_and_keeps_marker_open() {
    let program = scratch_dir("machine");
    let marker = program.join("KinoChest.install");
    fs::write(&marker, b"KinoChest NSIS v1").unwrap();
    let a = resolve_folders(program.clone()).unwrap();
    assert!(a.installed());
    assert_eq!(a.program, program);
    let settings = a.program.join(CONFIG_AXN2_FILE);
    assert_eq!(settings, program.join("settings.axn2"));
    assert_eq!(keys_file_path(&settings), program.join("data/keys.axn2"));
    assert_eq!(
        posters::posters_dir(&settings),
        program.join("data/posters")
    );
    // Poster cleanup finds the same folder from the catalogue's.
    let catalogue = program
        .join("data")
        .join(crate::Core::catalogue::CATALOGUE_FOLDER);
    assert_eq!(
        posters::catalogue_posters_dir(&catalogue),
        program.join("data/posters")
    );
    #[cfg(windows)]
    assert!(OpenOptions::new().write(true).open(&marker).is_err());
    drop(a);
    fs::write(&marker, b"incomplete").unwrap();
    assert!(resolve_folders(program.clone()).is_err());
    fs::remove_file(&marker).unwrap();
    assert!(!resolve_folders(program.clone()).unwrap().installed());
    // A copy that is not installed keeps its posters beside the program, and its catalogue
    // still finds them.
    assert_eq!(posters::posters_dir(&settings), program.join("posters"));
    assert_eq!(
        posters::catalogue_posters_dir(&catalogue),
        program.join("posters")
    );
    fs::write(program.join("KinoChest.owner"), "account").unwrap();
    assert!(resolve_folders(program.clone()).is_err());
    fs::remove_file(program.join("KinoChest.owner")).unwrap();
    fs::create_dir(program.join(".KinoChest-transaction")).unwrap();
    assert!(resolve_folders(program.clone()).is_err());
    fs::remove_dir_all(program).unwrap();
}

#[test]
fn startup_waits_for_final_setup_verification_even_with_a_valid_marker() {
    let root = scratch_dir("commit");
    fs::write(root.join("KinoChest.install"), b"KinoChest NSIS v1").unwrap();
    let before = resolve_folders(root.clone()).unwrap();
    let pending = root.join(".KinoChest-transaction");
    fs::create_dir(&pending).unwrap();
    assert!(resolve_folders(root.clone()).is_err());
    assert!(before.lock_library().is_err());
    assert!(!root.join("data/kinochest.lock").exists());
    fs::remove_dir(&pending).unwrap();
    let after = resolve_folders(root.clone()).unwrap();
    drop(after.lock_library().unwrap());
    drop((before, after));
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn installed_lock_excludes_other_writers_and_preserves_the_journal() {
    let root = scratch_dir("lock-contend");
    fs::write(root.join("KinoChest.install"), b"KinoChest NSIS v1").unwrap();
    let folders = resolve_folders(root.clone()).unwrap();
    let lock = root.join("data/kinochest.lock");
    fs::write(&lock, b"unfinished database journal").unwrap();
    let held = folders.lock_library().unwrap();
    assert_eq!(
        folders.lock_library().unwrap_err().to_string(),
        "KinoChest is already open."
    );
    drop(held);
    drop(folders.lock_library().unwrap());
    assert_eq!(fs::read(lock).unwrap(), b"unfinished database journal");
    assert!(!root.join("kinochest.lock").exists());
    drop(folders);
    fs::remove_dir_all(root).unwrap();
}

#[cfg(any(unix, windows))]
#[test]
fn linked_installation_records_and_locks_are_rejected() {
    let root = scratch_dir("linked-startup");
    let marker = root.join("KinoChest.install");
    let lock = root.join("data/kinochest.lock");
    let preserved = root.join("saved");
    fs::write(&preserved, b"KinoChest NSIS v1").unwrap();
    fs::hard_link(&preserved, &marker).unwrap();
    assert!(resolve_folders(root.clone()).is_err());
    fs::remove_file(&marker).unwrap();
    fs::write(&marker, b"KinoChest NSIS v1").unwrap();
    fs::hard_link(&preserved, &lock).unwrap();
    assert!(
        resolve_folders(root.clone())
            .unwrap()
            .lock_library()
            .is_err()
    );
    assert_eq!(fs::read(preserved).unwrap(), b"KinoChest NSIS v1");
    fs::remove_dir_all(root).unwrap();
}

#[cfg(unix)]
#[test]
fn redirected_and_missing_data_never_receive_a_startup_lock() {
    use std::os::unix::fs::symlink;
    let root = scratch_dir("redirect-startup");
    let unrelated = scratch_dir("unrelated-startup");
    let marker = root.join("KinoChest.install");
    let data = root.join("data");
    fs::write(&marker, b"KinoChest NSIS v1").unwrap();
    let folders = resolve_folders(root.clone()).unwrap();
    fs::remove_dir(&data).unwrap();
    assert!(folders.lock_library().is_err());
    assert!(!data.exists());
    symlink(&unrelated, &data).unwrap();
    assert!(folders.lock_library().is_err());
    assert!(!unrelated.join("kinochest.lock").exists());
    fs::remove_file(&data).unwrap();
    fs::create_dir(&data).unwrap();
    let victim = unrelated.join("unrelated-file");
    symlink(&victim, data.join("kinochest.lock")).unwrap();
    assert!(folders.lock_library().is_err());
    assert!(!victim.exists());
    drop(folders);
    fs::remove_dir_all(root).unwrap();
    fs::remove_dir_all(unrelated).unwrap();
}

#[test]
fn application_files_share_the_resolved_executable_directory() {
    let base = scratch_dir("KinoChest copy").canonicalize().unwrap();
    let dir = executable_directory(Ok(base.join("kinochest"))).unwrap();
    assert_eq!(dir, base);
    let config = load_app_config(&dir);
    assert_eq!(config.path, base.join(CONFIG_AXN2_FILE));
    assert_eq!(
        keys_file_path(&config.path),
        base.join("data").join(KEYS_AXN2_FILE)
    );
    assert_eq!(posters::posters_dir(&config.path), base.join("posters"));
    fs::remove_dir(base.join("data")).unwrap();
    fs::remove_dir(base).unwrap();
}

/// A save of `in_use` in which the app changed nothing: what it writes is what the file
/// holds (or, where there is no file, `in_use` whole).
fn saving(in_use: &AppConfig) -> SettingsPatch {
    SettingsChanges::default().save(in_use).1
}

/// A save of `in_use` in which the app changed `settings`.
fn saving_changed(in_use: &AppConfig, settings: &[Setting]) -> SettingsPatch {
    let mut changes = SettingsChanges::default();
    for setting in settings {
        changes.changed(*setting);
    }
    changes.save(in_use).1
}

fn library(name: &str, path: &str) -> LibraryEntry {
    LibraryEntry {
        name: name.into(),
        path: path.into(),
    }
}

fn scratch_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "kinochest-axon-store-{name}-{}-{}",
        std::process::id(),
        unix_now()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("data")).unwrap();
    dir
}

#[test]
fn settings_recovery_validates_the_entire_zoned_timestamp() {
    // The offset of this zone is always zero.
    let source = r#"axon{edition:"2026" require:["tz-names"]}
kinochest/config{
  lookups{
    omdb_key_added: ^1970-01-02T00:00:01+00:00[Etc/UTC]
    tvdb_key_added: ^1970-01-02T00:00:02+01:00[Etc/UTC]
    tmdb_token_added: ^1970-01-02
  }
}"#;
    assert!(parse_config(source).is_err());
    assert!(parse_config(&source.replace("+01:00", "+00:00")).is_ok());
    let recovered = salvage_config(source).unwrap();
    assert_eq!(recovered.config.omdb_key_added_unix_secs, 86_401);
    assert_eq!(recovered.config.tvdb_key_added_unix_secs, 0);
    assert_eq!(recovered.config.tmdb_token_added_unix_secs, 86_400);
    assert_eq!(recovered.unreadable_lines, [5]);
}

/// The files in `dir` whose names contain `part`.
fn files_named(dir: &Path, part: &str) -> Vec<PathBuf> {
    fs::read_dir(dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().contains(part))
        .map(|e| e.path())
        .collect()
}

#[test]
fn staged_settings_replacements_are_neither_published_nor_removed() {
    for (name, fail) in [("stage-replaced", false), ("stage-cleanup", true)] {
        let dir = scratch_dir(name);
        let path = dir.join(KEYS_AXN2_FILE);
        fs::write(&path, b"original").unwrap();
        let result = atomic_write(&path, b"ours", || {
            let staged = files_named(&dir, ".tmp-").pop().unwrap();
            fs::rename(&staged, dir.join("moved")).unwrap();
            fs::write(staged, b"unrelated").unwrap();
            if fail {
                return Err(io::Error::other("verification failed"));
            }
            Ok(())
        });
        assert!(result.is_err());
        assert_eq!(fs::read(path).unwrap(), b"original");
        let staged = files_named(&dir, ".tmp-").pop().unwrap();
        assert_eq!(fs::read(staged).unwrap(), b"unrelated");
        fs::remove_dir_all(dir).unwrap();
    }
}

#[cfg(unix)]
#[test]
fn a_settings_fifo_does_not_wait_for_a_writer() {
    use std::os::unix::ffi::OsStrExt;
    let dir = scratch_dir("settings-fifo");
    let path = dir.join(KEYS_AXN2_FILE);
    let name = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
    // SAFETY: name is a live, NUL-terminated path in the test directory.
    assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
    let (send, receive) = std::sync::mpsc::channel();
    let worker = std::thread::spawn(move || {
        let rejected = read_axon_text(&path).is_err()
            && verify_revision(&path, Some(b"")).is_err()
            && read_keys_from(&path).is_err();
        let _ = send.send(rejected);
    });
    assert_eq!(receive.recv_timeout(Duration::from_secs(3)), Ok(true));
    worker.join().unwrap();
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn atomic_write_keeps_an_edit_made_after_staging() {
    let dir = scratch_dir("atomic-edit");
    let path = dir.join(CONFIG_AXN2_FILE);
    let mut original = vec![b'a'; 16 * 1024];
    original.push(0xff);
    let mut edited = original.clone();
    *edited.last_mut().unwrap() = 0xfe;
    let mut extended = original.clone();
    extended.push(b'x');

    // Check a same-length edit past the first buffer, a truncation and an append.
    for external in [&edited[..], &original[..original.len() - 1], &extended[..]] {
        fs::write(&path, &original).unwrap();
        let result = atomic_write(&path, b"ours", || {
            let staged = files_named(&dir, ".tmp-");
            assert_eq!(staged.len(), 1);
            assert_eq!(fs::read(&staged[0]).unwrap(), b"ours");
            fs::write(&path, external).unwrap();
            verify_revision(&path, Some(&original))
        });
        assert!(result.is_err());
        assert_eq!(fs::read(&path).unwrap(), external);
        assert!(files_named(&dir, ".tmp-").is_empty());
    }
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn atomic_write_does_not_restore_a_file_removed_after_staging() {
    let dir = scratch_dir("atomic-remove");
    let path = dir.join(CONFIG_AXN2_FILE);
    fs::write(&path, b"original").unwrap();
    let result = atomic_write(&path, b"ours", || {
        fs::remove_file(&path).unwrap();
        verify_revision(&path, Some(b"original"))
    });
    assert!(result.is_err());
    assert!(!path.try_exists().unwrap());
    fs::remove_dir(dir.join("data")).unwrap();
    fs::remove_dir(dir).unwrap(); // The staged file must be gone too.
}

#[test]
fn atomic_write_protects_even_an_empty_file_created_after_staging() {
    let dir = scratch_dir("atomic-create");
    let path = dir.join(CONFIG_AXN2_FILE);
    let result = atomic_write(&path, b"ours", || {
        fs::write(&path, b"").unwrap();
        verify_revision(&path, None)
    });
    assert!(result.is_err());
    assert!(fs::read(&path).unwrap().is_empty());
    assert!(files_named(&dir, ".tmp-").is_empty());
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn atomic_write_creates_then_replaces_a_matching_byte_revision() {
    let dir = scratch_dir("atomic-match");
    let path = dir.join(CONFIG_AXN2_FILE);
    let original = b"\xef\xbb\xbforiginal\xff";
    atomic_write(&path, original, || verify_revision(&path, None)).unwrap();
    assert_eq!(fs::read(&path).unwrap(), original);
    atomic_write(&path, b"next", || verify_revision(&path, Some(original))).unwrap();
    assert_eq!(fs::read(&path).unwrap(), b"next");
    assert!(files_named(&dir, ".tmp-").is_empty());
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn anchored_fields_survive_settings_and_keys_decoding() {
    let config = parse_config(
        r#"kinochest/config{
            view{layout:&mode list}
            libraries{open:&active "folder" library{path:&folder "folder"}}
        }"#,
    )
    .unwrap();
    assert!(!config.shelf_view);
    assert_eq!(config.active_directory.as_deref(), Some("folder"));
    assert_eq!(config.libraries[0].path, "folder");
    let keys = parse_keys(r#"kinochest/keys{omdb{api_key:&key "keep"}}"#).unwrap();
    assert_eq!(keys.omdb_api_key, "keep");
}

#[test]
fn misplaced_settings_and_keys_are_preserved_on_open_and_save() {
    let dir = scratch_dir("misplaced-settings");
    let path = dir.join(CONFIG_AXN2_FILE);
    let keys = keys_file_path(&path);
    for (file, source) in [
        (
            &path,
            r#"kinochest/config{libraries:{open:"keep"} view{layout:list}}"#,
        ),
        (
            &path,
            r#"kinochest/config{libraries{library:{path:"keep"}}}"#,
        ),
        (
            &path,
            r#"kinochest/config{omdb_api_key:"private-value" view{layout:list}}"#,
        ),
        (&path, r#"{dark_mode:true omdb:{api_key:"private-value"}}"#),
        (&path, r#"{dark_mode:true api_key:"private-value"}"#),
        (&path, r#"kinochest/config{libraries{view{layout:list}}}"#),
        (
            &path,
            r#"kinochest/config{libraries{library{path:"keep" omdb_api_key:"private-value"}}}"#,
        ),
        (
            &keys,
            r#"kinochest/keys{omdb:{api_key:"private-value"} tvdb{pin:"keep"}}"#,
        ),
        (
            &keys,
            r#"kinochest/keys{omdb{omdb_api_key:"private-value"}}"#,
        ),
        (&keys, r#"kinochest/keys{omdb{pin:"private-value"}}"#),
        (&path, r#"kinochest/config{view{rescan_on_startup:false}}"#),
    ] {
        settings_document(source).expect("valid AXON");
        fs::write(file, source).unwrap();
        let loaded = load_app_config_from(&path);
        let notice = loaded.notice.expect("report the misplaced field");
        assert!(!notice.contains("private-value"));
        let failure = save_app_config(&saving(&loaded.config), &path).unwrap_err();
        assert!(!failure.contains("private-value"));
        assert_eq!(fs::read_to_string(file).unwrap(), source);
        fs::remove_file(file).unwrap();
    }
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn config_roundtrip_and_unparsable_config_backup() {
    let dir = scratch_dir("config");
    let path = dir.join("nested").join(CONFIG_AXN2_FILE);
    let missing = load_app_config_from(&path);
    assert_eq!(missing.config, AppConfig::default());
    assert!(missing.missing && missing.notice.is_none() && !missing.read_only);

    let config = AppConfig {
        omdb_api_key: "abc123".into(),
        omdb_key_added_unix_secs: 1_799_999_000,
        active_directory: Some("/media/videos".into()),
        libraries: vec![crate::Core::models::LibraryEntry {
            name: "videos".into(),
            path: "/media/videos".into(),
        }],
        auto_scan_on_startup: false,
        ignore_samples_and_trailers: true,
        shelf_view: false,
        dark_mode: false,
        large_covers: false,
        tvdb_api_key: "tvdb-key".into(),
        tvdb_pin: "4321".into(),
        tvdb_key_added_unix_secs: 1_800_000_000,
        tmdb_read_access_token: "eyJhbGciOiJIUzI1NiJ9.token.sig".into(),
        tmdb_token_added_unix_secs: 1_800_000_100,
    };
    // With no file there, the settings in use are written whole.
    let saved = save_app_config(&saving(&config), &path).expect("save creates parent folders");
    assert_eq!(saved.config, config);
    assert!(!saved.found_changed && saved.notice.is_none());
    let saved = load_app_config_from(&path);
    assert_eq!(
        saved.config, config,
        "every setting, the List / Shelf switch included, survives a save"
    );
    assert!(!saved.missing && saved.notice.is_none());
    // The keys are in keys.axn2, and the settings file holds none of them.
    assert_eq!(keys_on_disk(&path), config);
    let settings_file = fs::read_to_string(&path).unwrap();
    for key in ["abc123", "tvdb-key", "4321", "token.sig"] {
        assert!(!settings_file.contains(key), "{settings_file}");
    }

    // A broken settings file costs its settings, but not the keys.
    fs::write(
        &path,
        r#"kinochest/config{scanning{rescan_on_startup:"invalid"}}"#,
    )
    .unwrap();
    let broken = load_app_config_from(&path);
    assert_eq!(
        broken.config,
        AppConfig {
            omdb_api_key: config.omdb_api_key.clone(),
            tvdb_api_key: config.tvdb_api_key.clone(),
            tvdb_pin: config.tvdb_pin.clone(),
            tmdb_read_access_token: config.tmdb_read_access_token.clone(),
            ..AppConfig::default()
        }
    );
    assert!(!broken.read_only);
    assert!(broken.notice.unwrap().contains("a copy was saved"));
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn settings_someone_else_writes_are_read_not_overwritten() {
    let dir = scratch_dir("config-changed");
    let path = dir.join(CONFIG_AXN2_FILE);
    let keyed = |key: &str| AppConfig {
        omdb_api_key: key.into(),
        tmdb_read_access_token: format!("token-{key}"),
        ..AppConfig::default()
    };
    // Another copy's settings files: settings.axn2, and keys.axn2 with the keys.
    let write = |config: &AppConfig| save_app_config_unchecked_for_test(config, &path);
    write(&keyed("a"));
    assert_eq!(load_app_config_from(&path).config, keyed("a"));
    assert!(matches!(check_app_config(&path), ConfigCheck::Unchanged));

    // Another copy's settings copied over the file while the app runs: read at the next check.
    write(&keyed("b"));
    match check_app_config(&path) {
        ConfigCheck::Changed(theirs, None) => assert_eq!(theirs, keyed("b")),
        _ => panic!("the copied settings are found"),
    }
    assert!(matches!(check_app_config(&path), ConfigCheck::Unchanged));
    // The app's own saves write what it changed (its OMDb API Key), and keep the rest.
    let saved =
        save_app_config(&saving_changed(&keyed("c"), &[Setting::OmdbApiKey]), &path).unwrap();
    let c_over_b = AppConfig {
        omdb_api_key: "c".into(),
        ..keyed("b")
    };
    assert_eq!(saved.config, c_over_b);
    assert!(!saved.found_changed && saved.notice.is_none());
    assert_eq!(load_app_config_from(&path).config, c_over_b);
    assert!(matches!(check_app_config(&path), ConfigCheck::Unchanged));

    // Copied in just before a save (the List / Shelf switch, say): the save keeps what was
    // copied and writes only the switch over it.
    write(&keyed("e"));
    let switched = AppConfig {
        shelf_view: false,
        ..keyed("f")
    };
    let saved = save_app_config(&saving_changed(&switched, &[Setting::ShelfView]), &path).unwrap();
    let e_switched = AppConfig {
        shelf_view: false,
        ..keyed("e")
    };
    assert_eq!(saved.config, e_switched);
    assert!(saved.found_changed && saved.notice.is_none());
    assert_eq!(load_app_config_from(&path).config, e_switched);

    // Something unreadable is reported once it stays (a file caught half-copied is not), once,
    // without quoting the file.
    fs::write(
        &path,
        r#"kinochest/config{scanning{rescan_on_startup:"secret-key-123"}}"#,
    )
    .unwrap();
    assert!(matches!(check_app_config(&path), ConfigCheck::Unchanged));
    match check_app_config(&path) {
        ConfigCheck::Unreadable(reason) => {
            assert!(!reason.contains("secret-key-123"), "{reason}");
        }
        _ => panic!("reported once it stays"),
    }
    assert!(matches!(check_app_config(&path), ConfigCheck::Unchanged));
    // The next save copies it aside before writing the settings in use over it. The keys, in
    // keys.axn2, stay as they are.
    let saved = save_app_config(&saving(&keyed("g")), &path).unwrap();
    let notice = saved.notice.expect("said");
    assert!(notice.contains("a copy was saved"), "{notice}");
    assert!(!notice.contains("secret-key-123"), "{notice}");
    assert!(!saved.found_changed);
    assert_eq!(saved.config, keyed("e"));
    assert_eq!(load_app_config_from(&path).config, keyed("e"));
    let copies = fs::read_dir(&dir)
        .unwrap()
        .filter(|entry| {
            entry
                .as_ref()
                .unwrap()
                .file_name()
                .to_string_lossy()
                .contains(".unreadable-")
        })
        .count();
    assert_eq!(copies, 1);
    fs::remove_dir_all(&dir).ok();
}

fn keys_only_config() -> AppConfig {
    AppConfig {
        omdb_api_key: "omdb-k".into(),
        shelf_view: false,
        tmdb_read_access_token: "eyJ.fake.token".into(),
        tmdb_token_added_unix_secs: 1_795_561_840,
        tvdb_api_key: "tvdb-k".into(),
        tvdb_key_added_unix_secs: 1_795_561_840,
        ..AppConfig::default()
    }
}

fn assert_no_keys(notice: &str) {
    for key in ["omdb-k", "tvdb-k", "eyJ.fake.token"] {
        assert!(!notice.contains(key), "{notice}");
    }
}

/// The settings on disk beside `path`: `settings.axn2` with the keys in `keys.axn2`, read as
/// they are (not through the record of what the app wrote). `settings.axn2` must be the config
/// document the app writes for its settings, with no keys, and `keys.axn2` the keys document
/// the app writes for its keys.
fn keys_on_disk(path: &Path) -> AppConfig {
    let text = fs::read_to_string(path).unwrap();
    let config = parse_config(&text).unwrap();
    assert!(!has_keys(&config), "settings.axn2 holds no keys");
    assert_eq!(
        text,
        config_text(&config).unwrap(),
        "settings.axn2 is a config document"
    );
    let text = fs::read_to_string(keys_file_path(path)).unwrap();
    let keys = parse_keys(&text).unwrap();
    assert_eq!(
        text,
        keys_text(&keys).unwrap(),
        "keys.axn2 is a keys document"
    );
    with_all_keys(config, &keys)
}

/// The copies of the settings file set aside in `dir`, with their text.
fn set_aside(dir: &Path) -> Vec<String> {
    let mut copies: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .chain(fs::read_dir(dir.join("data")).unwrap())
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.to_string_lossy().contains(".unreadable-"))
        .map(|path| fs::read_to_string(path).unwrap())
        .collect();
    copies.sort();
    copies
}

#[test]
fn field_like_text_in_axon_strings_survives_save_and_reopen() {
    let dir = scratch_dir("literal-field-names");
    let path = dir.join(CONFIG_AXN2_FILE);
    let text = r#"kinochest/config{
  libraries{
    open:
    library{ name: `Films label: year: 1984` path: "/movies" }
    library{ name: r"Series
label: year: 2020" path: "/tv" }
  }
}"#;
    fs::write(&path, text).unwrap();
    fs::write(
        keys_file_path(&path),
        "kinochest/keys{ omdb{ api_key: `demo label: code: value` } }",
    )
    .unwrap();
    let expected = AppConfig {
        libraries: vec![
            library("Films label: year: 1984", "/movies"),
            library("Series\nlabel: year: 2020", "/tv"),
        ],
        omdb_api_key: "demo label: code: value".into(),
        ..AppConfig::default()
    };
    let load = load_app_config_from(&path);
    assert!(load.notice.is_none(), "{:?}", load.notice);
    assert_eq!(load.config, expected);
    save_app_config(&saving(&load.config), &path).unwrap();
    assert_eq!(load_app_config_from(&path).config, expected);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn recovered_credentials_do_not_turn_dates_into_api_keys() {
    let dir = scratch_dir("recover-key-types");
    let path = dir.join("data").join(KEYS_AXN2_FILE);
    let text = r#"kinochest/keys{
            omdb{api_key:^2026-11-24}
            tvdb{api_key:"keep" pin:null}
        }"#;
    fs::write(&path, text).unwrap();
    let imported = read_keys_from(&path).unwrap();
    assert!(imported.omdb_api_key.is_empty());
    assert_eq!(imported.tvdb_api_key, "keep");
    assert_eq!(fs::read_to_string(&path).unwrap(), text);
    let recovered = load_app_config(&dir);
    assert!(recovered.config.omdb_api_key.is_empty());
    assert_eq!(recovered.config.tvdb_api_key, "keep");
    assert_eq!(set_aside(&dir), [text]);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn blank_settings_allow_literal_discard_text_but_never_reinterpret_a_discard() {
    let text = r##"kinochest/keys{
            omdb{ api_key:"literal#_inside" }
            tvdb{ api_key:r#"literal#_raw"# pin: }
        }"##;
    let parsed = parse_keys(text).unwrap();
    assert_eq!(parsed.omdb_api_key, "literal#_inside");
    assert_eq!(parsed.tvdb_api_key, "literal#_raw");
    assert!(parsed.tvdb_pin.is_empty());
    let discarded = "kinochest/keys{ #_ omdb{api_key:\"ignored\"}\n tvdb{pin:} }";
    let reason = parse_keys(discarded).unwrap_err();
    assert!(protected_settings(SettingsFile::Keys, discarded, &reason));
}

#[test]
fn quoted_setting_names_keep_their_values_during_partial_recovery() {
    let dir = scratch_dir("recover-quoted-names");
    let path = dir.join(CONFIG_AXN2_FILE);
    let settings = r#"kinochest/config{
            'libraries'{'open':"films" 'library'{'path':"films" 'name':"Shelf"}}
            view{'layout':list covers:123}
        }"#;
    let keys = r#"kinochest/keys{'omdb'{'api_key':"keep"} tvdb{api_key:"other" pin:42}}"#;
    fs::write(&path, settings).unwrap();
    fs::write(keys_file_path(&path), keys).unwrap();
    assert_eq!(
        read_keys_from(&keys_file_path(&path)).unwrap().omdb_api_key,
        "keep"
    );
    let expected = AppConfig {
        libraries: vec![library("Shelf", "films")],
        active_directory: Some("films".into()),
        shelf_view: false,
        omdb_api_key: "keep".into(),
        tvdb_api_key: "other".into(),
        ..AppConfig::default()
    };
    assert_eq!(load_app_config_from(&path).config, expected);
    assert_eq!(keys_on_disk(&path), expected);
    assert_eq!(set_aside(&dir), [settings, keys]);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn literal_discard_text_does_not_block_recovery_of_an_unrelated_type_error() {
    let dir = scratch_dir("recover-discard-text");
    let path = dir.join(CONFIG_AXN2_FILE);
    let settings = r#"kinochest/config{
            libraries{open:"films" library{path:"films" name:"Film #_2"}}
            view{layout:list covers:123}
        }"#;
    let actual = r#"kinochest/config{
            libraries{#_ library{path:"discarded"} library{path:"films"}}
            view{layout:list covers:123}
        }"#;
    let reason = parse_config(actual).unwrap_err();
    assert!(protected_settings(SettingsFile::Config, actual, &reason));
    fs::write(&path, settings).unwrap();
    let loaded = load_app_config_from(&path).config;
    assert_eq!(loaded.libraries, [library("Film #_2", "films")]);
    assert_eq!(loaded.active_directory.as_deref(), Some("films"));
    assert!(!loaded.shelf_view);
    assert_eq!(set_aside(&dir), [settings]);
    assert_eq!(
        parse_config(&fs::read_to_string(&path).unwrap()).unwrap(),
        loaded
    );
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn recovery_keeps_multiline_and_anchored_values_when_another_field_has_the_wrong_type() {
    let dir = scratch_dir("recover-literals");
    let path = dir.join(CONFIG_AXN2_FILE);
    let preferences = r#"kinochest/config{
            libraries{open:&chosen "films" library{path:"films" name:"First
line"}}
            view{layout:&style list covers:123}
        }"#;
    let keys = r#"kinochest/keys{
            omdb{api_key:&key "keep"}
            tvdb{api_key:"line one
line two" pin:42}
        }"#;
    fs::write(&path, preferences).unwrap();
    fs::write(keys_file_path(&path), keys).unwrap();
    let expected = AppConfig {
        libraries: vec![library("First\nline", "films")],
        active_directory: Some("films".into()),
        shelf_view: false,
        omdb_api_key: "keep".into(),
        tvdb_api_key: "line one\nline two".into(),
        ..AppConfig::default()
    };
    let loaded = load_app_config_from(&path);
    assert_eq!(loaded.config, expected);
    assert_eq!(set_aside(&dir), [preferences, keys]);
    assert_eq!(keys_on_disk(&path), expected);
    assert!(load_app_config_from(&path).notice.is_none());
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn recovering_a_blank_field_preserves_other_literal_values() {
    let text = r###"kinochest/keys{
  omdb{ api_key: `demo label: code: value` }
  tmdb{ read_access_token: r##"one " label:
code: Élan"## }
  tvdb{ api_key: "first line
label: code: last" pin: }
}"###;
    let cut = without_empty_settings(text).expect("blank PIN");
    assert_eq!(cut, text.replace(" pin:", " "));
    let config = parse_keys(text).unwrap();
    assert_eq!(config.omdb_api_key, "demo label: code: value");
    assert_eq!(config.tmdb_read_access_token, "one \" label:\ncode: Élan");
    assert_eq!(config.tvdb_api_key, "first line\nlabel: code: last");
    assert!(config.tvdb_pin.is_empty());
    assert_eq!(parse_keys(&keys_text(&config).unwrap()).unwrap(), config);
}

#[test]
fn flat_settings_and_credentials_are_never_loaded_imported_or_rewritten() {
    let dir = scratch_dir("unsupported-layout");
    let path = dir.join(CONFIG_AXN2_FILE);
    let keys = keys_file_path(&path);
    let source = r#"{shelf_view:false omdb_api_key:"secret-value"}"#;
    for file in [&path, &keys] {
        fs::write(file, source).unwrap();
        assert!(read_keys_from(file).is_err());
    }
    let load = load_app_config_from(&path);
    assert_eq!(load.config, AppConfig::default());
    assert!(!load.notice.unwrap().contains("secret-value"));
    assert!(save_app_config(&saving_changed(&load.config, &[Setting::ShelfView]), &path).is_err());
    for file in [&path, &keys] {
        assert_eq!(fs::read_to_string(file).unwrap(), source);
    }
    assert!(set_aside(&dir).is_empty());
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn what_could_not_be_read_is_named_by_its_lines() {
    let with = |lines: Vec<usize>| Salvage {
        config: AppConfig::default(),
        unreadable_lines: lines,
    };
    assert_eq!(unread_part(&with(vec![2]), "r").0, "line 2 of it");
    assert_eq!(unread_part(&with(vec![7, 8]), "r").0, "lines 7 and 8 of it");
    assert_eq!(
        unread_part(&with(vec![2, 7, 8]), "r").0,
        "lines 2, 7 and 8 of it"
    );
    assert_eq!(
        unread_part(&with(Vec::new()), "missing field").0,
        "it as it is (missing field)"
    );
}

#[test]
fn settings_copied_in_before_the_first_save_are_used() {
    let dir = scratch_dir("config-first");
    let path = dir.join(CONFIG_AXN2_FILE);
    assert!(load_app_config_from(&path).missing);
    let theirs = AppConfig {
        omdb_api_key: "k".into(),
        ..AppConfig::default()
    };
    save_app_config_unchecked_for_test(&theirs, &path);
    let saved = save_app_config(&saving(&AppConfig::default()), &path).unwrap();
    assert_eq!(saved.config, theirs);
    assert!(saved.found_changed);
    assert_eq!(load_app_config_from(&path).config, theirs);
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn copied_keys_survive_adding_a_library_before_or_after_the_next_poll() {
    for check_first in [false, true] {
        let dir = scratch_dir(&format!("config-users-steps-{check_first}"));
        let path = dir.join(CONFIG_AXN2_FILE);
        assert!(load_app_config_from(&path).missing);
        let mut changes = SettingsChanges::default();
        let mut in_use = AppConfig::default();
        let (number, first_start) = changes.save(&in_use);
        save_app_config(&first_start, &path).unwrap();
        changes.written(number);

        save_app_config_unchecked_for_test(&keys_only_config(), &path);
        if check_first {
            match check_app_config(&path) {
                ConfigCheck::Changed(config, None) => assert_eq!(config, keys_only_config()),
                _ => panic!("the copied keys are read"),
            }
        }
        // Added before the app used them: its settings still have no keys.
        let downloads = library("Downloads", r"C:\Users\Someone\Downloads");
        in_use.active_directory = Some(downloads.path.clone());
        in_use.libraries.push(downloads.clone());
        changes.changed(Setting::ActiveDirectory);
        changes.library_added(downloads.clone());
        let (number, patch) = changes.save(&in_use);
        let saved = save_app_config(&patch, &path).unwrap();
        let expected = AppConfig {
            active_directory: Some(downloads.path.clone()),
            libraries: vec![downloads],
            ..keys_only_config()
        };
        assert_eq!(saved.config, expected, "check first: {check_first}");
        assert_eq!(saved.found_changed, !check_first);
        assert_eq!(load_app_config_from(&path).config, expected);
        // The keys in keys.axn2, the library in settings.axn2.
        assert_eq!(keys_on_disk(&path), expected);
        changes.written(number);
        // What the app uses from then on: the file's settings, nothing of its own pending.
        assert!(changes.is_empty());
        assert_eq!(changes.over(&in_use, &saved.config), expected);
        fs::remove_dir_all(&dir).ok();
    }
}

#[test]
fn every_setting_can_be_written() {
    // Each of `AppConfig`'s settings is a `Setting` (or the libraries): one added to it later
    // without one would never be written by a save.
    let all = AppConfig {
        omdb_api_key: "o".into(),
        omdb_key_added_unix_secs: 4,
        active_directory: Some("/a".into()),
        libraries: vec![library("a", "/a")],
        auto_scan_on_startup: false,
        ignore_samples_and_trailers: false,
        shelf_view: false,
        dark_mode: false,
        large_covers: false,
        tvdb_api_key: "t".into(),
        tvdb_pin: "1".into(),
        tvdb_key_added_unix_secs: 2,
        tmdb_read_access_token: "m".into(),
        tmdb_token_added_unix_secs: 3,
    };
    let mut changes = SettingsChanges::default();
    changes.changed_from(&AppConfig::default(), &all);
    changes.library_added(library("a", "/a"));
    assert_eq!(changes.over(&all, &AppConfig::default()), all);
    // And each is told apart: only what differs counts as changed.
    let mut one = SettingsChanges::default();
    let pin_only = AppConfig {
        tvdb_pin: "1".into(),
        ..AppConfig::default()
    };
    one.changed_from(&AppConfig::default(), &pin_only);
    assert_eq!(one.over(&pin_only, &all).tvdb_pin, "1");
    assert_eq!(
        one.over(&pin_only, &all),
        AppConfig {
            tvdb_pin: "1".into(),
            ..all.clone()
        }
    );
    assert_eq!(
        one.over(&AppConfig::default(), &all),
        AppConfig {
            tvdb_pin: String::new(),
            ..all
        },
        "the value written is the one in use when the save is made"
    );
}

#[test]
fn a_key_cleared_in_settings_is_written_empty() {
    let theirs = keys_only_config();
    let cleared = AppConfig {
        omdb_api_key: String::new(),
        ..keys_only_config()
    };
    let mut changes = SettingsChanges::default();
    changes.changed_from(&keys_only_config(), &cleared);
    assert_eq!(changes.over(&cleared, &theirs), cleared);
}

#[test]
fn explicit_library_group_controls_whether_preferences_retain_the_sidebar() {
    for (name, group, clear) in [
        ("no-list", "", false),
        ("clear-list", " libraries{open:null}", true),
        ("empty-list", " libraries{}", true),
    ] {
        let dir = scratch_dir(name);
        let path = dir.join(CONFIG_AXN2_FILE);
        let original = AppConfig {
            active_directory: Some("films".into()),
            libraries: vec![library("Films", "films")],
            ..AppConfig::default()
        };
        save_app_config_unchecked_for_test(&original, &path);
        assert_eq!(load_app_config_from(&path).config, original);
        fs::write(
            &path,
            format!("kinochest/config{{view{{layout:list}}{group}}}"),
        )
        .unwrap();
        let mut expected = if clear {
            AppConfig::default()
        } else {
            original.clone()
        };
        expected.shelf_view = false;
        assert!(
            matches!(check_app_config(&path), ConfigCheck::Changed(config, None) if config == expected)
        );
        expected.omdb_api_key = "key".into();
        fs::write(keys_file_path(&path), keys_text(&expected).unwrap()).unwrap();
        assert!(
            matches!(check_app_config(&path), ConfigCheck::Changed(config, None) if config == expected)
        );
        let saved = save_app_config(&saving(&original), &path).unwrap();
        assert_eq!(saved.config, expected);
        assert_eq!(keys_on_disk(&path), expected);
        fs::remove_dir_all(dir).unwrap();
    }
}

#[test]
fn library_aliases_share_the_first_spelling_and_removal_clears_selection() {
    let parsed = parse_config(
        r#"kinochest/config{libraries{
            open:"films/."
            library{name:"First" path:"films"}
            library{name:"Duplicate" path:"films/"}
        }}"#,
    )
    .unwrap();
    assert_eq!(parsed.libraries, [library("First", "films")]);
    assert_eq!(parsed.active_directory.as_deref(), Some("films"));
    let mut changes = SettingsChanges::default();
    changes.library_removed("films/");
    let over = changes.over(&AppConfig::default(), &parsed);
    assert!(over.libraries.is_empty());
    assert!(over.active_directory.is_none());
    changes.library_added(library("Reopened", "films"));
    changes.changed(Setting::ActiveDirectory);
    assert_eq!(
        changes.over(&parsed, &parsed).active_directory.as_deref(),
        Some("films")
    );
}

#[test]
fn confirmed_config_removal_resets_only_preferences_and_keeps_libraries() {
    let dir = scratch_dir("removed-preferences");
    let path = dir.join(CONFIG_AXN2_FILE);
    let expected = AppConfig {
        active_directory: Some("films".into()),
        libraries: vec![library("Films", "films")],
        omdb_api_key: "key".into(),
        ..AppConfig::default()
    };
    let original = AppConfig {
        shelf_view: false,
        ..expected.clone()
    };
    save_app_config_unchecked_for_test(&original, &path);
    assert_eq!(load_app_config_from(&path).config, original);
    fs::remove_file(&path).unwrap();
    match check_app_config(&path) {
        ConfigCheck::Changed(config, notice) => {
            assert_eq!(config, expected);
            assert_eq!(notice.as_deref(), Some(CONFIG_REMOVED_NOTICE));
        }
        _ => panic!("expected defaults after removal"),
    }
    assert!(matches!(check_app_config(&path), ConfigCheck::Unchanged));
    let saved = save_app_config(&saving(&original), &path).unwrap();
    assert_eq!(saved.config, expected);
    assert!(saved.notice.is_none());
    assert_eq!(keys_on_disk(&path), expected);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_queued_switch_cannot_select_an_externally_removed_library() {
    let mut ours = AppConfig {
        active_directory: Some("/b".into()),
        libraries: vec![library("A", "/a"), library("B", "/b")],
        ..AppConfig::default()
    };
    let mut changes = SettingsChanges::default();
    changes.changed(Setting::ActiveDirectory);
    let mut theirs = AppConfig {
        active_directory: Some("/a".into()),
        libraries: vec![library("A", "/a")],
        ..AppConfig::default()
    };
    assert_eq!(changes.over(&ours, &theirs), theirs);
    assert_eq!(
        changes.over(&ours, &AppConfig::default()),
        AppConfig::default()
    );
    changes.library_removed("/b");
    ours.active_directory = None;
    assert_eq!(changes.over(&ours, &theirs), theirs);
    theirs.active_directory = Some("/b".into());
    theirs.libraries.push(library("B", "/b"));
    assert!(changes.over(&ours, &theirs).active_directory.is_none());
    let mut removal = SettingsChanges::default();
    removal.library_removed("/b");
    ours.active_directory = Some("/a".into());
    assert_eq!(
        removal.over(&ours, &theirs).active_directory.as_deref(),
        Some("/a")
    );
    theirs.active_directory = Some("/c".into());
    theirs.libraries.push(library("C", "/c"));
    assert_eq!(
        removal.over(&ours, &theirs).active_directory.as_deref(),
        Some("/c")
    );
}

#[test]
fn libraries_added_and_removed_are_made_over_the_files_list() {
    let theirs = AppConfig {
        libraries: vec![library("X", "/x"), library("Y", "/y")],
        ..AppConfig::default()
    };
    let mut changes = SettingsChanges::default();
    changes.library_removed("/x");
    changes.library_added(library("Z", "/z"));
    changes.library_added(library("Y again", "/y"));
    let over = changes.over(&AppConfig::default(), &theirs);
    assert_eq!(over.libraries, vec![library("Y", "/y"), library("Z", "/z")]);
    // Removed and added back: there, at the end.
    changes.library_removed("/y");
    changes.library_added(library("Y", "/y"));
    let over = changes.over(&AppConfig::default(), &theirs);
    assert_eq!(over.libraries, vec![library("Z", "/z"), library("Y", "/y")]);
}

#[test]
fn changes_stay_until_a_save_that_writes_them_is_written() {
    let mut changes = SettingsChanges::default();
    let theirs = AppConfig::default();
    let mut in_use = AppConfig {
        shelf_view: false,
        ..AppConfig::default()
    };
    changes.changed(Setting::ShelfView);
    let (first, _) = changes.save(&in_use);
    // Changed after the first save was made: only a later save writes it.
    in_use.omdb_api_key = "k".into();
    changes.changed(Setting::OmdbApiKey);
    changes.library_added(library("A", "/a"));
    changes.written(first);
    let over = changes.over(&in_use, &theirs);
    assert!(
        over.shelf_view,
        "written by the first save: the file's value now"
    );
    assert_eq!(over.omdb_api_key, "k");
    assert_eq!(over.libraries, vec![library("A", "/a")]);
    // Failure before either write keeps every edit for the next save.
    let (failed, _) = changes.save(&in_use);
    changes.save_failed(failed);
    let (next, patch) = changes.save(&in_use);
    assert!(next > failed);
    assert_eq!(patch.apply(&theirs).omdb_api_key, "k");
    changes.written(next);
    assert!(changes.is_empty());
    // Changed again after a save was made: the save's number no longer clears it.
    changes.changed(Setting::ShelfView);
    let (one, _) = changes.save(&in_use);
    changes.changed(Setting::ShelfView);
    changes.written(one);
    assert!(!changes.is_empty());
}

#[test]
fn a_settings_file_caught_half_written_is_read_again() {
    let dir = scratch_dir("config-half-written");
    let path = dir.join(CONFIG_AXN2_FILE);
    assert!(load_app_config_from(&path).missing);
    save_app_config(&saving(&AppConfig::default()), &path).unwrap();
    // Being copied in: the first part is there, the rest comes a moment later.
    let copied = keys_only_config();
    fs::write(keys_file_path(&path), keys_text(&copied).unwrap()).unwrap();
    let settings = config_text(&copied).unwrap();
    let half = &settings[..settings.find("rescan_on_startup").unwrap()];
    fs::write(&path, half).unwrap();
    let finish = {
        let path = path.clone();
        thread::spawn(move || {
            thread::sleep(Duration::from_millis(300));
            fs::write(&path, settings).unwrap();
        })
    };
    let switched = AppConfig {
        shelf_view: true,
        ..AppConfig::default()
    };
    let saved = save_app_config(&saving_changed(&switched, &[Setting::ShelfView]), &path).unwrap();
    finish.join().unwrap();
    assert_eq!(
        saved.config,
        AppConfig {
            shelf_view: true,
            ..keys_only_config()
        }
    );
    assert!(saved.notice.is_none(), "nothing was taken for damaged");
    assert!(set_aside(&dir).is_empty());
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn quoted_text_is_left_out_of_reasons() {
    // Do not rely on how the parser quotes its diagnostics.
    for text in [
        r#"kinochest/config{scanning{rescan_on_startup:"secret-value"}}"#,
        r#"kinochest/config{libraries{open:$secret_value}}"#,
        r#"kinochest/config{libraries{open:"secret-value}}"#,
    ] {
        let reason = parse_config(text).unwrap_err();
        assert!(!reason.contains("secret"), "{reason}");
    }
}

#[test]
fn importing_keys_preserves_the_source_and_pairs_a_pin_with_its_key() {
    let dir = scratch_dir("import-damaged");
    let file = dir.join(KEYS_AXN2_FILE);
    let source = "\u{feff}kinochest/keys{\r\n  omdb{api_key:\"omdb-k\"}\r\n  stray\r\n  \
                  tvdb{api_key:\" tvdb-k \" pin:\"1234\"}\r\n}\r\n";
    fs::write(&file, source).unwrap();
    let keys = read_keys_from(&file).unwrap();
    assert_eq!(keys.omdb_api_key, "omdb-k");
    assert_eq!(keys.tvdb_api_key, "tvdb-k");
    assert_eq!(keys.tvdb_pin, "1234");
    assert_eq!(fs::read_to_string(&file).unwrap(), source);

    let pin_only = r#"kinochest/keys{omdb{api_key:"omdb-k"} tvdb{pin:"1234"}}"#;
    fs::write(&file, pin_only).unwrap();
    let keys = read_keys_from(&file).unwrap();
    assert!(keys.tvdb_api_key.is_empty() && keys.tvdb_pin.is_empty());
    assert_eq!(keys.names(), ["OMDb"]);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_file_without_keys_imports_none_and_never_quotes_it() {
    let dir = scratch_dir("import-none");
    let file = dir.join(KEYS_AXN2_FILE);
    fs::write(&file, "kinochest/keys{}").unwrap();
    assert_eq!(read_keys_from(&file).unwrap_err(), "it holds no keys");
    fs::write(&file, "secret-key-123 is { not a setting").unwrap();
    let reason = read_keys_from(&file).unwrap_err();
    assert_eq!(reason, "it is not a KinoChest keys file");
    fs::write(&file, [0xff, 0xfe, 0x00, 0x7b]).unwrap();
    assert_eq!(read_keys_from(&file).unwrap_err(), "it is not UTF-8 text");
    fs::write(&file, vec![b' '; 1024 * 1024 + 1]).unwrap();
    assert_eq!(
        read_keys_from(&file).unwrap_err(),
        "it is too large to be a KinoChest keys file"
    );
    assert!(read_keys_from(&dir.join("missing.axn2")).is_err());
    // Nor does showing the keys in a log.
    let keys = ImportedKeys {
        omdb_api_key: "omdb-secret".into(),
        ..ImportedKeys::default()
    };
    assert_eq!(format!("{keys:?}"), "ImportedKeys(OMDb)");
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_keys_are_kept_in_keys_axn2_and_only_once_there_are_some() {
    let dir = scratch_dir("keys-file");
    let path = dir.join(CONFIG_AXN2_FILE);
    let keys_path = keys_file_path(&path);
    assert!(load_app_config_from(&path).missing);
    // No keys yet: no keys file.
    save_app_config(&saving(&AppConfig::default()), &path).unwrap();
    assert!(path.exists() && !keys_path.exists());
    // A key saved in Settings: every key has its line, the empty ones too.
    let keyed = AppConfig {
        omdb_api_key: "omdb-k".into(),
        ..AppConfig::default()
    };
    save_app_config(&saving_changed(&keyed, &[Setting::OmdbApiKey]), &path).unwrap();
    let text = fs::read_to_string(&keys_path).unwrap();
    for line in [
        "    api_key: \"omdb-k\"",
        "    read_access_token: \"\"",
        "    api_key: \"\"",
        "    pin:     \"\"",
    ] {
        assert!(text.lines().any(|l| l == line), "{line:?} in {text}");
    }
    assert_eq!(keys_on_disk(&path), keyed);
    // Cleared: written empty, and the file stays.
    save_app_config(
        &saving_changed(&AppConfig::default(), &[Setting::OmdbApiKey]),
        &path,
    )
    .unwrap();
    assert_eq!(keys_on_disk(&path), AppConfig::default());
    assert!(keys_path.exists());
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn removing_the_keys_file_clears_credentials_once_even_with_a_queued_save() {
    let dir = scratch_dir("keys-removed-poll");
    let path = dir.join(CONFIG_AXN2_FILE);
    let keys_path = keys_file_path(&path);
    save_app_config_unchecked_for_test(&keys_only_config(), &path);
    let mut before = load_app_config_from(&path).config;
    let mut expected = with_all_keys(before.clone(), &AppConfig::default());
    before.dark_mode = !before.dark_mode;
    let queued = saving_changed(&before, &[Setting::DarkMode]);

    fs::remove_file(&keys_path).unwrap();
    match check_app_config(&path) {
        ConfigCheck::Changed(config, notice) => {
            assert_eq!(config, expected);
            assert_eq!(notice.as_deref(), Some(KEYS_REMOVED_NOTICE));
        }
        _ => panic!("expected the removal to clear credentials"),
    }
    assert!(matches!(check_app_config(&path), ConfigCheck::Unchanged));

    // Removed preferences reset to defaults, but the queued edit still applies.
    fs::remove_file(&path).unwrap();
    expected = AppConfig {
        dark_mode: before.dark_mode,
        ..AppConfig::default()
    };
    let saved = save_app_config(&queued, &path).unwrap();
    assert_eq!(saved.config, expected);
    assert_eq!(saved.notice.as_deref(), Some(CONFIG_REMOVED_NOTICE));
    assert!(!keys_path.exists());
    // A damaged replacement must not fall back to the credentials in the
    // old queued snapshot. The original damaged document is recoverable.
    let damaged = "kinochest/keys{omdb{api_key:12345}}";
    fs::write(&keys_path, damaged).unwrap();
    let repaired = save_app_config(&queued, &path).unwrap();
    assert_eq!(repaired.config, expected);
    assert_eq!(keys_on_disk(&path), expected);
    assert_eq!(set_aside(&dir), [damaged]);
    fs::write(&keys_path, keys_text(&before).unwrap()).unwrap();
    let restored = with_all_keys(expected, &before);
    assert!(
        matches!(check_app_config(&path), ConfigCheck::Changed(config, None) if config == restored)
    );
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn retry_preserves_external_credentials_after_a_partial_save() {
    let dir = scratch_dir("retry-keys");
    let path = dir.join(CONFIG_AXN2_FILE);
    let keys_path = keys_file_path(&path);
    let original = load_app_config_from(&path).config;
    let mut local = AppConfig {
        omdb_api_key: "mine".into(),
        dark_mode: false,
        ..original.clone()
    };
    let mut changes = SettingsChanges::default();
    changes.changed_from(&original, &local);
    let (first_number, first) = changes.save(&local);
    let external = AppConfig {
        omdb_api_key: "replacement".into(),
        large_covers: true,
        ..original
    };
    // Another editor wins the preferences race after our keys are committed.
    let failed = save_settings_pair(&first, &path, || {
        fs::write(&path, config_text(&external).unwrap()).unwrap();
    });
    assert!(failed.is_err());
    assert_eq!(keys_on_disk(&path).omdb_api_key, "mine");
    fs::write(&keys_path, keys_text(&external).unwrap()).unwrap();
    changes.save_failed(first_number);
    let visible = changes.over(&local, &external);
    assert_eq!(visible.omdb_api_key, "replacement");
    assert!(!visible.dark_mode);
    assert!(visible.large_covers);

    let (number, retry) = changes.save(&local);
    let saved = save_app_config(&retry, &path).unwrap();
    assert!(saved.found_changed);
    assert_eq!(saved.config.omdb_api_key, "replacement");
    assert!(!saved.config.dark_mode);
    assert!(saved.config.large_covers);
    assert_eq!(keys_on_disk(&path), saved.config);
    changes.written(number);
    assert!(changes.is_empty());

    // A new deliberate edit still belongs to the next save.
    local.omdb_api_key = "mine-again".into();
    changes.changed(Setting::OmdbApiKey);
    let (_, next) = changes.save(&local);
    save_app_config(&next, &path).unwrap();
    // A delayed failure can acknowledge only its own generation.
    changes.save_failed(first_number);
    assert_eq!(changes.over(&local, &external).omdb_api_key, "mine-again");
    assert_eq!(keys_on_disk(&path).omdb_api_key, "mine-again");
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_queued_save_cannot_recreate_credentials_removed_after_their_first_commit() {
    let dir = scratch_dir("removed-after-commit");
    let path = dir.join(CONFIG_AXN2_FILE);
    let keys_path = keys_file_path(&path);
    let mut local = load_app_config_from(&path).config;
    let mut changes = SettingsChanges::default();
    local.omdb_api_key = "removed".into();
    changes.changed(Setting::OmdbApiKey);
    let (_, first) = changes.save(&local);
    local.large_covers = true;
    changes.changed(Setting::LargeCovers);
    let (_, queued) = changes.save(&local);
    let failed = save_settings_pair(&first, &path, || {
        fs::remove_file(&keys_path).unwrap();
    });
    assert!(failed.is_err());
    let saved = save_app_config(&queued, &path).unwrap();
    assert!(!has_keys(&saved.config));
    assert!(saved.config.large_covers);
    assert_eq!(saved.notice.as_deref(), Some(KEYS_REMOVED_NOTICE));
    assert!(!keys_path.exists());
    assert_eq!(load_app_config_from(&path).config, saved.config);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_save_detecting_removal_applies_only_deliberate_key_edits() {
    let dir = scratch_dir("keys-removed-save");
    let path = dir.join(CONFIG_AXN2_FILE);
    let keys_path = keys_file_path(&path);
    save_app_config_unchecked_for_test(&keys_only_config(), &path);
    let mut edited = load_app_config_from(&path).config;
    edited.omdb_api_key = "new-key".into();
    let patch = saving_changed(&edited, &[Setting::OmdbApiKey]);
    fs::remove_file(&keys_path).unwrap();
    fs::remove_file(&path).unwrap();
    let saved = save_app_config(&patch, &path).unwrap();
    assert!(saved.found_changed);
    assert_eq!(
        saved.notice.unwrap(),
        format!("{KEYS_REMOVED_NOTICE} {CONFIG_REMOVED_NOTICE}")
    );
    assert_eq!(saved.config.omdb_api_key, "new-key");
    assert!(saved.config.tvdb_api_key.is_empty());
    assert!(saved.config.tvdb_pin.is_empty());
    assert!(saved.config.tmdb_read_access_token.is_empty());
    assert_eq!(keys_on_disk(&path), saved.config);
    assert!(matches!(check_app_config(&path), ConfigCheck::Unchanged));
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_brief_gap_during_replacement_uses_the_new_keys() {
    let dir = scratch_dir("keys-replaced");
    let path = dir.join(CONFIG_AXN2_FILE);
    let keys_path = keys_file_path(&path);
    save_app_config_unchecked_for_test(&keys_only_config(), &path);
    let mut replacement = load_app_config_from(&path).config;
    replacement.omdb_api_key = "replacement".into();
    let text = keys_text(&replacement).unwrap();
    fs::remove_file(&keys_path).unwrap();
    let writer = thread::spawn(move || {
        thread::sleep(SETTINGS_READ_PAUSE / 2);
        fs::write(keys_path, text).unwrap();
    });
    let checked = check_app_config(&path);
    writer.join().unwrap();
    assert!(matches!(checked, ConfigCheck::Changed(config, None) if config == replacement));
    assert!(matches!(check_app_config(&path), ConfigCheck::Unchanged));
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_keys_file_copied_into_a_new_copy_is_used() {
    // Before the first start.
    let dir = scratch_dir("keys-before-start");
    let path = dir.join(CONFIG_AXN2_FILE);
    let keys_path = keys_file_path(&path);
    let keys = keys_text(&keys_only_config()).unwrap();
    fs::write(&keys_path, &keys).unwrap();
    let load = load_app_config_from(&path);
    assert!(load.missing && load.notice.is_none());
    assert_eq!(load.config, with_the_keys(AppConfig::default()));
    // The first start writes the settings file, and leaves the keys file as it is.
    save_app_config(&saving(&load.config), &path).unwrap();
    assert_eq!(fs::read_to_string(&keys_path).unwrap(), keys);
    assert!(!has_keys(
        &parse_config(&fs::read_to_string(&path).unwrap()).unwrap()
    ));
    fs::remove_dir_all(&dir).ok();

    // While the app runs: read at the next check, and kept by the next save.
    let dir = scratch_dir("keys-while-running");
    let path = dir.join(CONFIG_AXN2_FILE);
    assert!(load_app_config_from(&path).missing);
    save_app_config(&saving(&AppConfig::default()), &path).unwrap();
    fs::write(keys_file_path(&path), &keys).unwrap();
    match check_app_config(&path) {
        ConfigCheck::Changed(theirs, None) => {
            assert_eq!(theirs, with_the_keys(AppConfig::default()));
        }
        _ => panic!("the keys copied in are read"),
    }
    assert!(matches!(check_app_config(&path), ConfigCheck::Unchanged));
    let videos = library("Videos", r"C:\Videos");
    let mut changes = SettingsChanges::default();
    changes.library_added(videos.clone());
    let (_, patch) = changes.save(&AppConfig::default());
    let saved = save_app_config(&patch, &path).unwrap();
    let expected = AppConfig {
        libraries: vec![videos],
        ..with_the_keys(AppConfig::default())
    };
    assert_eq!(saved.config, expected);
    assert_eq!(keys_on_disk(&path), expected);
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn keys_are_imported_from_a_keys_file() {
    let dir = scratch_dir("import-keys-file");
    let file = dir.join(KEYS_AXN2_FILE);
    fs::write(&file, keys_text(&keys_only_config()).unwrap()).unwrap();
    let keys = read_keys_from(&file).unwrap();
    assert_eq!(keys.names(), ["OMDb", "TVDb", "TMDB"]);
    assert_eq!(keys.omdb_api_key, "omdb-k");
    fs::write(
        &file,
        r#"kinochest/keys{omdb{api_key:"omdb-k"} tvdb{pin:}}"#,
    )
    .unwrap();
    assert_eq!(read_keys_from(&file).unwrap().names(), ["OMDb"]);
    // A keys document with a string left open: the keys that can be read.
    let damaged = keys_text(&keys_only_config())
        .unwrap()
        .replace("\"tvdb-k\"", "\"tvdb-k");
    fs::write(&file, damaged).unwrap();
    let keys = read_keys_from(&file).unwrap();
    assert_eq!(keys.names(), ["OMDb", "TMDB"]);
    assert_eq!(keys.tmdb_read_access_token, "eyJ.fake.token");
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_keys_file_is_an_axon_document_spaced_out_to_be_read() {
    let keys = AppConfig {
        omdb_api_key: "omdb-k".into(),
        tmdb_read_access_token: "eyJ.fake.token".into(),
        tvdb_api_key: "tvdb-k".into(),
        tvdb_pin: "1234".into(),
        ..AppConfig::default()
    };
    let text = keys_text(&keys).unwrap();
    assert_eq!(
        text,
        "axon{edition:\"2026\"}

# The keys KinoChest looks titles and posters up with.
# They are kept here in plain text, so keep this file private.

kinochest/keys{
  # OMDb API Key, for movies and IMDb ratings (a free key from omdbapi.com)
  omdb{
    api_key: \"omdb-k\"
  }

  # TMDB API Read Access Token, for movies, TV shows and posters
  # (the long token on themoviedb.org, not the API Key)
  tmdb{
    read_access_token: \"eyJ.fake.token\"
  }

  # TVDb API Key and PIN, for TV shows
  # (the PIN only for a subscriber-supported key)
  tvdb{
    api_key: \"tvdb-k\"
    pin:     \"1234\"
  }
}
"
    );
    // AXON 2026: the header is the edition's, and the document a kinochest/keys node with a
    // node for each service. It reads back as the keys and nothing else.
    let document = serde_axon::from_str_value_with(&text, axon_parser_options()).unwrap();
    let Value::Node(node) = &document else {
        panic!("a node")
    };
    assert_eq!(node.name, KEYS_NODE);
    let services: Vec<&str> = node
        .children
        .iter()
        .filter_map(|child| match child {
            Value::Node(service) => Some(service.name.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(services, ["omdb", "tmdb", "tvdb"]);
    assert_eq!(parse_keys(&text).unwrap(), keys);
    // With no keys, every key still has its line, empty.
    let empty = keys_text(&AppConfig::default()).unwrap();
    assert_eq!(
        empty.matches(": \"\"").count() + empty.matches(":     \"\"").count(),
        4
    );
    assert_eq!(parse_keys(&empty).unwrap(), AppConfig::default());
    // A key with text that needs escaping is spelt as AXON spells it, and reads back as it was.
    let awkward = AppConfig {
        omdb_api_key: "a \"quoted\" key\\with a backslash".into(),
        tvdb_pin: "tab\there".into(),
        ..AppConfig::default()
    };
    let text = keys_text(&awkward).unwrap();
    assert!(
        text.contains(r#"api_key: "a \"quoted\" key\\with a backslash""#),
        "{text}"
    );
    assert_eq!(parse_keys(&text).unwrap(), awkward);
}

#[test]
fn a_keys_document_is_read_however_it_is_laid_out_by_hand() {
    let keys = AppConfig {
        omdb_api_key: "omdb-k".into(),
        tmdb_read_access_token: "eyJ.fake.token".into(),
        tvdb_api_key: "tvdb-k".into(),
        ..AppConfig::default()
    };
    // No header or comments; services and keys in another order and spaced otherwise; a PIN
    // that is null (not set); and a service and a key KinoChest does not know, passed over.
    let by_hand = "kinochest/keys {
  tvdb { pin: null api_key:\"tvdb-k\" }
  fanart{ api_key:\"fanart-k\" }
  tmdb{
    read_access_token : \"eyJ.fake.token\"
    expires: ^2027-01-01
  }
  omdb{ api_key:\"omdb-k\" }
}
";
    assert_eq!(parse_keys(by_hand).unwrap(), keys);
    // A key with nothing after its colon is not set.
    let emptied = keys_text(&keys)
        .unwrap()
        .replace("api_key: \"omdb-k\"", "api_key:");
    let without_omdb = AppConfig {
        omdb_api_key: String::new(),
        ..keys.clone()
    };
    assert_eq!(parse_keys(&emptied).unwrap(), without_omdb);
    // Windows line endings, and tabs for spaces.
    let crlf = keys_text(&keys)
        .unwrap()
        .replace('\n', "\r\n")
        .replace("  ", "\t");
    assert_eq!(parse_keys(&crlf).unwrap(), keys);
}

#[test]
fn a_file_that_is_not_a_keys_document_is_not_taken_for_one() {
    for (text, reason) in [
        (
            "kinochest/settings{\n  omdb{ api_key:\"omdb-k\" }\n}\n",
            "it is not a kinochest/keys document",
        ),
        ("[\"omdb-k\"]\n", "it is not a kinochest/keys document"),
        (
            "axon{edition:\"2027\"}\nkinochest/keys{}\n",
            "unsupported-profile-feature at line 1",
        ),
        (
            "kinochest/keys{\n  omdb{ api_key:12345 }\n}\n",
            "the omdb api_key is not text",
        ),
    ] {
        assert_eq!(parse_keys(text).unwrap_err(), reason, "{text}");
    }
    // An unrelated document stays in place for correction.
    let dir = scratch_dir("keys-not-a-document");
    let path = dir.join(CONFIG_AXN2_FILE);
    save_app_config_unchecked_for_test(&AppConfig::default(), &path);
    let other = "kinochest/settings{\n  omdb{ api_key:\"omdb-k\" }\n}\n";
    fs::write(keys_file_path(&path), other).unwrap();
    let load = load_app_config_from(&path);
    assert!(!has_keys(&load.config));
    let notice = load.notice.expect("said");
    assert!(
        notice.contains("could not be parsed (it is not a kinochest/keys document)"),
        "{notice}"
    );
    assert_no_keys(&notice);
    assert_eq!(fs::read_to_string(keys_file_path(&path)).unwrap(), other);
    assert!(set_aside(&dir).is_empty());
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_damaged_keys_document_keeps_what_can_be_read_and_never_quotes_it() {
    let dir = scratch_dir("keys-document-damaged");
    let path = dir.join(CONFIG_AXN2_FILE);
    let keys_path = keys_file_path(&path);
    save_app_config_unchecked_for_test(&AppConfig::default(), &path);
    // TVDb's key without its quotes, and a stray word between two services.
    let damaged = keys_text(&keys_only_config())
        .unwrap()
        .replace("api_key: \"tvdb-k\"", "api_key: tvdb-unquoted")
        .replace("  tmdb{", "  leftover\n  tmdb{");
    fs::write(&keys_path, &damaged).unwrap();
    let line_of = |part: &str| damaged.lines().position(|l| l.contains(part)).unwrap() + 1;
    let load = load_app_config_from(&path);
    assert_eq!(load.config.omdb_api_key, "omdb-k");
    assert_eq!(load.config.tmdb_read_access_token, "eyJ.fake.token");
    assert_eq!(load.config.tvdb_api_key, "");
    let notice = load.notice.expect("said");
    let lines = format!(
        "cannot read lines {} and {} of it",
        line_of("leftover"),
        line_of("tvdb-unquoted")
    );
    assert!(notice.starts_with("Keys file "), "{notice}");
    assert!(notice.contains(&lines), "{notice}");
    for part in ["omdb-k", "tvdb-unquoted", "eyJ.fake.token", "leftover"] {
        assert!(!notice.contains(part), "{notice}");
    }
    // Rewritten as a keys document that parses, and the original kept aside.
    assert_eq!(keys_on_disk(&path), load.config);
    assert_eq!(set_aside(&dir), vec![damaged]);
    assert!(load_app_config_from(&path).notice.is_none());
    fs::remove_dir_all(&dir).ok();
}

/// Settings with something in every one: two libraries (a Windows and a NAS folder), one of
/// them open, the scanning options and view the other way from their defaults, and when keys
/// were added.
fn every_setting_set() -> AppConfig {
    AppConfig {
        active_directory: Some(r"D:\Videos".into()),
        libraries: vec![library("Videos", r"D:\Videos"), library("TV", r"\\NAS\TV")],
        auto_scan_on_startup: false,
        ignore_samples_and_trailers: true,
        shelf_view: false,
        dark_mode: false,
        large_covers: true,
        omdb_key_added_unix_secs: 1_795_561_700,
        tvdb_key_added_unix_secs: 1_795_561_840,
        tmdb_token_added_unix_secs: 1_795_561_999,
        ..AppConfig::default()
    }
}

#[test]
fn the_settings_file_is_an_axon_document_spaced_out_to_be_read() {
    let config = every_setting_set();
    let text = config_text(&config).unwrap();
    assert_eq!(
        text,
        r#"axon{edition:"2026"}

# KinoChest's settings: its libraries, and what was chosen in Settings and on the toolbar.
# The keys are in data/keys.axn2.

kinochest/config{
  # The libraries, and the one KinoChest opens at startup (the last one open)
  libraries{
    open: "D:\\Videos"

    library{
      name: "Videos"
      path: "D:\\Videos"
    }

    library{
      name: "TV"
      path: "\\\\NAS\\TV"
    }
  }

  # From Settings: rescan the last library at startup, and ignore samples, trailers,
  # and other extras
  scanning{
    rescan_on_startup: false
    ignore_extras:     true
  }

  # How a library is shown: on shelves or as a list (the toolbar's Shelf and List), and
  # from Settings, dark or light (Appearance) with normal or large covers and rows (Size)
  view{
    layout:     list
    appearance: light
    covers:     large
  }

  # When an OMDb key, a TMDB token and a TVDb key were added (in UTC): the videos
  # left unmatched before then are looked up with them at the next scan
  lookups{
    omdb_key_added:   ^2026-11-24T23:08:20Z
    tmdb_token_added: ^2026-11-24T23:13:19Z
    tvdb_key_added:   ^2026-11-24T23:10:40Z
  }
}
"#
    );
    // AXON 2026: the document a kinochest/config node with a node for each group, the
    // choices words and the times date-times. It reads back as the settings.
    let document = serde_axon::from_str_value_with(&text, axon_parser_options()).unwrap();
    let Value::Node(node) = &document else {
        panic!("a node")
    };
    assert_eq!(node.name, CONFIG_NODE);
    let groups: Vec<&str> = node
        .children
        .iter()
        .filter_map(|child| match child {
            Value::Node(group) => Some(group.name.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(groups, ["libraries", "scanning", "view", "lookups"]);
    assert_eq!(parse_config(&text).unwrap(), config);
    // The defaults: no library open (null), none added, the choices' defaults, and keys
    // never added (null).
    let defaults = config_text(&AppConfig::default()).unwrap();
    for line in [
        "  libraries{\n    open: null\n  }\n",
        "    rescan_on_startup: true\n    ignore_extras:     true\n",
        "    layout:     shelf\n    appearance: dark\n    covers:     normal\n",
        "    omdb_key_added:   null\n    tmdb_token_added: null\n    tvdb_key_added:   null\n",
    ] {
        assert!(defaults.contains(line), "{line:?} in {defaults}");
    }
    assert_eq!(parse_config(&defaults).unwrap(), AppConfig::default());
    // Text that needs escaping, in a library's name and folder.
    let awkward = AppConfig {
        libraries: vec![library("The \"Best\" Films", r"E:\Films\#1")],
        ..AppConfig::default()
    };
    let text = config_text(&awkward).unwrap();
    assert!(text.contains(r#"name: "The \"Best\" Films""#), "{text}");
    assert!(text.contains(r#"path: "E:\\Films\\#1""#), "{text}");
    assert_eq!(parse_config(&text).unwrap(), awkward);
}

#[test]
fn the_readmes_settings_examples_are_what_the_app_writes() {
    let readme = include_str!("../../../../REFERENCE.md");
    let config = AppConfig {
        active_directory: Some(r"D:\Videos".into()),
        libraries: vec![library("Videos", r"D:\Videos"), library("TV", r"\\NAS\TV")],
        omdb_key_added_unix_secs: 1_795_561_700,
        tvdb_key_added_unix_secs: 1_795_561_840,
        tmdb_token_added_unix_secs: 1_795_561_999,
        ..AppConfig::default()
    };
    let example = format!("```\n{}```", config_text(&config).unwrap());
    assert!(readme.contains(&example), "{example}");
    let keys = AppConfig {
        omdb_api_key: "…".into(),
        tmdb_read_access_token: "…".into(),
        tvdb_api_key: "…".into(),
        ..AppConfig::default()
    };
    let example = format!("```\n{}```", keys_text(&keys).unwrap());
    assert!(readme.contains(&example), "{example}");
}

#[test]
fn a_settings_document_is_read_however_it_is_laid_out_by_hand() {
    // No header or comments; groups and settings in another order and spaced otherwise; the
    // open library deleted (nothing after its colon, before the libraries' nodes); a choice
    // as a string, and one null (its default); a date for a time, and a time as seconds; a
    // library with no folder, passed over; and a group and settings KinoChest does not know,
    // passed over.
    let by_hand = r#"kinochest/config {
  view{ appearance: null  layout: "list"  covers: "large" }
  lookups{
    tvdb_key_added:   ^2026-11-24
    tmdb_token_added: 1795561999
  }
  future{ wish: "passed over" }
  libraries{
    open:

    library{ path: "D:\\Videos" name: "Videos" }
    library{ name: "No folder" }
    library{ name: "TV" path: "\\\\NAS\\TV" colour: "blue" }
  }
  scanning{ rescan_on_startup: false }
}
"#;
    let expected = AppConfig {
        active_directory: None,
        dark_mode: true,
        omdb_key_added_unix_secs: 0,
        tvdb_key_added_unix_secs: 1_795_478_400,
        ..every_setting_set()
    };
    assert_eq!(parse_config(by_hand).unwrap(), expected);
    // A time at an offset, and one with none (taken as UTC).
    for written in ["^2026-11-24T16:10:40-07:00", "^2026-11-24T23:10:40"] {
        let text = config_text(&every_setting_set())
            .unwrap()
            .replace("^2026-11-24T23:10:40Z", written);
        assert_eq!(
            parse_config(&text).unwrap(),
            every_setting_set(),
            "{written}"
        );
    }
    // Windows line endings, and tabs for spaces.
    let crlf = config_text(&every_setting_set())
        .unwrap()
        .replace('\n', "\r\n")
        .replace("  ", "\t");
    assert_eq!(parse_config(&crlf).unwrap(), every_setting_set());
}

#[test]
fn times_are_written_as_utc_date_times_and_read_back() {
    for (secs, written) in [
        (0, "^1970-01-01T00:00:00Z"),
        (951_782_400, "^2000-02-29T00:00:00Z"),
        (1_795_561_840, "^2026-11-24T23:10:40Z"),
        (4_107_542_399, "^2100-02-28T23:59:59Z"),
    ] {
        let value = utc_date_time(secs);
        assert_eq!(serde_axon::writer::to_string(&value).unwrap(), written);
        assert_eq!(moment(&value), Some(secs), "{written}");
    }
    // Every day from 1970 to 2400 (each at a different second of its day) reads back.
    let mut secs = 0;
    while secs < 13_569_465_600 {
        assert_eq!(moment(&utc_date_time(secs)), Some(secs));
        secs += 86_399;
    }
    let parsed = |text: &str| serde_axon::from_str_value_with(text, axon_parser_options()).unwrap();
    assert_eq!(moment(&parsed("^1969-12-31T23:59:59Z")), None);
    assert_eq!(moment(&parsed("^12:00:00")), None);
    assert_eq!(moment(&parsed("null")), Some(0));
    assert_eq!(moment(&parsed("\"today\"")), None);
}

#[test]
fn a_damaged_settings_document_keeps_what_can_be_read() {
    let dir = scratch_dir("config-document-damaged");
    let path = dir.join(CONFIG_AXN2_FILE);
    // A yes-or-no that is neither, a folder's string left open, and a stray word.
    let damaged = config_text(&every_setting_set())
        .unwrap()
        .replace("rescan_on_startup: false", "rescan_on_startup: maybe")
        .replace(r#"path: "\\\\NAS\\TV""#, r#"path: "\\\\NAS\\TV"#)
        .replace("  view{", "  leftover\n  view{");
    fs::write(&path, &damaged).unwrap();
    let line_of = |part: &str| damaged.lines().position(|l| l.contains(part)).unwrap() + 1;
    let load = load_app_config_from(&path);
    // The TV library is lost with its folder, and the rescan option keeps its default.
    let expected = AppConfig {
        libraries: vec![library("Videos", r"D:\Videos")],
        auto_scan_on_startup: true,
        ..every_setting_set()
    };
    assert_eq!(load.config, expected);
    let notice = load.notice.expect("said");
    let lines = format!(
        "cannot read lines {}, {} and {} of it",
        line_of("NAS"),
        line_of("maybe"),
        line_of("leftover")
    );
    assert!(notice.starts_with("Settings file "), "{notice}");
    assert!(notice.contains(&lines), "{notice}");
    // Rewritten as a config document that parses, and the original kept aside.
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        config_text(&expected).unwrap()
    );
    assert_eq!(set_aside(&dir), vec![damaged]);
    assert!(load_app_config_from(&path).notice.is_none());
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_file_that_is_not_a_settings_document_is_not_taken_for_one() {
    for text in [
        "kinochest/keys{\n  omdb{ api_key:\"omdb-k\" }\n}\n",
        "[\"D:\\\\Videos\"]\n",
    ] {
        assert_eq!(
            parse_config(text).unwrap_err(),
            "it is not a kinochest/config document",
            "{text}"
        );
    }
    assert_eq!(
        parse_config("kinochest/config{\n  view{ layout: sideways }\n}\n").unwrap_err(),
        "the view layout is of the wrong kind"
    );
    // Only a keys document can be imported.
    let dir = scratch_dir("import-config-document");
    let file = dir.join(CONFIG_AXN2_FILE);
    fs::write(&file, config_text(&every_setting_set()).unwrap()).unwrap();
    assert_eq!(
        read_keys_from(&file).unwrap_err(),
        "it is not a KinoChest keys file"
    );
    fs::remove_dir_all(&dir).ok();
}

/// `config` with the keys of [`keys_only_config`].
fn with_the_keys(config: AppConfig) -> AppConfig {
    with_all_keys(config, &keys_only_config())
}

#[cfg(unix)]
#[test]
fn a_disconnected_keys_link_is_not_a_confirmed_removal() {
    use std::os::unix::fs::symlink;
    let dir = scratch_dir("disconnected-link");
    let path = dir.join(CONFIG_AXN2_FILE);
    let link = keys_file_path(&path);
    let target = dir.join("shared.axn2");
    let original = keys_only_config();
    save_app_config_unchecked_for_test(&original, &path);
    fs::rename(&link, &target).unwrap();
    symlink(&target, &link).unwrap();
    assert_eq!(load_app_config_from(&path).config, original);
    fs::remove_file(&target).unwrap();

    assert!(matches!(check_app_config(&path), ConfigCheck::Unchanged));
    let mut local = original.clone();
    local.omdb_api_key.clear();
    assert!(save_app_config(&saving_changed(&local, &[Setting::OmdbApiKey]), &path).is_err());
    assert_eq!(fs::read_link(&link).unwrap(), target);
    fs::write(&target, keys_text(&original).unwrap()).unwrap();
    assert!(matches!(check_app_config(&path), ConfigCheck::Changed(c, None) if c == original));
    fs::remove_dir_all(dir).unwrap();
}

#[cfg(unix)]
#[test]
fn editing_linked_settings_does_not_silently_replace_the_link() {
    use std::os::unix::fs::symlink;
    let dir = scratch_dir("linked-preferences");
    let path = dir.join(CONFIG_AXN2_FILE);
    let target = dir.join("shared.axn2");
    let original = config_text(&AppConfig::default()).unwrap();
    fs::write(&target, &original).unwrap();
    symlink(&target, &path).unwrap();
    let mut local = load_app_config_from(&path).config;
    local.shelf_view = false;
    assert!(save_app_config(&saving_changed(&local, &[Setting::ShelfView]), &path).is_err());
    assert_eq!(fs::read_link(&path).unwrap(), target);
    assert_eq!(fs::read_to_string(target).unwrap(), original);
    assert!(files_named(&dir, ".tmp-").is_empty());
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_bad_library_label_does_not_discard_a_readable_folder() {
    let dir = scratch_dir("damaged-label");
    let path = dir.join(CONFIG_AXN2_FILE);
    let text = r#"kinochest/config{
            libraries{
                open:"films"
                library{name:42 path:"films"}
                library{path:"series" name:["invalid"]}
                library{name:"Ignored" path:42}
            }
        }"#;
    fs::write(&path, text).unwrap();
    let loaded = load_app_config_from(&path);
    assert!(loaded.notice.is_some());
    assert_eq!(
        loaded.config.libraries,
        [library("films", "films"), library("series", "series")]
    );
    assert_eq!(loaded.config.active_directory.as_deref(), Some("films"));
    assert_eq!(set_aside(&dir), [text]);
    assert_eq!(load_app_config_from(&path).config, loaded.config);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn recovery_handles_line_breaks_and_comments_before_attribute_colons() {
    let text = "kinochest/keys{\n omdb{api_key # keep this key\r\n :\"keep\"}\n tvdb{'api_key'\n :\"project\" pin:123}\n}";
    settings_document(text).unwrap();
    let recovered = salvage_keys(text).expect("both service keys");
    assert_eq!(recovered.config.omdb_api_key, "keep");
    assert_eq!(recovered.config.tvdb_api_key, "project");
    assert_eq!(recovered.unreadable_lines, [5]);
    let blank = text.replace("pin:123", "pin # blank\n :");
    assert_eq!(parse_keys(&blank).unwrap(), recovered.config);
}

#[test]
fn a_queued_save_recovering_damaged_keys_preserves_the_last_confirmed_revision() {
    let dir = scratch_dir("repaired-queue");
    let path = dir.join(CONFIG_AXN2_FILE);
    let keys = keys_file_path(&path);
    save_app_config_unchecked_for_test(&keys_only_config(), &path);
    let mut local = load_app_config_from(&path).config;
    local.large_covers = true;
    let queued = saving_changed(&local, &[Setting::LargeCovers]);
    let mut external = keys_only_config();
    external.omdb_api_key.clear();
    external.tvdb_api_key = "replacement".into();
    fs::write(&keys, keys_text(&external).unwrap()).unwrap();
    assert!(matches!(check_app_config(&path), ConfigCheck::Changed(c, None) if c == external));
    let damaged = "kinochest/keys{omdb{api_key:12345}}";
    fs::write(&keys, damaged).unwrap();
    let repaired = save_app_config(&queued, &path).unwrap();
    external.large_covers = true;
    assert_eq!(repaired.config, external);
    assert_eq!(keys_on_disk(&path), external);
    assert_eq!(set_aside(&dir), [damaged]);
    fs::remove_dir_all(dir).unwrap();
}
