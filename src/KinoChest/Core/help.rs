//! Keep offline pages together. Never pair a newer home page with older topics.
use crate::Core::update::present;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const HOME: &str = "KCW_Help.html";
pub(crate) const HOME_PAGE: &str = include_str!("../../../KCW_Help.html");
const TOPICS: &[(&str, &[u8])] = include!(concat!(env!("OUT_DIR"), "/help_files.rs"));

// Publish the home page after all its dependencies.
pub(super) fn files() -> impl Iterator<Item = (&'static str, &'static [u8])> {
    TOPICS.iter().copied().chain([(HOME, HOME_PAGE.as_bytes())])
}

pub(super) fn matches_bundle(root: &Path) -> io::Result<bool> {
    if !present(root, true)? || !present(&root.join("Help"), true)? {
        return Ok(false);
    }
    crate::Core::update::matches_files(root, files())
}

fn extract(root: &Path) -> io::Result<()> {
    let dir = &mut fs::DirBuilder::new();
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
        dir.mode(0o700);
        options.mode(0o600);
    }
    dir.create(root)?;
    let write = || -> io::Result<()> {
        dir.create(root.join("Help"))?;
        for (name, bytes) in files() {
            let mut file = options.open(root.join(name))?;
            file.write_all(bytes)?;
            file.flush()?;
        }
        Ok(())
    };
    if let Err(err) = write() {
        let _ = fs::remove_dir_all(root);
        return Err(err);
    }
    Ok(())
}

// The start of the name of a copy's folder. The version and a number follow.
const COPY: &str = "KinoChest-Help-";

// Only probe names for this build. A folder name is never proof of ownership
// or of a complete guide. Leave collisions, interrupted writes and old browser
// links alone and use the next name when the contents cannot be trusted.
fn fallback_folder(data: &Path) -> io::Result<PathBuf> {
    let version = env!("CARGO_PKG_VERSION");
    let mut slot = 0_u64;
    loop {
        let path = data.join(format!("{COPY}{version}-{slot}"));
        match fs::symlink_metadata(&path) {
            Ok(_) if matches_bundle(&path).unwrap_or(false) => return Ok(path),
            Ok(_) => slot += 1,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                extract(&path)?;
                if !matches_bundle(&path)? {
                    return Err(io::Error::other(
                        "Could not verify the built-in Help files.",
                    ));
                }
                return Ok(path);
            }
            Err(e) => return Err(e),
        }
    }
}

/// The version in the name of a copy's folder: `1.0.9` in `KinoChest-Help-1.0.9-0`.
fn copied_version(folder: &str) -> Option<&str> {
    let digits = |text: &str| !text.is_empty() && text.bytes().all(|c| c.is_ascii_digit());
    let (version, slot) = folder.strip_prefix(COPY)?.rsplit_once('-')?;
    (digits(slot) && version.split('.').count() == 3 && version.split('.').all(digits))
        .then_some(version)
}

/// Removes the copies other versions wrote. A browser can have shown them only before the
/// update. Nothing but the guide's kinds of file goes, and a folder with anything else in it
/// stays.
fn remove_other_versions(data: &Path) {
    let real = |path: &Path, directory| present(path, directory).unwrap_or(false);
    let entries = |folder: &Path| -> Vec<PathBuf> {
        if !real(folder, true) {
            return Vec::new();
        }
        let listed = fs::read_dir(folder).into_iter().flatten().flatten();
        listed.map(|entry| entry.path()).collect()
    };
    for copy in entries(data) {
        let version = copy.file_name().and_then(|name| name.to_str());
        if version
            .and_then(copied_version)
            .is_none_or(|version| version == env!("CARGO_PKG_VERSION"))
            || !real(&copy, true)
        {
            continue;
        }
        let topics = copy.join("Help");
        let pages = entries(&topics).into_iter().filter(|page| {
            page.extension()
                .and_then(|kind| kind.to_str())
                .is_some_and(|kind| ["css", "html", "js", "png"].contains(&kind))
        });
        for file in pages.chain([copy.join(HOME)]) {
            if real(&file, false) {
                let _ = fs::remove_file(file);
            }
        }
        // Only an empty folder can go.
        if real(&topics, true) {
            let _ = fs::remove_dir(topics);
        }
        let _ = fs::remove_dir(copy);
    }
}

fn resolve(root: &Path, cache: &mut Option<PathBuf>) -> io::Result<PathBuf> {
    if matches_bundle(root).unwrap_or(false) {
        return Ok(root.join(HOME));
    }
    // The program directory is protected. Only create the fallback in the
    // installation's own data directory, and check that directory before
    // following even an existing cached path.
    let data = root.join("data");
    if !present(root, true)? || !present(&data, true)? {
        return Err(io::Error::other(
            "Run Setup to repair KinoChest’s data folder.",
        ));
    }
    if let Some(path) = cache.as_ref()
        && path.parent() == Some(data.as_path())
        && matches_bundle(path).unwrap_or(false)
    {
        return Ok(path.join(HOME));
    }
    let fallback = fallback_folder(&data)?;
    let home = fallback.join(HOME);
    *cache = Some(fallback);
    Ok(home)
}

pub(crate) fn home() -> io::Result<PathBuf> {
    // A detached browser may still need these links after KinoChest exits.
    static CACHE: Mutex<Option<PathBuf>> = Mutex::new(None);
    let exe = std::env::current_exe()?;
    let folder = exe
        .parent()
        .ok_or_else(|| io::Error::other("Missing program folder."))?;
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    let home = resolve(folder, &mut cache)?;
    remove_other_versions(&folder.join("data"));
    Ok(home)
}

// Resolve and verify the complete offline guide before opening a topic.
pub(crate) fn licence() -> io::Result<PathBuf> {
    Ok(home()?.with_file_name("Help").join("licence.html"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn test_installation() -> PathBuf {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("kc-help-{}-{stamp}", std::process::id()));
        extract(&root).unwrap();
        root
    }

    #[test]
    fn prefer_complete_installed_guide_and_recheck_cached_pages() {
        let root = test_installation();
        let mut cache = None;
        let open = |cache: &mut Option<PathBuf>| resolve(&root, cache).unwrap();
        assert_eq!(open(&mut cache), root.join(HOME));
        assert!(cache.is_none());
        let topic = TOPICS
            .iter()
            .find(|(name, _)| name.ends_with(".html"))
            .unwrap()
            .0;
        fs::remove_file(root.join(topic)).unwrap();
        assert!(resolve(&root, &mut cache).is_err());
        fs::create_dir(root.join("data")).unwrap();
        let fallback = open(&mut cache);
        assert_eq!(
            fallback.parent().unwrap().parent().unwrap(),
            root.join("data")
        );
        assert_ne!(fallback, root.join(HOME));
        assert!(matches_bundle(fallback.parent().unwrap()).unwrap());
        assert_eq!(open(&mut cache), fallback);
        let stale = fallback.parent().unwrap().join(topic);
        fs::write(&stale, "stale").unwrap();
        let fresh = open(&mut cache);
        assert_ne!(fresh, fallback);
        assert!(matches_bundle(fresh.parent().unwrap()).unwrap());
        assert_eq!(fs::read_to_string(stale).unwrap(), "stale");
        assert!(!root.join(topic).exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn restarts_reuse_one_fallback_and_repair_preserves_open_browser_links() {
        let root = test_installation();
        let data = root.join("data");
        fs::create_dir(&data).unwrap();
        fs::remove_file(root.join(HOME)).unwrap();
        let first = resolve(&root, &mut None).unwrap();
        // Each new process starts with an empty in-memory cache.
        for _ in 0..3 {
            assert_eq!(resolve(&root, &mut None).unwrap(), first);
        }
        assert_eq!(fs::read_dir(&data).unwrap().count(), 1);
        fs::write(root.join(HOME), HOME_PAGE).unwrap();
        assert_eq!(resolve(&root, &mut None).unwrap(), root.join(HOME));
        assert!(matches_bundle(first.parent().unwrap()).unwrap());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn restart_leaves_damaged_guides_and_unrelated_files_intact() {
        let root = test_installation();
        let data = root.join("data");
        fs::create_dir(&data).unwrap();
        fs::remove_file(root.join(HOME)).unwrap();
        let old = resolve(&root, &mut None).unwrap();
        let note = old.with_file_name("notes.txt");
        fs::write(&note, "keep").unwrap();
        let mut changed = HOME_PAGE.as_bytes().to_vec();
        changed[0] ^= 1;
        fs::write(&old, &changed).unwrap();
        let replacement = resolve(&root, &mut None).unwrap();
        assert_ne!(replacement, old);
        assert!(matches_bundle(replacement.parent().unwrap()).unwrap());
        assert_eq!(resolve(&root, &mut None).unwrap(), replacement);
        assert_eq!(fs::read(&old).unwrap(), changed);
        assert_eq!(fs::read_to_string(note).unwrap(), "keep");
        assert_eq!(fs::read_dir(&data).unwrap().count(), 2);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn copies_that_other_versions_wrote_go_and_everything_else_stays() {
        let root = test_installation();
        let data = root.join("data");
        fs::create_dir(&data).unwrap();
        fs::remove_file(root.join(HOME)).unwrap();
        let current = resolve(&root, &mut None).unwrap();
        for copy in ["KinoChest-Help-0.9.9-0", "KinoChest-Help-0.9.10-12"] {
            extract(&data.join(copy)).unwrap();
        }
        // An earlier guide can have had pages this one lacks.
        fs::write(data.join("KinoChest-Help-0.9.9-0/Help/older.html"), "old").unwrap();
        // Two with a file of the user's own.
        for copy in ["KinoChest-Help-0.9.8-0", "KinoChest-Help-0.9.8-1"] {
            extract(&data.join(copy)).unwrap();
        }
        let notes = [
            data.join("KinoChest-Help-0.9.8-0/notes.txt"),
            data.join("KinoChest-Help-0.9.8-1/Help/notes.txt"),
        ];
        for note in &notes {
            fs::write(note, "keep").unwrap();
        }
        // Folders and files that only look alike.
        let others = [
            "KinoChest-Help-mine",
            "KinoChest-Help-0.9.9",
            "KinoChest-Help-0.9-0",
            "KinoChest-Help-0.9.x-0",
            "Backup of KinoChest-Help-0.9.9-0",
        ];
        for other in others {
            fs::create_dir(data.join(other)).unwrap();
            fs::write(data.join(other).join(HOME), "keep").unwrap();
        }
        fs::write(data.join("KinoChest-Help-0.9.7-0"), "a file").unwrap();
        remove_other_versions(&data);
        assert!(matches_bundle(current.parent().unwrap()).unwrap());
        assert!(!data.join("KinoChest-Help-0.9.9-0").exists());
        assert!(!data.join("KinoChest-Help-0.9.10-12").exists());
        for note in &notes {
            assert_eq!(fs::read_to_string(note).unwrap(), "keep");
        }
        assert!(!data.join("KinoChest-Help-0.9.8-0").join(HOME).exists());
        for other in others {
            assert!(data.join(other).join(HOME).exists(), "{other}");
        }
        assert!(data.join("KinoChest-Help-0.9.7-0").is_file());
        // Without a data folder there is nothing to do.
        remove_other_versions(&root.join("missing"));
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn copies_behind_a_link_are_left_alone() {
        use std::os::unix::fs::symlink;
        let root = test_installation();
        let data = root.join("data");
        fs::create_dir(&data).unwrap();
        let elsewhere = root.join("elsewhere");
        extract(&elsewhere).unwrap();
        symlink(&elsewhere, data.join("KinoChest-Help-0.9.9-0")).unwrap();
        let linked = data.join("KinoChest-Help-0.9.9-1");
        fs::create_dir(&linked).unwrap();
        symlink(elsewhere.join("Help"), linked.join("Help")).unwrap();
        symlink(elsewhere.join(HOME), linked.join(HOME)).unwrap();
        remove_other_versions(&data);
        assert!(matches_bundle(&elsewhere).unwrap());
        assert!(data.join("KinoChest-Help-0.9.9-0").is_symlink());
        assert!(linked.join("Help").is_symlink() && linked.join(HOME).is_symlink());
        // Nor through a data folder that is a link itself.
        let real = root.join("real");
        fs::create_dir(&real).unwrap();
        extract(&real.join("KinoChest-Help-0.9.9-0")).unwrap();
        symlink(&real, root.join("data-link")).unwrap();
        remove_other_versions(&root.join("data-link"));
        assert!(matches_bundle(&real.join("KinoChest-Help-0.9.9-0")).unwrap());
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn restart_rejects_redirected_fallback_folders_and_linked_pages() {
        let root = test_installation();
        fs::create_dir(root.join("data")).unwrap();
        fs::remove_file(root.join(HOME)).unwrap();
        let first = resolve(&root, &mut None).unwrap();
        let folder = first.parent().unwrap();
        let elsewhere = root.join("elsewhere");
        fs::rename(folder, &elsewhere).unwrap();
        std::os::unix::fs::symlink(&elsewhere, folder).unwrap();
        let second = resolve(&root, &mut None).unwrap();
        assert_ne!(first, second);
        fs::remove_file(&second).unwrap();
        fs::hard_link(elsewhere.join(HOME), &second).unwrap();
        let third = resolve(&root, &mut None).unwrap();
        assert_ne!(first, third);
        assert_ne!(second, third);
        assert!(folder.is_symlink());
        assert_eq!(fs::read_to_string(second).unwrap(), HOME_PAGE);
        assert!(matches_bundle(third.parent().unwrap()).unwrap());
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn damaged_help_refuses_redirected_data_even_with_a_cached_guide() {
        let root = test_installation();
        let data = root.join("data");
        let elsewhere = root.join("elsewhere");
        fs::create_dir(&data).unwrap();
        fs::remove_file(root.join(HOME)).unwrap();
        let mut cache = None;
        let home = resolve(&root, &mut cache).unwrap();
        fs::rename(&data, &elsewhere).unwrap();
        std::os::unix::fs::symlink(&elsewhere, &data).unwrap();
        assert!(home.is_file());
        assert!(resolve(&root, &mut cache).is_err());
        assert_eq!(fs::read_dir(elsewhere).unwrap().count(), 1);
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn redirected_topics_are_not_opened_or_replaced() {
        let root = test_installation();
        let original = root.join("elsewhere");
        fs::rename(root.join("Help"), &original).unwrap();
        std::os::unix::fs::symlink(&original, root.join("Help")).unwrap();
        fs::create_dir(root.join("data")).unwrap();
        let path = resolve(&root, &mut None).unwrap();
        assert_ne!(path, root.join(HOME));
        assert!(matches_bundle(path.parent().unwrap()).unwrap());
        assert!(root.join("Help").is_symlink());
        fs::remove_dir_all(root).unwrap();
    }
}
