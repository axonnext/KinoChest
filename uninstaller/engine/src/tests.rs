use super::*;
use std::collections::BTreeMap;

/// One of every kind of file that Setup, KinoChest or its owner leaves in the folder.
const FILES: [&str; 24] = [
    "KinoChest.install",
    "KinoChest.owner",
    "KinoChest.source",
    "KinoChest-GPLv3.txt",
    "THIRD-PARTY-NOTICES.txt",
    "Uninstall KinoChest.exe",
    "KCW_Help.html",
    "Help/files.html",
    "Help/notes.txt",
    "resources/region-codes.axn2",
    "kinochest.exe",
    "kinochest.lock",
    "settings.axn2",
    "KinoChest-backup-1700000000/kinochest.exe",
    "data/keys.axn2",
    "data/kinochest.lock",
    "data/settings.axn2.pending",
    "data/media_catalog.axn2",
    "data/My export é.axn2",
    "data/catalogue/videos-0123456789abcdef.axn2",
    "data/catalogue/.kinochest-1-2.tmp",
    "data/posters/movies/0123456789abcdef.jpg",
    "data/KinoChest-Help-1.0.0-0/Help/topic.html",
    "notes of my own.txt",
];

/// A Program Files folder of its own, with KinoChest and another program in it.
fn program_files(name: &str) -> (PathBuf, PathBuf) {
    let base = env::temp_dir().join(format!("kc-uninstaller-{}-{name}", std::process::id()));
    let root = base.join("KinoChest");
    for name in FILES {
        write(&root.join(name), name);
    }
    write(&base.join("Another program/data/settings.axn2"), "theirs");
    (base, root)
}

fn write(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

/// Every path below the folder, with the contents of its files.
fn contents(folder: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut found = BTreeMap::new();
    for entry in fs::read_dir(folder).unwrap() {
        let path = entry.unwrap().path();
        if path.symlink_metadata().unwrap().is_dir() {
            found.extend(contents(&path));
            found.insert(path, Vec::new());
        } else {
            found.insert(path.clone(), fs::read(&path).unwrap_or_default());
        }
    }
    found
}

#[test]
fn nothing_of_kinochest_is_left_and_nothing_else_is_touched() {
    let (base, root) = program_files("everything");
    let mut before = contents(&base);
    assert!(check(&root).unwrap());
    assert_eq!(contents(&base), before);
    assert!(remove(&root, usize::MAX).unwrap());
    assert!(!root.exists());
    before.retain(|path, _| !path.starts_with(&root));
    assert_eq!(contents(&base), before);
    // Running it again finds nothing to do.
    assert!(!check(&root).unwrap());
    assert!(remove(&root, usize::MAX).unwrap());
    assert_eq!(contents(&base), before);
    fs::remove_dir_all(base).unwrap();
}

#[test]
fn what_an_earlier_uninstaller_left_behind_goes_too() {
    let (base, root) = program_files("left-behind");
    for name in [
        "KinoChest.install",
        "Uninstall KinoChest.exe",
        "kinochest.exe",
    ] {
        fs::remove_file(root.join(name)).unwrap();
    }
    for name in ["Help", "resources"] {
        fs::remove_dir_all(root.join(name)).unwrap();
    }
    assert!(check(&root).unwrap());
    assert!(remove(&root, usize::MAX).unwrap());
    assert!(!root.exists());
    // An empty folder is enough.
    fs::create_dir(&root).unwrap();
    assert!(remove(&root, usize::MAX).unwrap());
    assert!(!root.exists());
    fs::remove_dir_all(base).unwrap();
}

#[test]
fn a_stopped_removal_puts_every_file_back() {
    let (base, root) = program_files("stopped");
    let before = contents(&base);
    let entries = fs::read_dir(&root).unwrap().count();
    for fail in 0..entries {
        let error = remove(&root, fail).unwrap_err();
        assert_eq!(error.to_string(), "Simulated interruption");
        assert_eq!(contents(&base), before, "stopped after entry {fail}");
    }
    assert!(remove(&root, entries).unwrap());
    assert!(!root.exists());
    fs::remove_dir_all(base).unwrap();
}

#[test]
fn an_interrupted_setup_or_removal_is_finished() {
    let (base, root) = program_files("interrupted");
    write(&root.join(WORK).join("old/kinochest.exe"), "from Setup");
    write(
        &root.join(WORK).join("removed-0/settings.axn2"),
        "moved aside",
    );
    let before = contents(&base);
    assert!(remove(&root, 2).is_err());
    assert_eq!(contents(&base), before);
    assert!(remove(&root, usize::MAX).unwrap());
    assert!(!root.exists());
    fs::remove_dir_all(base).unwrap();
}

#[test]
fn an_open_library_stops_the_removal() {
    let (base, root) = program_files("open");
    let before = contents(&base);
    for name in LOCKS {
        let library = File::open(root.join(name)).unwrap();
        library.lock().unwrap();
        for result in [check(&root), remove(&root, usize::MAX)] {
            let error = result.unwrap_err().to_string();
            assert!(error.starts_with("Close KinoChest"), "{error}");
        }
        drop(library);
        assert_eq!(contents(&base), before);
    }
    assert!(remove(&root, usize::MAX).unwrap());
    fs::remove_dir_all(base).unwrap();
}

#[test]
fn a_movie_or_television_file_is_never_deleted() {
    let (base, root) = program_files("videos");
    for name in [
        "The Voyager.mkv",
        "data/TV/Aster/S01E01.TS",
        "data/posters/Clip.MP4",
    ] {
        // With the separators of the system, as the message shows it.
        let video: PathBuf = root.join(name).components().collect();
        write(&video, "video");
        let before = contents(&base);
        for result in [check(&root), remove(&root, usize::MAX)] {
            let error = result.unwrap_err().to_string();
            assert!(error.contains(&video.display().to_string()), "{error}");
        }
        assert_eq!(contents(&base), before);
        // Moved out of KinoChest's folder, it stays where it is.
        fs::rename(
            &video,
            base.join("Another program")
                .join(video.file_name().unwrap()),
        )
        .unwrap();
    }
    assert!(remove(&root, usize::MAX).unwrap());
    assert!(!root.exists());
    for name in ["The Voyager.mkv", "S01E01.TS", "Clip.MP4"] {
        assert_eq!(
            fs::read(base.join("Another program").join(name)).unwrap(),
            b"video"
        );
    }
    fs::remove_dir_all(base).unwrap();
}

#[test]
fn a_file_in_place_of_the_folder_is_refused() {
    let (base, root) = program_files("file");
    fs::remove_dir_all(&root).unwrap();
    fs::write(&root, "not a folder").unwrap();
    assert!(check(&root).is_err());
    assert!(remove(&root, usize::MAX).is_err());
    assert_eq!(fs::read(&root).unwrap(), b"not a folder");
    fs::remove_dir_all(base).unwrap();
}

#[cfg(unix)]
#[test]
fn links_go_without_their_targets() {
    use std::os::unix::fs::symlink;
    let (base, root) = program_files("links");
    let videos = base.join("Videos");
    write(&videos.join("The Voyager.mkv"), "video");
    symlink(&videos, root.join("Videos")).unwrap();
    symlink(&videos, root.join("data/posters/Videos")).unwrap();
    symlink(videos.join("The Voyager.mkv"), root.join("data/video.mkv")).unwrap();
    symlink(base.join("missing"), root.join("broken")).unwrap();
    fs::hard_link(videos.join("The Voyager.mkv"), root.join("Help/video.html")).unwrap();
    for fail in 0..4 {
        assert!(remove(&root, fail).is_err());
        assert_eq!(fs::read_link(root.join("Videos")).unwrap(), videos);
        assert_eq!(
            fs::read_link(root.join("broken")).unwrap(),
            base.join("missing")
        );
    }
    assert!(remove(&root, usize::MAX).unwrap());
    assert!(!root.exists());
    assert_eq!(contents(&videos).len(), 1);
    assert_eq!(fs::read(videos.join("The Voyager.mkv")).unwrap(), b"video");
    // Neither KinoChest's folder nor the one for its files may be a link.
    fs::create_dir(&root).unwrap();
    symlink(&videos, root.join(WORK)).unwrap();
    assert!(remove(&root, usize::MAX).is_err());
    fs::remove_file(root.join(WORK)).unwrap();
    fs::remove_dir(&root).unwrap();
    symlink(&videos, &root).unwrap();
    assert!(check(&root).is_err());
    assert!(remove(&root, usize::MAX).is_err());
    assert_eq!(contents(&videos).len(), 1);
    fs::remove_dir_all(base).unwrap();
}

#[cfg(windows)]
#[test]
fn a_file_in_use_stops_the_removal_and_is_named() {
    use std::{fs::OpenOptions, os::windows::fs::OpenOptionsExt};
    const NO_DELETE: u32 = 3;
    let (base, root) = program_files("in-use");
    let before = contents(&base);
    for (name, expected) in [
        (MARK, "Close KinoChest in every Windows account"),
        (
            "settings.axn2",
            "Close the programs and windows that use settings.axn2",
        ),
    ] {
        let open = OpenOptions::new()
            .read(true)
            .share_mode(NO_DELETE)
            .open(root.join(name))
            .unwrap();
        assert_eq!(check(&root).is_err(), name == MARK);
        let error = remove(&root, usize::MAX).unwrap_err().to_string();
        assert!(error.starts_with(expected), "{error}");
        drop(open);
        assert_eq!(contents(&base), before);
    }
    assert!(remove(&root, usize::MAX).unwrap());
    assert!(!root.exists());
    fs::remove_dir_all(base).unwrap();
}

#[cfg(windows)]
#[test]
fn read_only_files_are_deleted() {
    let (base, root) = program_files("read-only");
    for name in ["settings.axn2", "data/keys.axn2"] {
        let path = root.join(name);
        let mut rights = path.metadata().unwrap().permissions();
        rights.set_readonly(true);
        fs::set_permissions(path, rights).unwrap();
    }
    assert!(remove(&root, usize::MAX).unwrap());
    assert!(!root.exists());
    fs::remove_dir_all(base).unwrap();
}
