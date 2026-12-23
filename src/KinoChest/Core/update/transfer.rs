//! Setup can specify a single source folder for a fresh installation.
//! The caller holds data/kinochest.lock.
//! Nothing is published until an entire copy has been staged and checked.
use super::{CONFIG_AXN2_FILE, PERSONAL, copy_new, present};
use crate::Core::{
    axon_store::{self, KEYS_AXN2_FILE},
    catalogue::CATALOGUE_FOLDER,
    media_identity,
};
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};

const BUILDING: &str = ".KinoChest-copying";
const READY: &str = ".KinoChest-transfer";
const STAMP: &[u8] = b"KinoChest automatic transfer";
const INVENTORY: &str = "inventory";
const POSTER_KINDS: [&str; 2] = ["movies", "tvshows"];

#[cfg(windows)]
fn local_drive(path: &Path) -> bool {
    use std::path::{Component, Prefix};
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetDriveTypeW(root: *const u16) -> u32;
    }
    let Some(Component::Prefix(prefix)) = path.components().next() else {
        return false;
    };
    let (Prefix::Disk(letter) | Prefix::VerbatimDisk(letter)) = prefix.kind() else {
        return false;
    };
    let drive = [u16::from(letter), 58, 92, 0];
    // SAFETY: a terminated drive root. Only removable, fixed and RAM disks.
    matches!(unsafe { GetDriveTypeW(drive.as_ptr()) }, 2 | 3 | 6)
}

fn direct_dir(dir: &Path) -> io::Result<bool> {
    if !dir.is_absolute()
        || dir.parent().is_none()
        || dir
            .components()
            .any(|part| matches!(part, std::path::Component::ParentDir))
    {
        return Ok(false);
    }
    #[cfg(windows)]
    if !local_drive(dir) {
        return Ok(false);
    }
    // Reject redirections before inspecting a child through them.
    for parent in dir.ancestors().collect::<Vec<_>>().into_iter().rev() {
        if !present(parent, true)? {
            return Ok(false);
        }
    }
    Ok(true)
}

fn single_file(path: &Path) -> io::Result<bool> {
    if !present(path, false)? {
        return Ok(false);
    }
    if !media_identity::single_link(&File::open(path)?)? {
        return Err(io::Error::other(format!(
            "Cannot transfer a multiply linked file at {}.",
            path.display()
        )));
    }
    Ok(true)
}

fn select_one(a: &Path, b: &Path) -> io::Result<Option<PathBuf>> {
    match (single_file(a)?, single_file(b)?) {
        (true, true) => Err(io::Error::other(format!(
            "Two copies were found. Check {} and {} before restarting KinoChest.",
            a.display(),
            b.display()
        ))),
        (true, false) => Ok(Some(a.into())),
        (false, true) => Ok(Some(b.into())),
        (false, false) => Ok(None),
    }
}

fn sources(dir: &Path) -> io::Result<Vec<(PathBuf, &'static str)>> {
    let data = dir.join("data");
    present(&data, true)?;
    let mut selected = Vec::new();
    let settings = dir.join(CONFIG_AXN2_FILE);
    if single_file(&settings)? && fs::metadata(&settings)?.len() != 0 {
        selected.push((settings, CONFIG_AXN2_FILE));
    }
    for name in PERSONAL {
        if let Some(path) = select_one(&dir.join(name), &data.join(name))? {
            selected.push((path, name));
        }
    }
    Ok(selected)
}

/// The copy's catalogue folder, if it has one. Even an empty one is a library of its own.
fn catalogue_source(dir: &Path) -> io::Result<Option<PathBuf>> {
    let folder = dir.join("data").join(CATALOGUE_FOLDER);
    Ok(present(&folder, true)?.then_some(folder))
}

/// Whether the copy at `dir` has anything of its own to take: settings, a personal file or a
/// catalogue.
fn has_library(dir: &Path) -> io::Result<bool> {
    Ok(!sources(dir)?.is_empty() || catalogue_source(dir)?.is_some())
}

// An empty catalogue can be valid, but silently skipping a redirected or
// disappearing document would make the transfer look complete permanently.
fn catalogue_files(
    folder: &Path,
    mut visit: impl FnMut(&fs::DirEntry) -> io::Result<()>,
) -> io::Result<Vec<String>> {
    let mut names = Vec::new();
    for item in fs::read_dir(folder)? {
        let item = item?;
        let name = item.file_name();
        if let Some(name) = name.to_str()
            && crate::Core::catalogue::document_name(name)
        {
            if !single_file(&item.path())? {
                return Err(io::Error::other(format!(
                    "The catalogue document at {} disappeared during transfer.",
                    item.path().display()
                )));
            }
            visit(&item)?;
            names.push(name.to_owned());
        }
    }
    names.sort_unstable();
    Ok(names)
}

// The file list, not just a count, distinguishes a lost document from an
// originally empty catalogue. No key or settings contents are recorded.
// NUL is never a path character. A directory entry marks an empty catalogue.
fn inventory(personal: &[&str], catalogue: Option<&[String]>) -> Vec<u8> {
    let mut names = personal.to_vec();
    if let Some(documents) = catalogue {
        names.push(CATALOGUE_FOLDER);
        names.extend(documents.iter().map(String::as_str));
    }
    names.join("\0").into_bytes()
}

fn check_catalogue(folder: &Path, expected: usize) -> io::Result<()> {
    let count = crate::Core::catalogue::Catalogue::check_folder(folder)
        .map_err(|e| io::Error::other(format!("The source catalogue could not be read. {e}")))?;
    if count != expected {
        return Err(io::Error::other("The catalogue changed during transfer."));
    }
    Ok(())
}

fn copy_catalogue(dir: &Path, stage: &Path) -> io::Result<Option<Vec<String>>> {
    let Some(folder) = catalogue_source(dir)? else {
        return Ok(None);
    };
    let target = stage.join(CATALOGUE_FOLDER);
    fs::create_dir(&target)?;
    let names = catalogue_files(&folder, |item| {
        copy_new(&item.path(), &target.join(item.file_name()))
    })?;
    Ok(Some(names))
}

// The source directory may have an empty cache alongside the populated
// one. Only count folders containing artwork that we would actually copy.
fn has_posters(posters: &Path) -> io::Result<bool> {
    if !present(posters, true)? {
        return Ok(false);
    }
    for kind in POSTER_KINDS {
        let folder = posters.join(kind);
        if present(&folder, true)? {
            for entry in fs::read_dir(folder)? {
                if entry?.file_type()?.is_file() {
                    return Ok(true);
                }
            }
        }
    }
    Ok(false)
}

fn copy_posters(dir: &Path, stage: &Path) -> io::Result<()> {
    let standalone = dir.join("posters");
    let installed = dir.join("data/posters");
    let posters = match (has_posters(&standalone)?, has_posters(&installed)?) {
        (false, false) => return Ok(()),
        (true, false) => standalone,
        (false, true) => installed,
        (true, true) => {
            return Err(io::Error::other(format!(
                "Two poster caches were found. Check {} and {} before restarting KinoChest.",
                standalone.display(),
                installed.display(),
            )));
        }
    };
    for kind in POSTER_KINDS {
        let folder = posters.join(kind);
        if !present(&folder, true)? {
            continue;
        }
        let target = stage.join("posters").join(kind);
        fs::create_dir_all(&target)?;
        for item in fs::read_dir(folder)? {
            let item = item?;
            if item.file_type()?.is_file() && single_file(&item.path())? {
                copy_new(&item.path(), &target.join(item.file_name()))?;
            }
        }
    }
    Ok(())
}

fn check_stage_stamp(stage: &Path) -> io::Result<()> {
    let stamp = stage.join("stamp");
    if single_file(&stamp)?
        && fs::metadata(&stamp)?.len() == STAMP.len() as u64
        && fs::read(stamp)? == STAMP
    {
        return Ok(());
    }
    Err(io::Error::other(format!(
        "Unrecognised transfer folder at {}.",
        stage.display()
    )))
}

// Leave the transfer stamp until the final unlink. A power loss before
// creating it or just after removing it leaves only an empty directory.
fn clean_building(path: &Path) -> io::Result<()> {
    if !present(path, true)? {
        return Ok(());
    }
    if fs::read_dir(path)?.next().is_none() {
        return fs::remove_dir(path);
    }
    check_stage_stamp(path)?;
    if present(&path.join(INVENTORY), false)? {
        fs::remove_file(path.join(INVENTORY))?;
    }
    for name in PERSONAL.into_iter().chain([CONFIG_AXN2_FILE]) {
        let file = path.join(name);
        if present(&file, false)? {
            fs::remove_file(file)?;
        }
    }
    for folder in ["posters", CATALOGUE_FOLDER] {
        let staged = path.join(folder);
        if present(&staged, true)? {
            fs::remove_dir_all(staged)?;
        }
    }
    fs::remove_file(path.join("stamp"))?;
    fs::remove_dir(path)
}

// Only the original installation may replay its settings journal or
// finish publishing its staged files. Never initialise defaults over
// a truncated settings file while the previous save is recoverable.
fn check_source_recovery(dir: &Path) -> io::Result<()> {
    let data = dir.join("data");
    if present(&data, true)?
        && (present(&data.join("settings.axn2.pending"), false)?
            || present(&data.join(READY), true)?
            || present(&data.join(BUILDING), true)?)
    {
        return Err(io::Error::other(format!(
            "Open KinoChest at {} to finish the interrupted save or transfer. Close it before retrying.",
            dir.display()
        )));
    }
    Ok(())
}

// Source lock files may contain a recovery journal. Leave their contents untouched.
fn hold_source_lock(path: &Path) -> io::Result<Option<File>> {
    if !present(path, false)? {
        return Ok(None);
    }
    let mut options = media_identity::read_options();
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.share_mode(3).custom_flags(0x0020_0000); // No delete sharing or redirection.
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW);
    }
    let file = options.open(path)?;
    file.try_lock()
        .map_err(|_| io::Error::other("Close KinoChest in the source folder and try again."))?;
    check_source_lock(path, Some(&file))?;
    Ok(Some(file))
}

fn check_source_lock(path: &Path, held: Option<&File>) -> io::Result<()> {
    let unchanged = match (held, present(path, false)?) {
        (None, false) => true,
        (Some(file), true) => {
            media_identity::single_link(file)?
                && media_identity::file_key(file)? == media_identity::object_key(path)?
        }
        _ => false,
    };
    if !unchanged {
        return Err(io::Error::other(format!(
            "The source lock at {} changed or is linked. Close KinoChest and check the file before retrying.",
            path.display()
        )));
    }
    Ok(())
}

// Preferences and credentials have the same AXON input limit. Catalogue
// exports have separate limits.
fn settings_bytes(path: &Path) -> io::Result<Vec<u8>> {
    let too_large = || {
        io::Error::new(
            io::ErrorKind::FileTooLarge,
            format!("The file at {} is too large to transfer.", path.display()),
        )
    };
    if fs::metadata(path)?.len() > axon_store::axon_parser_options().limits.max_input as u64 + 3 {
        return Err(too_large());
    }
    axon_store::read_axon_bytes(path).map_err(|error| {
        if error.kind() == io::ErrorKind::FileTooLarge {
            too_large()
        } else {
            error
        }
    })
}

// Inspect the finished copy before it becomes ready and again on a restart.
// Only on restart can the transfer have already published some of its files.
fn verify_transfer(stage: &Path, published: Option<&Path>) -> io::Result<()> {
    check_stage_stamp(stage)?;
    // A personal file already published by hard link has two names.
    let mut personal = Vec::new();
    for name in std::iter::once(CONFIG_AXN2_FILE).chain(PERSONAL) {
        let file = stage.join(name);
        if present(&file, false)? {
            if name == KEYS_AXN2_FILE {
                settings_bytes(&file)?;
            }
            personal.push(name);
        }
    }
    // The catalogue moves as a whole before the settings are saved.
    // After an interruption it may already be at its final location.
    let mut catalogue = stage.join(CATALOGUE_FOLDER);
    if let Some(data) = published
        && !present(&catalogue, true)?
    {
        catalogue = data.join(CATALOGUE_FOLDER);
    }
    let documents = if present(&catalogue, true)? {
        let names = catalogue_files(&catalogue, |_| Ok(()))?;
        check_catalogue(&catalogue, names.len())?;
        Some(names)
    } else {
        None
    };
    let found = inventory(&personal, documents.as_deref());
    if !super::matches_files(stage, [(INVENTORY, found.as_slice())])? {
        return Err(io::Error::other(format!(
            "The files in {} have changed. Restore the missing or renamed files before restarting KinoChest.",
            stage.display()
        )));
    }
    Ok(())
}

fn stage_from(dir: &Path, data: &Path) -> io::Result<bool> {
    if !direct_dir(dir)? {
        return Ok(false);
    }
    check_source_recovery(dir)?;
    if !has_library(dir)? {
        return Ok(false);
    }
    let standalone = dir.join("kinochest.lock");
    let installed = dir.join("data/kinochest.lock");
    let standalone_lock = hold_source_lock(&standalone)?;
    let installed_lock = hold_source_lock(&installed)?;
    check_source_recovery(dir)?;
    if !has_library(dir)? {
        return Ok(false);
    }
    let selected = sources(dir)?;
    let stage = data.join(BUILDING);
    fs::create_dir(&stage)?;
    let result = (|| {
        use std::io::Write;
        let mut stamp = File::create_new(stage.join("stamp"))?;
        stamp.write_all(STAMP)?;
        stamp.sync_all()?;
        drop(stamp);
        let mut personal = Vec::new();
        for (from, name) in selected {
            personal.push(name);
            let to = stage.join(name);
            if name == CONFIG_AXN2_FILE || name == KEYS_AXN2_FILE {
                let bytes = settings_bytes(&from)?;
                if name == CONFIG_AXN2_FILE && bytes.is_empty() {
                    return Err(io::Error::other(
                        "The source settings changed during transfer.",
                    ));
                }
                let mut output = File::create_new(to)?;
                output.write_all(&bytes)?;
                output.sync_all()?;
            } else {
                copy_new(&from, &to)?;
            }
        }
        let documents = copy_catalogue(dir, &stage)?;
        let mut list = File::create_new(stage.join(INVENTORY))?;
        list.write_all(&inventory(&personal, documents.as_deref()))?;
        list.sync_all()?;
        drop(list);
        if !present(&data.join("posters"), true)? {
            copy_posters(dir, &stage)?;
        }
        verify_transfer(&stage, None)?;
        check_source_recovery(dir)?;
        check_source_lock(&standalone, standalone_lock.as_ref())?;
        check_source_lock(&installed, installed_lock.as_ref())?;
        fs::rename(&stage, data.join(READY))
    })();
    if result.is_err() {
        let _ = fs::remove_dir_all(&stage);
    }
    result.map(|_| true)
}

// Files stay linked to the checked staging copy until settings are committed.
// A restart can therefore distinguish our previous publication from an
// unrelated file at the same path. Never replace a pre-existing file.
fn commit(root: &Path) -> io::Result<()> {
    let data = root.join("data");
    let stage = data.join(READY);
    let settings = root.join(CONFIG_AXN2_FILE);
    let staged = stage.join(CONFIG_AXN2_FILE);
    let transfer = if single_file(&staged)? {
        let bytes = settings_bytes(&staged)?;
        if bytes.is_empty() {
            return Err(io::Error::other("The transferred settings file is empty."));
        }
        bytes
    } else {
        Vec::new()
    };
    let current = settings_bytes(&settings)?;
    if !current.is_empty() && current != transfer {
        return Err(io::Error::other(
            "Settings changed while the library was being transferred.",
        ));
    }
    for name in PERSONAL {
        let from = stage.join(name);
        let to = data.join(name);
        let has_from = present(&from, false)?;
        if present(&to, false)? {
            if !has_from || media_identity::object_key(&from)? != media_identity::object_key(&to)? {
                return Err(io::Error::other(format!(
                    "Cannot replace the existing {name} during transfer."
                )));
            }
        } else if has_from {
            fs::hard_link(from, to)?;
        }
    }
    for (folder, what) in [("posters", "poster"), (CATALOGUE_FOLDER, "catalogue")] {
        let staged = stage.join(folder);
        if present(&staged, true)? {
            let to = data.join(folder);
            if present(&to, true)? {
                return Err(io::Error::other(format!(
                    "The {what} folder changed during transfer."
                )));
            }
            fs::rename(staged, to)?;
        }
    }
    if current.is_empty() && !transfer.is_empty() {
        axon_store::replace_installed_settings(root, &transfer)?;
    }
    // Mark completion before unlinking any staging entries. A crash during
    // cleanup must not be mistaken for an incomplete transfer.
    let cleanup = data.join(BUILDING);
    fs::rename(&stage, &cleanup)?;
    clean_building(&cleanup)
}

fn needs_source(root: &Path) -> io::Result<bool> {
    if !direct_dir(root)?
        || !present(&root.join("data"), true)?
        || !single_file(&root.join(CONFIG_AXN2_FILE))?
    {
        return Err(io::Error::other(
            "Run KinoChest Setup to repair the settings file or data folder.",
        ));
    }
    let data = root.join("data");
    let temp = data.join(BUILDING);
    clean_building(&temp)?;
    let stage = data.join(READY);
    if present(&stage, true)? {
        verify_transfer(&stage, Some(&data))?;
        commit(root)?;
        return Ok(false);
    }
    Ok(!has_library(root)?)
}

fn transfer_from(root: &Path, dir: &Path) -> io::Result<bool> {
    if !direct_dir(dir)? || media_identity::object_key(dir)? == media_identity::object_key(root)? {
        return Ok(false);
    }
    if !stage_from(dir, &root.join("data"))? {
        return Ok(false);
    }
    commit(root)?;
    Ok(true)
}

/// What to do about a source folder Setup recorded that cannot be opened.
pub(crate) enum Recovery {
    Locate(PathBuf),
    StartNew,
    Cancel,
}

fn source_available(folder: &Path) -> io::Result<bool> {
    Ok(direct_dir(folder)? && present(&folder.join("kinochest.exe"), false)?)
}

/// Returning false cancels startup before it creates default settings or the
/// catalogue folder, so a temporarily disconnected source can be retried next time.
/// `recover` is asked only when that source cannot be opened.
pub(crate) fn launch_with(
    root: &Path,
    recover: impl FnOnce(&Path) -> Recovery,
) -> io::Result<bool> {
    if !needs_source(root)? {
        return Ok(true);
    }
    // No external locations are probed on a normal first launch. Resolve
    // only the single path that Setup recorded next to the executable.
    let hint = root.join("KinoChest.source");
    if !single_file(&hint)? {
        return Ok(true);
    }
    let path = fs::read_to_string(hint)?;
    let folder = Path::new(path.trim_end_matches(['\r', '\n']));
    // A disconnected volume can return a drive error as well as NotFound.
    // Only probe failures reach recovery. Never ignore a failed transfer.
    if matches!(source_available(folder), Ok(true)) {
        transfer_from(root, folder)?;
        return Ok(true);
    }
    match recover(folder) {
        Recovery::Cancel => Ok(false),
        Recovery::StartNew => Ok(true),
        Recovery::Locate(moved) => {
            if !source_available(&moved)? || !transfer_from(root, &moved)? {
                return Err(io::Error::other(
                    "Choose a folder containing kinochest.exe and library data. Reopen KinoChest to try again.",
                ));
            }
            Ok(true)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn no_prompt(_: &Path) -> Recovery {
        panic!("Expected automatic startup")
    }

    /// A library document in a source copy's catalogue folder.
    const LIBRARY: &str = "videos-0123456789abcdef.axn2";

    fn library_document() -> String {
        crate::Core::catalogue::library_text("/Videos", "drive", std::iter::empty(), &[]).unwrap()
    }

    struct Fixture {
        base: PathBuf,
        root: PathBuf,
        old: PathBuf,
    }
    impl Fixture {
        fn new(name: &str) -> Self {
            let base = std::env::temp_dir()
                .join(format!("KinoChest-transfer-{}-{name}", std::process::id()));
            fs::create_dir(&base).unwrap();
            let root = base.join("Program Files/KinoChest");
            fs::create_dir_all(root.join("data")).unwrap();
            fs::write(root.join(CONFIG_AXN2_FILE), []).unwrap();
            fs::write(root.join("KinoChest.install"), "KinoChest NSIS v1").unwrap();
            fs::write(root.join("kinochest.exe"), "new").unwrap();
            let old = base.join("KinoChest");
            Self { base, root, old }
        }
        fn launch(&self) -> io::Result<bool> {
            launch_with(&self.root, no_prompt)
        }
        fn prepare(&self, recover: impl FnOnce(&Path) -> Recovery) -> io::Result<Option<PathBuf>> {
            crate::Core::update::prepare_installed_library(&self.root, |root| {
                launch_with(root, recover)
            })
        }
        fn setup_hint(&self) {
            fs::write(
                self.root.join("KinoChest.source"),
                self.old.to_str().unwrap(),
            )
            .unwrap();
        }
        fn hinted_source(&self) {
            self.source();
            self.setup_hint();
            fs::write(self.old.join("kinochest.exe"), "source").unwrap();
        }
        fn source(&self) {
            fs::create_dir_all(self.old.join("data")).unwrap();
            fs::write(
                self.old.join("settings.axn2"),
                "kinochest/config{view{layout:list}}",
            )
            .unwrap();
            fs::write(self.old.join("data/keys.axn2"), "private").unwrap();
            fs::write(self.old.join("data/media_catalog.axn2"), "export").unwrap();
            let catalogue = self.old.join("data").join(CATALOGUE_FOLDER);
            fs::create_dir(&catalogue).unwrap();
            fs::write(catalogue.join(LIBRARY), library_document()).unwrap();
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.base);
        }
    }

    #[test]
    fn first_launch_ignores_unrelated_folders_with_valid_program_and_library_files() {
        let t = Fixture::new("unrelated");
        t.source();
        fs::write(t.old.join("kinochest.exe"), "unrelated").unwrap();
        let other = t.base.join("Programs/KinoChest");
        fs::create_dir_all(&other).unwrap();
        fs::write(other.join("kinochest.exe"), "another program").unwrap();
        fs::write(other.join("keys.axn2"), "other keys").unwrap();
        assert!(t.launch().unwrap());
        assert_eq!(fs::read(t.root.join(CONFIG_AXN2_FILE)).unwrap(), b"");
        assert_eq!(fs::read_dir(t.root.join("data")).unwrap().count(), 0);
        assert!(!t.root.join("KinoChest.source").exists());
        assert_eq!(fs::read(t.old.join("data/keys.axn2")).unwrap(), b"private");
        assert_eq!(fs::read(other.join("keys.axn2")).unwrap(), b"other keys");
    }

    #[test]
    fn an_empty_source_never_redirects_to_an_unrelated_library() {
        let t = Fixture::new("empty-source");
        t.source();
        fs::write(t.old.join("kinochest.exe"), "unrelated").unwrap();
        let recorded = t.base.join("Recorded location");
        fs::create_dir(&recorded).unwrap();
        fs::write(recorded.join("kinochest.exe"), "empty").unwrap();
        fs::write(t.root.join("KinoChest.source"), recorded.to_str().unwrap()).unwrap();
        assert!(t.launch().unwrap());
        assert_eq!(fs::read(t.root.join(CONFIG_AXN2_FILE)).unwrap(), b"");
        assert_eq!(fs::read_dir(t.root.join("data")).unwrap().count(), 0);
    }

    #[test]
    fn active_library_bypasses_an_unreadable_source_record() {
        let t = Fixture::new("active-source");
        fs::write(t.root.join("data/media_catalog.axn2"), "active").unwrap();
        fs::create_dir(t.root.join("KinoChest.source")).unwrap();
        assert!(t.launch().unwrap());
        assert_eq!(
            fs::read(t.root.join("data/media_catalog.axn2")).unwrap(),
            b"active"
        );
    }

    #[test]
    fn first_install_writes_only_local_defaults_without_a_source() {
        let t = Fixture::new("new");
        fs::create_dir(t.root.join("data").join(BUILDING)).unwrap();
        assert!(t.launch().unwrap());
        assert!(!t.old.exists());
        assert_eq!(fs::read_dir(t.root.join("data")).unwrap().count(), 0);
        axon_store::initialise_installed_settings(&t.root).unwrap();
        let defaults = fs::read(t.root.join(CONFIG_AXN2_FILE)).unwrap();
        assert!(!defaults.is_empty());
        t.source();
        t.launch().unwrap();
        assert_eq!(fs::read(t.root.join(CONFIG_AXN2_FILE)).unwrap(), defaults);
        assert!(!t.root.join("data/keys.axn2").exists());
    }

    #[test]
    fn setup_hint_copies_the_catalogue_and_posters_without_changing_the_original() {
        let t = Fixture::new("recent");
        t.hinted_source();
        let personal = t.old.join("data/personal.txt");
        fs::write(&personal, "private notes").unwrap();
        let catalogue = t.old.join("data").join(CATALOGUE_FOLDER);
        let document = catalogue.join(LIBRARY);
        let original = fs::read(&document).unwrap();
        fs::write(catalogue.join(".kinochest-1-2.tmp"), "cut short").unwrap();
        fs::create_dir(catalogue.join("other")).unwrap();
        fs::create_dir_all(t.old.join("posters/movies")).unwrap();
        fs::write(t.old.join("posters/movies/test.jpg"), "poster").unwrap();
        assert!(t.launch().unwrap());
        for name in PERSONAL {
            assert_eq!(
                fs::read(t.root.join("data").join(name)).unwrap(),
                fs::read(t.old.join("data").join(name)).unwrap()
            );
        }
        let copied = t.root.join("data").join(CATALOGUE_FOLDER);
        assert_eq!(fs::read(copied.join(LIBRARY)).unwrap(), original);
        assert_eq!(fs::read_dir(&copied).unwrap().count(), 1);
        assert_eq!(fs::read(&document).unwrap(), original);
        assert_eq!(fs::read(personal).unwrap(), b"private notes");
        assert!(!t.root.join("data/personal.txt").exists());
        assert_eq!(
            fs::read(t.root.join(CONFIG_AXN2_FILE)).unwrap(),
            fs::read(t.old.join(CONFIG_AXN2_FILE)).unwrap()
        );
        assert_eq!(
            fs::read(t.root.join("data/posters/movies/test.jpg")).unwrap(),
            b"poster"
        );
        assert_eq!(fs::read(t.root.join("kinochest.exe")).unwrap(), b"new");
        assert!(!t.root.join("data").join(READY).exists());
        assert!(!t.old.join("kinochest.lock").exists());
    }

    #[test]
    fn setup_hint_uses_only_the_recorded_custom_folder() {
        let t = Fixture::new("custom-folder");
        t.source();
        fs::write(t.old.join("kinochest.exe"), "unrelated").unwrap();
        let custom = t.base.join("Another location");
        fs::create_dir(&custom).unwrap();
        fs::write(custom.join("kinochest.exe"), "source").unwrap();
        fs::write(custom.join("keys.axn2"), "recorded keys").unwrap();
        fs::write(custom.join(CONFIG_AXN2_FILE), "preferences").unwrap();
        fs::write(t.root.join("KinoChest.source"), custom.to_str().unwrap()).unwrap();
        assert!(t.launch().unwrap());
        assert_eq!(
            fs::read(t.root.join("data/keys.axn2")).unwrap(),
            b"recorded keys"
        );
        assert_eq!(
            fs::read(t.root.join(CONFIG_AXN2_FILE)).unwrap(),
            b"preferences"
        );
        assert!(!t.root.join("data/media_catalog.axn2").exists());
    }

    #[test]
    fn setup_folder_hint_requires_a_kinochest_copy() {
        let t = Fixture::new("hint");
        let dir = t.base.join("Source folder");
        fs::create_dir(&dir).unwrap();
        fs::write(t.root.join("KinoChest.source"), dir.to_str().unwrap()).unwrap();
        fs::write(dir.join("keys.axn2"), "old keys").unwrap();
        assert!(
            !launch_with(&t.root, |folder| {
                assert_eq!(folder, dir);
                Recovery::Cancel
            })
            .unwrap()
        );
        assert_eq!(fs::read(t.root.join(CONFIG_AXN2_FILE)).unwrap(), b"");
        assert!(!t.root.join("data/keys.axn2").exists());
        fs::write(dir.join("kinochest.exe"), "old").unwrap();
        assert!(t.launch().unwrap());
        assert_eq!(
            fs::read(t.root.join("data/keys.axn2")).unwrap(),
            b"old keys"
        );
    }

    #[test]
    fn unavailable_setup_source_can_be_reconnected_after_cancelling_startup() {
        let t = Fixture::new("reconnect");
        t.setup_hint();
        assert!(
            t.prepare(|path| {
                assert_eq!(path, t.old);
                Recovery::Cancel
            })
            .unwrap()
            .is_none()
        );
        assert_eq!(fs::read(t.root.join(CONFIG_AXN2_FILE)).unwrap(), b"");
        assert_eq!(fs::read_dir(t.root.join("data")).unwrap().count(), 0);
        t.source();
        fs::write(t.old.join("kinochest.exe"), "old").unwrap();
        let data = t.prepare(no_prompt).unwrap().unwrap();
        assert_eq!(fs::read(data.join("keys.axn2")).unwrap(), b"private");
        assert_eq!(
            fs::read(t.root.join(CONFIG_AXN2_FILE)).unwrap(),
            fs::read(t.old.join(CONFIG_AXN2_FILE)).unwrap()
        );
    }

    #[test]
    fn choosing_a_moved_copy_validates_the_source_and_keeps_the_original() {
        let t = Fixture::new("moved");
        t.source();
        t.setup_hint();
        let moved = t.base.join("New location");
        fs::rename(&t.old, &moved).unwrap();
        let locate = |_: &Path| Recovery::Locate(moved.clone());
        assert!(t.prepare(locate).is_err()); // no executable
        fs::write(moved.join("kinochest.exe"), "old").unwrap();
        let writer = File::create(moved.join("data/kinochest.lock")).unwrap();
        writer.lock().unwrap();
        assert!(t.prepare(locate).is_err());
        assert_eq!(fs::read(t.root.join(CONFIG_AXN2_FILE)).unwrap(), b"");
        assert_eq!(fs::read_dir(t.root.join("data")).unwrap().count(), 0);
        drop(writer);
        let data = t.prepare(locate).unwrap().unwrap();
        for folder in [data, moved.join("data")] {
            assert_eq!(fs::read(folder.join("keys.axn2")).unwrap(), b"private");
            assert_eq!(
                fs::read(folder.join("media_catalog.axn2")).unwrap(),
                b"export"
            );
            assert_eq!(
                fs::read_to_string(folder.join(CATALOGUE_FOLDER).join(LIBRARY)).unwrap(),
                library_document()
            );
        }
        assert!(t.prepare(no_prompt).unwrap().is_some());
    }

    #[test]
    fn stale_setup_hint_allows_an_explicit_fresh_start_without_later_overlay() {
        let t = Fixture::new("stale-hint");
        t.setup_hint();
        let data = t.prepare(|_| Recovery::StartNew).unwrap().unwrap();
        let settings = fs::read(t.root.join(CONFIG_AXN2_FILE)).unwrap();
        assert!(!settings.is_empty());
        t.source();
        fs::write(t.old.join("kinochest.exe"), "old").unwrap();
        assert!(t.prepare(no_prompt).unwrap().is_some());
        assert_eq!(fs::read(t.root.join(CONFIG_AXN2_FILE)).unwrap(), settings);
        assert!(!data.join("keys.axn2").exists());
        assert_eq!(fs::read(t.old.join("data/keys.axn2")).unwrap(), b"private");
    }

    #[test]
    fn normal_first_install_and_an_empty_neighbouring_copy_need_no_prompt() {
        for hinted in [false, true] {
            let t = Fixture::new(if hinted {
                "unused-copy"
            } else {
                "clean-install"
            });
            if hinted {
                t.setup_hint();
                fs::create_dir(&t.old).unwrap();
                fs::write(t.old.join("kinochest.exe"), "unused").unwrap();
            }
            assert!(t.prepare(no_prompt).unwrap().is_some());
            assert!(!fs::read(t.root.join(CONFIG_AXN2_FILE)).unwrap().is_empty());
        }
    }

    #[test]
    fn locked_or_conflicting_source_is_left_intact() {
        let t = Fixture::new("locked");
        t.hinted_source();
        let lock = File::create(t.old.join("kinochest.lock")).unwrap();
        lock.lock().unwrap();
        assert!(t.launch().is_err());
        drop(lock);
        fs::write(t.old.join("keys.axn2"), "other").unwrap();
        assert!(t.launch().is_err());
        assert_eq!(fs::read(t.old.join("keys.axn2")).unwrap(), b"other");
        assert!(!t.root.join("data/keys.axn2").exists());
        assert_eq!(fs::read(t.root.join(CONFIG_AXN2_FILE)).unwrap(), b"");
    }

    #[test]
    fn setup_hint_respects_both_lock_locations_and_keeps_the_journals() {
        let t = Fixture::new("hint-locks");
        t.source();
        fs::write(t.old.join("kinochest.exe"), "old").unwrap();
        fs::write(t.root.join("KinoChest.source"), t.old.to_str().unwrap()).unwrap();
        let launch = || t.launch();
        let standalone = t.old.join("kinochest.lock");
        let installed = t.old.join("data/kinochest.lock");
        fs::write(&standalone, "standalone journal").unwrap();
        fs::write(&installed, "installed journal").unwrap();
        for path in [&installed, &standalone] {
            let writer = File::open(path).unwrap();
            writer.lock().unwrap();
            assert!(launch().is_err());
            assert_eq!(fs::read_dir(t.root.join("data")).unwrap().count(), 0);
            assert_eq!(fs::read(t.root.join(CONFIG_AXN2_FILE)).unwrap(), b"");
        }
        launch().unwrap();
        assert_eq!(fs::read(t.root.join("data/keys.axn2")).unwrap(), b"private");
        assert_eq!(fs::read(standalone).unwrap(), b"standalone journal");
        assert_eq!(fs::read(installed).unwrap(), b"installed journal");
    }

    #[test]
    fn new_or_linked_locks_invalidate_the_transfer() {
        let t = Fixture::new("lock-changed");
        t.hinted_source();
        let path = t.old.join("data/kinochest.lock");
        let absent = hold_source_lock(&path).unwrap();
        assert!(!path.exists());
        fs::write(&path, "journal").unwrap();
        assert!(check_source_lock(&path, absent.as_ref()).is_err());
        let alias = t.old.join("kinochest.lock");
        fs::hard_link(&path, &alias).unwrap();
        assert!(t.launch().is_err());
        assert_eq!(fs::read(alias).unwrap(), b"journal");
        assert!(!t.root.join("data/keys.axn2").exists());
    }

    #[test]
    fn populated_poster_cache_wins_over_empty_alternate_layout() {
        for (name, source, other) in [
            ("cache-installed", "data/posters", "posters"),
            ("cache-standalone", "posters", "data/posters"),
        ] {
            let t = Fixture::new(name);
            t.hinted_source();
            for kind in POSTER_KINDS {
                fs::create_dir_all(t.old.join(other).join(kind)).unwrap();
                let folder = t.old.join(source).join(kind);
                fs::create_dir_all(&folder).unwrap();
                fs::write(folder.join("cover.jpg"), kind).unwrap();
            }
            t.launch().unwrap();
            for kind in POSTER_KINDS {
                let cover = Path::new(kind).join("cover.jpg");
                for folder in [t.old.join(source), t.root.join("data/posters")] {
                    assert_eq!(fs::read_to_string(folder.join(&cover)).unwrap(), kind);
                }
            }
            assert!(!t.old.join("data/kinochest.lock").exists());
            assert!(!t.old.join("kinochest.lock").exists());
        }
    }

    #[test]
    fn conflicting_caches_stop_publication_and_allow_retry() {
        let t = Fixture::new("cache-conflict");
        t.hinted_source();
        let first = t.old.join("posters/movies");
        let second = t.old.join("data/posters/movies");
        for folder in [&first, &second] {
            fs::create_dir_all(folder).unwrap();
        }
        let standalone = first.join("cover.jpg");
        let installed = second.join("cover.jpg");
        fs::write(&standalone, "first").unwrap();
        fs::write(&installed, "second").unwrap();
        assert!(t.launch().unwrap_err().to_string().contains("poster"));
        assert_eq!(fs::read_dir(t.root.join("data")).unwrap().count(), 0);
        assert_eq!(fs::read(&standalone).unwrap(), b"first");
        assert_eq!(fs::read(&installed).unwrap(), b"second");
        fs::rename(standalone, t.base.join("saved.jpg")).unwrap();
        t.launch().unwrap();
        assert_eq!(
            fs::read(t.root.join("data/posters/movies/cover.jpg")).unwrap(),
            b"second"
        );
    }

    #[test]
    fn interrupted_source_save_or_transfer_never_imports_partial_files() {
        let t = Fixture::new("previous-recovery");
        t.hinted_source();
        let settings = t.old.join(CONFIG_AXN2_FILE);
        fs::write(&settings, []).unwrap();
        let pending = t.old.join("data/settings.axn2.pending");
        fs::write(&pending, "unfinished save").unwrap();
        assert!(t.launch().is_err());
        assert_eq!(fs::read(&pending).unwrap(), b"unfinished save");
        assert_eq!(fs::read(&settings).unwrap(), b"");
        fs::remove_file(pending).unwrap();
        for name in [BUILDING, READY] {
            let staged = t.old.join("data").join(name);
            fs::create_dir(&staged).unwrap();
            fs::write(staged.join("stamp"), STAMP).unwrap();
            assert!(t.launch().is_err());
            assert_eq!(fs::read(staged.join("stamp")).unwrap(), STAMP);
            fs::remove_dir_all(staged).unwrap();
        }
        assert_eq!(fs::read_dir(t.root.join("data")).unwrap().count(), 0);
        fs::write(settings, "recovered").unwrap();
        t.launch().unwrap();
        assert_eq!(
            fs::read(t.root.join(CONFIG_AXN2_FILE)).unwrap(),
            b"recovered"
        );
    }

    #[test]
    fn oversized_settings_fail_before_publication_and_retry_from_source() {
        let t = Fixture::new("oversized-settings");
        t.hinted_source();
        let settings = t.old.join(CONFIG_AXN2_FILE);
        let length = axon_store::axon_parser_options().limits.max_input as u64 + 4;
        File::create(&settings).unwrap().set_len(length).unwrap();
        assert_eq!(t.launch().unwrap_err().kind(), io::ErrorKind::FileTooLarge);
        assert_eq!(fs::metadata(&settings).unwrap().len(), length);
        assert_eq!(fs::read_dir(t.root.join("data")).unwrap().count(), 0);
        assert_eq!(fs::read(t.root.join(CONFIG_AXN2_FILE)).unwrap(), b"");
        let corrected = b"\xef\xbb\xbfpreferences";
        fs::write(settings, corrected).unwrap();
        t.launch().unwrap();
        assert_eq!(fs::read(t.root.join(CONFIG_AXN2_FILE)).unwrap(), corrected);
        assert_eq!(fs::read(t.root.join("data/keys.axn2")).unwrap(), b"private");
    }

    #[test]
    fn oversized_staged_settings_cannot_publish_keys_on_resume() {
        let t = Fixture::new("oversized-resume");
        t.hinted_source();
        let data = t.root.join("data");
        assert!(stage_from(&t.old, &data).unwrap());
        let settings = data.join(READY).join(CONFIG_AXN2_FILE);
        let length = axon_store::axon_parser_options().limits.max_input as u64 + 4;
        File::create(&settings).unwrap().set_len(length).unwrap();
        assert_eq!(t.launch().unwrap_err().kind(), io::ErrorKind::FileTooLarge);
        assert!(!data.join("keys.axn2").exists());
        assert!(!data.join(CATALOGUE_FOLDER).exists());
        assert_eq!(
            fs::read(data.join(READY).join("keys.axn2")).unwrap(),
            b"private"
        );
        assert_eq!(fs::read(t.root.join(CONFIG_AXN2_FILE)).unwrap(), b"");
    }

    #[test]
    fn oversized_keys_block_a_fresh_or_resumed_transfer_without_activating_the_catalogue() {
        for resume in [false, true] {
            let t = Fixture::new(if resume { "keys-resume" } else { "keys-start" });
            t.hinted_source();
            let data = t.root.join("data");
            let source = t.old.join("data").join(KEYS_AXN2_FILE);
            let path = if resume {
                assert!(stage_from(&t.old, &data).unwrap());
                data.join(READY).join(KEYS_AXN2_FILE)
            } else {
                source.clone()
            };
            let length = axon_store::axon_parser_options().limits.max_input as u64 + 4;
            File::create(&path).unwrap().set_len(length).unwrap();
            let error = t.launch().unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::FileTooLarge);
            assert!(error.to_string().contains(KEYS_AXN2_FILE));
            assert_eq!(fs::metadata(&path).unwrap().len(), length);
            assert_eq!(fs::read(t.root.join(CONFIG_AXN2_FILE)).unwrap(), b"");
            assert!(!data.join(CATALOGUE_FOLDER).exists());
            assert!(!data.join(KEYS_AXN2_FILE).exists());
            assert!(!data.join("media_catalog.axn2").exists());
            assert!(!data.join(BUILDING).exists());
            if resume {
                assert_eq!(fs::read(&source).unwrap(), b"private");
            }
            let corrected = b"\xef\xbb\xbfkinochest/keys{}";
            fs::write(&path, corrected).unwrap();
            assert!(t.launch().unwrap());
            assert_eq!(fs::read(data.join(KEYS_AXN2_FILE)).unwrap(), corrected);
            assert!(data.join(CATALOGUE_FOLDER).join(LIBRARY).is_file());
            assert!(!data.join(READY).exists());
        }
    }

    #[test]
    fn an_unreadable_staged_document_stops_resume_before_publishing_personal_files() {
        let t = Fixture::new("catalogue-resume");
        t.hinted_source();
        let data = t.root.join("data");
        assert!(stage_from(&t.old, &data).unwrap());
        let document = data.join(READY).join(CATALOGUE_FOLDER).join(LIBRARY);
        fs::write(&document, "kinochest/library{ broken").unwrap();
        let error = t.launch().unwrap_err().to_string();
        assert!(error.contains(LIBRARY), "{error}");
        assert_eq!(fs::read(&document).unwrap(), b"kinochest/library{ broken");
        assert_eq!(fs::read(t.root.join(CONFIG_AXN2_FILE)).unwrap(), b"");
        assert!(!data.join(KEYS_AXN2_FILE).exists());
        assert!(!data.join("media_catalog.axn2").exists());
        assert!(!data.join(CATALOGUE_FOLDER).exists());
        let source = t.old.join("data").join(CATALOGUE_FOLDER).join(LIBRARY);
        assert_eq!(fs::read_to_string(&source).unwrap(), library_document());
        fs::copy(source, document).unwrap();
        fs::remove_dir_all(&t.old).unwrap();
        assert!(t.launch().unwrap());
        assert_eq!(fs::read(data.join(KEYS_AXN2_FILE)).unwrap(), b"private");
        assert_eq!(
            fs::read_to_string(data.join(CATALOGUE_FOLDER).join(LIBRARY)).unwrap(),
            library_document()
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_redirected_catalogue_document_cannot_turn_into_an_empty_library() {
        let t = Fixture::new("catalogue-link");
        t.hinted_source();
        let document = t.old.join("data").join(CATALOGUE_FOLDER).join(LIBRARY);
        let saved = t.base.join("saved-library.axn2");
        fs::rename(&document, &saved).unwrap();
        std::os::unix::fs::symlink(&saved, &document).unwrap();
        assert!(t.launch().unwrap_err().to_string().contains(LIBRARY));
        assert_eq!(fs::read_dir(t.root.join("data")).unwrap().count(), 0);
        assert_eq!(fs::read_to_string(&saved).unwrap(), library_document());
        fs::remove_file(&document).unwrap();
        fs::rename(saved, document).unwrap();
        assert!(t.launch().unwrap());
        assert_eq!(
            fs::read_to_string(t.root.join("data").join(CATALOGUE_FOLDER).join(LIBRARY)).unwrap(),
            library_document()
        );
    }

    #[test]
    fn a_damaged_catalogue_retries_without_leaving_an_empty_active_library() {
        let t = Fixture::new("damaged");
        t.hinted_source();
        let document = t.old.join("data").join(CATALOGUE_FOLDER).join(LIBRARY);
        fs::write(&document, "kinochest/library{ broken").unwrap();
        let error = t.launch().unwrap_err().to_string();
        assert!(
            error.contains("catalogue") && error.contains(LIBRARY),
            "{error}"
        );
        assert_eq!(fs::read_dir(t.root.join("data")).unwrap().count(), 0);
        assert_eq!(fs::read(&document).unwrap(), b"kinochest/library{ broken");
        fs::write(&document, library_document()).unwrap();
        t.launch().unwrap();
        assert_eq!(fs::read(t.root.join("data/keys.axn2")).unwrap(), b"private");
        assert_eq!(
            fs::read_to_string(t.root.join("data").join(CATALOGUE_FOLDER).join(LIBRARY)).unwrap(),
            library_document()
        );
    }

    #[test]
    fn a_catalogue_alone_is_a_library_to_take_and_one_already_installed_takes_nothing() {
        let t = Fixture::new("catalogue-only");
        let catalogue = t.old.join("data").join(CATALOGUE_FOLDER);
        fs::create_dir_all(&catalogue).unwrap();
        fs::write(t.old.join("kinochest.exe"), "source").unwrap();
        t.setup_hint();
        assert!(t.launch().unwrap());
        // Even an empty catalogue folder is the source's library: it is taken, and then the
        // installation has a library of its own, so nothing is taken again.
        let installed = t.root.join("data").join(CATALOGUE_FOLDER);
        assert_eq!(fs::read_dir(&installed).unwrap().count(), 0);
        fs::write(catalogue.join(LIBRARY), library_document()).unwrap();
        fs::write(t.old.join("data/keys.axn2"), "private").unwrap();
        assert!(t.launch().unwrap());
        assert_eq!(fs::read_dir(&installed).unwrap().count(), 0);
        assert!(!t.root.join("data/keys.axn2").exists());
    }

    #[test]
    fn an_interrupted_staging_with_a_catalogue_is_cleaned_and_retried() {
        let t = Fixture::new("interrupted-staging");
        t.hinted_source();
        let data = t.root.join("data");
        assert!(stage_from(&t.old, &data).unwrap());
        // Cut short before the stage was marked ready.
        fs::rename(data.join(READY), data.join(BUILDING)).unwrap();
        assert!(
            data.join(BUILDING)
                .join(CATALOGUE_FOLDER)
                .join(LIBRARY)
                .is_file()
        );
        t.launch().unwrap();
        assert!(!data.join(BUILDING).exists());
        assert!(!data.join(READY).exists());
        assert_eq!(
            fs::read_to_string(data.join(CATALOGUE_FOLDER).join(LIBRARY)).unwrap(),
            library_document()
        );
        assert_eq!(fs::read(data.join("keys.axn2")).unwrap(), b"private");
    }

    #[test]
    fn a_capitalised_catalogue_extension_is_still_part_of_the_transfer() {
        let t = Fixture::new("capital-extension");
        t.hinted_source();
        let source = t.old.join("data").join(CATALOGUE_FOLDER);
        let name = "shows-0123456789abcdef.AxN2";
        fs::rename(source.join(LIBRARY), source.join(name)).unwrap();
        assert!(t.launch().unwrap());
        let published = t.root.join("data").join(CATALOGUE_FOLDER);
        assert_eq!(
            fs::read_to_string(published.join(name)).unwrap(),
            library_document()
        );
        assert_eq!(
            crate::Core::catalogue::Catalogue::check_folder(&published),
            Ok(1)
        );
    }

    #[test]
    fn missing_or_renamed_staged_files_block_resume_until_restored() {
        let t = Fixture::new("incomplete-resume");
        t.hinted_source();
        let data = t.root.join("data");
        assert!(stage_from(&t.old, &data).unwrap());
        fs::remove_dir_all(&t.old).unwrap();
        let stage = data.join(READY);
        let catalogue = stage.join(CATALOGUE_FOLDER);
        let settings = stage.join(CONFIG_AXN2_FILE);
        let original = fs::read(&settings).unwrap();
        let blocked = || {
            assert!(t.launch().is_err());
            assert!(stage.exists());
            assert_eq!(fs::read(t.root.join(CONFIG_AXN2_FILE)).unwrap(), b"");
            assert!(!data.join(CATALOGUE_FOLDER).exists());
            assert!(PERSONAL.iter().all(|name| !data.join(name).exists()));
        };
        let saved = t.base.join("saved");
        for path in [
            catalogue.join(LIBRARY),
            catalogue.clone(),
            settings.clone(),
            stage.join(KEYS_AXN2_FILE),
            stage.join("media_catalog.axn2"),
            stage.join(INVENTORY),
        ] {
            fs::rename(&path, &saved).unwrap();
            blocked();
            fs::rename(&saved, &path).unwrap();
        }
        // A different name can leave the number of readable files unchanged.
        let wrong = catalogue.join("other.axn2");
        fs::rename(catalogue.join(LIBRARY), &wrong).unwrap();
        blocked();
        fs::rename(wrong, catalogue.join(LIBRARY)).unwrap();
        fs::write(&settings, []).unwrap();
        blocked();
        fs::write(settings, &original).unwrap();
        assert!(t.launch().unwrap());
        assert_eq!(fs::read(t.root.join(CONFIG_AXN2_FILE)).unwrap(), original);
        assert!(data.join(CATALOGUE_FOLDER).join(LIBRARY).is_file());
        assert_eq!(fs::read(data.join(KEYS_AXN2_FILE)).unwrap(), b"private");
        assert!(!stage.exists());
    }

    #[test]
    fn a_moved_catalogue_is_rechecked_before_committing_settings() {
        let t = Fixture::new("moved-resume");
        t.hinted_source();
        let data = t.root.join("data");
        let stage = data.join(READY);
        assert!(stage_from(&t.old, &data).unwrap());
        for name in [KEYS_AXN2_FILE, "media_catalog.axn2"] {
            fs::hard_link(stage.join(name), data.join(name)).unwrap();
        }
        let catalogue = data.join(CATALOGUE_FOLDER);
        fs::rename(stage.join(CATALOGUE_FOLDER), &catalogue).unwrap();
        fs::remove_dir_all(&t.old).unwrap();
        let file = catalogue.join(LIBRARY);
        fs::write(&file, "broken").unwrap();
        assert!(t.launch().unwrap_err().to_string().contains(LIBRARY));
        assert_eq!(fs::read(&file).unwrap(), b"broken");
        fs::remove_file(&file).unwrap();
        assert!(t.launch().is_err());
        assert_eq!(fs::read(t.root.join(CONFIG_AXN2_FILE)).unwrap(), b"");
        fs::write(&file, library_document()).unwrap();
        assert!(t.launch().unwrap());
        assert!(single_file(&data.join(KEYS_AXN2_FILE)).unwrap());
        assert_eq!(fs::read_to_string(&file).unwrap(), library_document());
        assert!(!stage.exists());
    }

    #[test]
    fn a_transfer_cannot_publish_without_its_inventory_or_valid_stamp() {
        let t = Fixture::new("missing-inventory");
        t.hinted_source();
        let data = t.root.join("data");
        let stage = data.join(READY);
        assert!(stage_from(&t.old, &data).unwrap());
        let inventory = fs::read(stage.join(INVENTORY)).unwrap();
        fs::remove_file(stage.join(INVENTORY)).unwrap();
        fs::remove_dir_all(&t.old).unwrap();
        assert!(t.launch().is_err());
        assert!(!data.join(KEYS_AXN2_FILE).exists());
        fs::write(stage.join(INVENTORY), inventory).unwrap();
        fs::write(stage.join("stamp"), b"unrecognised").unwrap();
        assert!(t.launch().is_err());
        assert!(!data.join(KEYS_AXN2_FILE).exists());
        fs::write(stage.join("stamp"), STAMP).unwrap();
        assert!(t.launch().unwrap());
        assert!(data.join(CATALOGUE_FOLDER).join(LIBRARY).is_file());
        assert_eq!(fs::read(data.join(KEYS_AXN2_FILE)).unwrap(), b"private");
        assert!(!stage.exists());
    }

    #[test]
    fn published_data_can_resume_even_if_the_old_copy_is_gone() {
        let t = Fixture::new("interrupted");
        t.hinted_source();
        let data = t.root.join("data");
        assert!(stage_from(&t.old, &data).unwrap());
        fs::hard_link(data.join(READY).join("keys.axn2"), data.join("keys.axn2")).unwrap();
        fs::remove_dir_all(&t.old).unwrap();
        t.launch().unwrap();
        assert!(single_file(&data.join("keys.axn2")).unwrap());
        assert_eq!(
            fs::read(data.join("media_catalog.axn2")).unwrap(),
            b"export"
        );
        assert_eq!(
            fs::read_to_string(data.join(CATALOGUE_FOLDER).join(LIBRARY)).unwrap(),
            library_document()
        );
        assert!(!fs::read(t.root.join(CONFIG_AXN2_FILE)).unwrap().is_empty());
    }

    #[test]
    fn existing_installation_is_never_overlaid() {
        let t = Fixture::new("active");
        t.hinted_source();
        fs::write(t.root.join("data/keys.axn2"), "existing").unwrap();
        t.launch().unwrap();
        assert_eq!(
            fs::read(t.root.join("data/keys.axn2")).unwrap(),
            b"existing"
        );
        assert!(!t.root.join("data/media_catalog.axn2").exists());
        assert!(!t.root.join("data").join(CATALOGUE_FOLDER).exists());
    }

    #[cfg(unix)]
    #[test]
    fn redirected_source_is_rejected() {
        let t = Fixture::new("redirect");
        t.hinted_source();
        fs::rename(t.old.join("data"), t.base.join("other")).unwrap();
        std::os::unix::fs::symlink(t.base.join("other"), t.old.join("data")).unwrap();
        assert!(t.launch().is_err());
        assert!(!t.root.join("data/keys.axn2").exists());
    }
}
