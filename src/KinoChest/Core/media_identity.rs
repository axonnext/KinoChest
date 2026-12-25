//! Identity checks for scan reconciliation and user-confirmed file operations.
//! These routines do disk I/O. Call them on the worker that owns the operation.
//!
//! Windows gives every file a number. On NTFS it stays with the file. FAT, FAT32 and exFAT, the
//! file systems of USB sticks, memory cards and many external drives, derive it from the place of
//! the file's entry in its folder: moving the file changes it, a longer name can, and Microsoft
//! promises neither that it lasts nor that it is unique. There, a number only tells whether a
//! name still stands for the same file a moment later ([`object_key`], [`file_key`]). It is
//! never saved, and nothing that was saved with it is compared with it ([`lasting_key`]).

use crate::Core::{
    models::FileFingerprint,
    parser::{VideoExtension, video_extension},
};
use std::{
    fs, io,
    path::{Component, Path, PathBuf},
    time::SystemTime,
};

/// A FIFO can replace a regular file between inspection and open. Never
/// wait for a writer when reading a catalogue or probing a video signature.
pub(crate) fn read_options() -> fs::OpenOptions {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK);
    }
    options
}

#[cfg(unix)]
fn unix_key(meta: &fs::Metadata) -> [u64; 2] {
    use std::os::unix::fs::MetadataExt;
    [meta.dev(), meta.ino()]
}

#[cfg(unix)]
pub(crate) fn object_key(path: &Path) -> io::Result<[u64; 2]> {
    Ok(unix_key(&fs::metadata(path)?))
}

#[cfg(unix)]
pub(crate) fn file_key(file: &fs::File) -> io::Result<[u64; 2]> {
    Ok(unix_key(&file.metadata()?))
}

#[cfg(windows)]
fn open_object(path: &Path) -> io::Result<fs::File> {
    use std::os::windows::fs::OpenOptionsExt;
    fs::OpenOptions::new()
        .access_mode(0)
        .custom_flags(0x0200_0000) // FILE_FLAG_BACKUP_SEMANTICS permits directories
        .open(path)
}

#[cfg(windows)]
pub(crate) fn object_key(path: &Path) -> io::Result<[u64; 2]> {
    file_key(&open_object(path)?)
}

#[cfg(windows)]
pub(crate) fn file_key(file: &fs::File) -> io::Result<[u64; 2]> {
    file_information(file).map(|(key, _)| key)
}

/// The number of `file`, which was opened as `path`: `None` on a drive whose numbers do not stay
/// with their files.
#[cfg(windows)]
fn own_key(path: &Path, file: &fs::File) -> io::Result<Option<[u64; 2]>> {
    let (key, _) = volume_information(file)?;
    if key[0] != 0 && !numbers_last(path, file, key[0]) {
        return Ok(None);
    }
    stable(key).map(Some)
}

#[cfg(not(windows))]
fn own_key(path: &Path, file: &fs::File) -> io::Result<Option<[u64; 2]>> {
    if numbers_last_below(path) {
        file_key(file).map(Some)
    } else {
        Ok(None)
    }
}

/// The number of `file`, which was opened as `path`, if it stays with the file.
#[cfg(windows)]
pub(crate) fn lasting_key(path: &Path, file: &fs::File) -> Option<[u64; 2]> {
    own_key(path, file).ok().flatten()
}

/// Whether `file`, opened as `path`, is another file than the one a number was saved for.
pub(crate) fn is_another_file(path: &Path, file: &fs::File, saved: Option<[u64; 2]>) -> bool {
    saved.is_some_and(|saved| match own_key(path, file) {
        Ok(key) => key.is_some_and(|key| key != saved),
        Err(_) => true,
    })
}

/// Whether the drive that `folder` is on gives its files numbers that do not stay with them.
pub(crate) fn numbers_change(folder: &Path) -> bool {
    #[cfg(windows)]
    {
        open_object(folder)
            .and_then(|file| own_key(folder, &file))
            .is_ok_and(|key| key.is_none())
    }
    #[cfg(not(windows))]
    {
        !numbers_last_below(folder)
    }
}

/// Asks Windows for the name of the drive's file system, once for each drive (`volume` is its
/// serial number). A drive that does not say keeps its numbers.
#[cfg(windows)]
fn numbers_last(path: &Path, file: &fs::File, volume: u64) -> bool {
    use std::{
        collections::HashMap,
        os::windows::io::AsRawHandle,
        sync::{LazyLock, Mutex},
    };
    static DRIVES: LazyLock<Mutex<HashMap<u64, bool>>> = LazyLock::new(Mutex::default);
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetVolumeInformationByHandleW(
            file: *mut std::ffi::c_void,
            name: *mut u16,
            name_len: u32,
            serial: *mut u32,
            longest_name: *mut u32,
            flags: *mut u32,
            system: *mut u16,
            system_len: u32,
        ) -> i32;
    }
    if !numbers_last_below(path) {
        return false;
    }
    let drives = || DRIVES.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(&known) = drives().get(&volume) {
        return known;
    }
    let none = std::ptr::null_mut;
    let mut system = [0u16; 32];
    // SAFETY: file owns a live HANDLE. Windows takes null for each value that is not wanted, and
    // writes at most system_len characters, including the terminating zero, to `system`.
    let answered = unsafe {
        GetVolumeInformationByHandleW(
            file.as_raw_handle(),
            std::ptr::null_mut(),
            0,
            none(),
            none(),
            none(),
            system.as_mut_ptr(),
            system.len() as u32,
        )
    } != 0;
    if !answered {
        return true;
    }
    let end = system.iter().position(|c| *c == 0).unwrap_or(system.len());
    let last = !changes_numbers(&String::from_utf16_lossy(&system[..end]));
    drives().insert(volume, last);
    last
}

/// The file systems whose numbers do not stay with their files, as Windows names them.
#[cfg(any(windows, test))]
fn changes_numbers(file_system: &str) -> bool {
    ["FAT", "FAT32", "exFAT"]
        .iter()
        .any(|name| file_system.eq_ignore_ascii_case(name))
}

/// Tests can take a folder for one on a FAT32 or exFAT drive.
#[cfg(not(test))]
pub(crate) fn numbers_last_below(_: &Path) -> bool {
    true
}

#[cfg(test)]
pub(crate) fn numbers_last_below(path: &Path) -> bool {
    !fat_folders().iter().any(|folder| path.starts_with(folder))
}

#[cfg(test)]
fn fat_folders() -> std::sync::MutexGuard<'static, Vec<PathBuf>> {
    static FOLDERS: std::sync::Mutex<Vec<PathBuf>> = std::sync::Mutex::new(Vec::new());
    FOLDERS.lock().unwrap_or_else(|e| e.into_inner())
}

/// Takes `folder` for one on a FAT32 or exFAT drive for the rest of the test run. Give it a
/// folder of the test's own.
#[cfg(test)]
pub(crate) fn pretend_fat(folder: &Path) {
    let mut folders = fat_folders();
    folders.push(folder.to_owned());
    folders.extend(folder.canonicalize());
}

/// Read the number of directory entries for the same object that was
/// fingerprinted. Existing links outside the scanned folder are allowed.
pub(crate) fn video_links(path: &Path, expected: Option<[u64; 2]>) -> Option<u64> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let meta = fs::metadata(path).ok()?;
        (meta.is_file() && Some(unix_key(&meta)) == expected).then_some(meta.nlink())
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        let file = fs::OpenOptions::new().access_mode(0).open(path).ok()?;
        let (key, links) = file_information(&file).ok()?;
        (Some(key) == expected).then_some(u64::from(links))
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (path, expected);
        None
    }
}

/// Never use a multiply named file as the application lock journal.
pub(crate) fn single_link(file: &fs::File) -> io::Result<bool> {
    #[cfg(windows)]
    {
        file_information(file).map(|(_, links)| links == 1)
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Ok(file.metadata()?.nlink() == 1)
    }
    #[cfg(not(any(windows, unix)))]
    {
        Ok(false)
    }
}

#[cfg(windows)]
fn file_information(file: &fs::File) -> io::Result<([u64; 2], u32)> {
    let (key, links) = volume_information(file)?;
    Ok((stable(key)?, links))
}

#[cfg(windows)]
fn stable([volume, index]: [u64; 2]) -> io::Result<[u64; 2]> {
    if volume == 0 || index == 0 {
        return Err(io::Error::other(
            "The drive supplies no stable object identity.",
        ));
    }
    Ok([volume, index])
}

/// The drive's serial number, the file's own number (either can be zero, for none) and how many
/// names the file has.
#[cfg(windows)]
fn volume_information(file: &fs::File) -> io::Result<([u64; 2], u32)> {
    use std::os::windows::io::AsRawHandle;
    // BY_HANDLE_FILE_INFORMATION consists of 13 consecutive DWORDs, including
    // the three FILETIMEs. Query the opened object, not a drive-letter string.
    #[repr(C)]
    #[derive(Default)]
    struct FileInfo {
        attributes: u32,
        times: [u32; 6],
        volume: u32,
        size: [u32; 2],
        links: u32,
        index_hi: u32,
        index_lo: u32,
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetFileInformationByHandle(file: *mut std::ffi::c_void, info: *mut FileInfo) -> i32;
    }
    let mut info = FileInfo::default();
    // SAFETY: file owns a live HANDLE. info is writable, correctly aligned and
    // uses the C layout required by GetFileInformationByHandle.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let index = (u64::from(info.index_hi) << 32) | u64::from(info.index_lo);
    Ok(([u64::from(info.volume), index], info.links))
}

#[cfg(not(any(unix, windows)))]
pub(crate) fn object_key(_: &Path) -> io::Result<[u64; 2]> {
    Err(io::Error::other(
        "File identity unavailable on this platform.",
    ))
}

#[cfg(not(any(unix, windows)))]
pub(crate) fn file_key(_: &fs::File) -> io::Result<[u64; 2]> {
    Err(io::Error::other(
        "File identity unavailable on this platform.",
    ))
}

fn format_key([volume, index]: [u64; 2]) -> String {
    #[cfg(windows)]
    {
        format!("win-{volume:08x}-{index:016x}")
    }
    #[cfg(not(windows))]
    {
        format!("unix-{volume:x}-{index:x}")
    }
}

pub(crate) fn object_id(path: &Path) -> io::Result<String> {
    object_key(path).map(format_key)
}

pub(crate) fn file_id(file: &fs::File) -> io::Result<String> {
    file_key(file).map(format_key)
}

/// The identity of a library's folder: its drive and its own number. Where numbers do not last,
/// the drive alone, with a zero for the folder. (The top folder of such a drive has no entry
/// anywhere that a number could come from.)
pub fn root_id(path: &Path) -> Option<String> {
    let root = path.canonicalize().ok()?;
    if !root.is_dir() {
        return None;
    }
    #[cfg(windows)]
    let (key, volume) = {
        let file = open_object(&root).ok()?;
        (
            own_key(&root, &file).ok()?,
            volume_information(&file).ok()?.0[0],
        )
    };
    #[cfg(not(windows))]
    let (key, volume) = (path_key(&root).ok()?, object_key(&root).ok()?[0]);
    Some(format_key(key.unwrap_or([volume, 0])))
}

/// The number of the file or folder at `path`, as [`own_key`].
fn path_key(path: &Path) -> io::Result<Option<[u64; 2]>> {
    #[cfg(windows)]
    {
        own_key(path, &open_object(path)?)
    }
    #[cfg(not(windows))]
    {
        if numbers_last_below(path) {
            object_key(path).map(Some)
        } else {
            Ok(None)
        }
    }
}

/// Whether `current` is the folder that a library was last known by as `saved`. Versions before
/// 1.1.0 also saved a number for a folder whose number does not last.
pub(crate) fn same_root(saved: &str, current: &str) -> bool {
    let split = |id: &str| {
        id.rsplit_once('-')
            .map(|(a, b)| (a.to_owned(), b.to_owned()))
    };
    saved == current
        || matches!((split(saved), split(current)), (Some((drive, _)), Some((now, number)))
            if drive == now && number.bytes().all(|c| c == b'0'))
}

pub fn check_root(folder: &Path, expected: &str) -> io::Result<()> {
    if !expected.is_empty() && !root_id(folder).is_some_and(|now| same_root(expected, &now)) {
        return Err(io::Error::other(
            "The library drive changed or is offline. Reconnect the original drive.",
        ));
    }
    Ok(())
}

/// Resolve the directory just before handing it to the file manager.
/// The library itself is a valid target for videos at its top level.
pub fn reveal_directory(root: &Path, path: &Path, expected: &str) -> io::Result<PathBuf> {
    let base = root.canonicalize()?;
    let target = path.canonicalize()?;
    if !target.starts_with(&base) || !target.metadata()?.is_dir() {
        return Err(io::Error::other(
            "The folder is no longer inside this library. Rescan it first.",
        ));
    }
    check_root(&base, expected)?;
    Ok(target)
}

fn media(path: &Path) -> bool {
    match video_extension(path) {
        VideoExtension::Video => true,
        VideoExtension::Shared => crate::Core::signature::looks_like_video(path),
        VideoExtension::No => false,
    }
}

/// The walk never descends through a directory link. Check this again when
/// using a previously discovered path, since metadata on the leaf follows
/// links in its parents. The root itself can be a user-selected directory link.
pub(crate) fn plain_parent(root: &Path, path: &Path) -> bool {
    let Some(parent) = path.parent() else {
        return false;
    };
    if parent == root {
        return true;
    }
    let Ok(relative) = parent.strip_prefix(root) else {
        return false;
    };
    let mut current = root.to_path_buf();
    for component in relative.components() {
        let Component::Normal(name) = component else {
            return false;
        };
        current.push(name);
        let Ok(meta) = fs::symlink_metadata(&current) else {
            return false;
        };
        if !meta.is_dir() {
            return false;
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            if meta.file_attributes() & 0x400 != 0 {
                return false;
            }
        }
    }
    true
}

/// Follow a linked *file* only for playback and only inside the selected root.
/// Never follow a linked parent when choosing a target for removal.
pub fn playable(root: &Path, path: &Path) -> io::Result<PathBuf> {
    let base = root.canonicalize()?;
    let target = path.canonicalize()?;
    if !plain_parent(root, path) {
        return Err(io::Error::other(
            "The video's folder changed. Rescan the library.",
        ));
    }
    if !target.starts_with(&base)
        || target == base
        || !target.metadata()?.is_file()
        || !media(path)
        || (target != path && !media(&target))
    {
        return Err(io::Error::other(
            "Choose a supported media file inside this library.",
        ));
    }
    Ok(target)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Identity {
    /// `None` on a drive whose numbers do not last.
    object: Option<[u64; 2]>,
    size: u64,
    modified: SystemTime,
    canonical: PathBuf,
    directory: bool,
}

impl Identity {
    pub fn capture(root: &Path, path: &Path, directory: bool) -> io::Result<Self> {
        let changed = || {
            io::Error::other("The selected item changed or cannot be verified. Rescan the library.")
        };
        let relative = path.strip_prefix(root).map_err(|_| changed())?;
        // Joining a path to a canonical Windows folder resolves "..", so the comparison below would
        // accept a file outside the library.
        if !relative
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
        {
            return Err(changed());
        }
        let base = root.canonicalize()?;
        let canonical = path.canonicalize()?;
        if canonical == base || canonical != base.join(relative) {
            return Err(changed());
        }
        let meta = fs::symlink_metadata(path)?;
        let valid_kind = if directory {
            meta.is_dir()
        } else {
            meta.is_file() && media(path)
        };
        if !valid_kind {
            return Err(changed());
        }
        Ok(Self {
            object: path_key(path)?,
            size: meta.len(),
            modified: meta.modified()?,
            canonical,
            directory,
        })
    }

    pub fn fingerprint(&self) -> FileFingerprint {
        FileFingerprint::from_metadata(self.size, self.modified).with_object(self.object)
    }

    pub fn matches_catalog(&self, expected: &FileFingerprint) -> bool {
        expected.modified_unix_secs != 0
            && (self.object.is_none() || expected.object.is_none_or(|key| Some(key) == self.object))
            && FileFingerprint::from_metadata(self.size, self.modified) == expected.content_stamp()
    }

    pub fn unchanged(&self, root: &Path, path: &Path) -> bool {
        Self::capture(root, path, self.directory).is_ok_and(|current| current == *self)
    }
}

#[cfg(all(test, any(unix, windows)))]
mod tests {
    use super::*;

    struct Scratch(PathBuf);

    impl Scratch {
        fn new(case: &str) -> Self {
            let stamp = SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let path = std::env::temp_dir().join(format!(
                "kinochest-identity-{case}-{}-{stamp}",
                std::process::id()
            ));
            // Only take ownership after creating a fresh directory exclusively.
            fs::create_dir(&path).unwrap();
            Self(path)
        }

        fn directory(&self, name: &str) -> PathBuf {
            let path = self.0.join(name);
            fs::create_dir(&path).unwrap();
            path
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn a_size_without_a_usable_timestamp_cannot_authorize_a_file_change() {
        let scratch = Scratch::new("epoch");
        let root = scratch.directory("Movies");
        let path = root.join("Movie.mkv");
        fs::write(&path, b"first").unwrap();
        let mut selected = Identity::capture(&root, &path, false).unwrap();
        selected.modified = SystemTime::UNIX_EPOCH;
        let fingerprint = FileFingerprint::from_metadata(5, selected.modified);
        assert!(!selected.matches_catalog(&fingerprint));
    }

    #[test]
    fn same_size_and_timestamp_do_not_authorize_a_replacement_file() {
        let scratch = Scratch::new("replace");
        let root = scratch.directory("Movies");
        let path = root.join("Movie.mkv");
        fs::write(&path, b"first").unwrap();
        let selected = Identity::capture(&root, &path, false).unwrap();
        let fingerprint =
            FileFingerprint::from_metadata(5, selected.modified).with_object(selected.object);
        assert!(selected.object.is_some());
        let file = fs::File::open(&path).unwrap();
        assert_eq!(file_key(&file).ok(), selected.object);
        assert_eq!(file_id(&file).unwrap(), object_id(&path).unwrap());
        let mut different = fingerprint;
        different.modified_subsec_nanos ^= 1;
        assert!(!selected.matches_catalog(&different));
        assert!(selected.matches_catalog(&fingerprint));
        assert!(!selected.matches_catalog(&FileFingerprint::default()));
        assert!(selected.unchanged(&root, &path));

        // Keep the original object alive to prevent filesystem ID reuse.
        fs::rename(&path, root.join("Original.mkv")).unwrap();
        fs::write(&path, b"other").unwrap();
        fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(selected.modified)
            .unwrap();
        let replacement = Identity::capture(&root, &path, false).unwrap();
        assert!(!replacement.matches_catalog(&fingerprint));
        assert_eq!(file_key(&file).ok(), selected.object);
        assert_ne!(file_id(&file).unwrap(), object_id(&path).unwrap());
        assert_eq!(replacement.modified, selected.modified);
        assert!(!selected.unchanged(&root, &path));
    }

    #[test]
    fn sibling_with_a_shared_prefix_is_outside_the_library() {
        let scratch = Scratch::new("sibling");
        let root = scratch.directory("Movies");
        let sibling = scratch.directory("Movies-Archive");
        let expected = root_id(&root).unwrap();
        let inside = root.join("Movie.mkv");
        fs::write(&inside, b"movie").unwrap();
        fs::write(sibling.join("Movie.mkv"), b"movie").unwrap();
        assert_eq!(
            playable(&root, &inside).unwrap(),
            inside.canonicalize().unwrap()
        );
        assert_eq!(
            reveal_directory(&root, &root, &expected).unwrap(),
            root.canonicalize().unwrap()
        );
        assert!(Identity::capture(&root, &root, true).is_err());
        for outside in [sibling, root.join("..").join("Movies-Archive")] {
            let path = outside.join("Movie.mkv");
            assert!(path.is_file());
            assert!(playable(&root, &path).is_err());
            assert!(reveal_directory(&root, &outside, &expected).is_err());
            assert!(Identity::capture(&root, &path, false).is_err());
            assert!(Identity::capture(&root, &outside, true).is_err());
        }
    }

    #[test]
    fn numbers_count_only_where_they_stay_with_their_files() {
        for name in ["FAT", "FAT32", "exFAT", "EXFAT"] {
            assert!(changes_numbers(name), "{name}");
        }
        for name in ["NTFS", "ReFS", "CDFS", "UDF", "", "FATX"] {
            assert!(!changes_numbers(name), "{name}");
        }
        let scratch = Scratch::new("fat32");
        let root = scratch.directory("Movies");
        let (path, other) = (root.join("Alien.mkv"), root.join("Heat.mkv"));
        fs::write(&path, b"video").unwrap();
        fs::write(&other, b"video").unwrap();
        let numbered = root_id(&root).unwrap();
        let first = Identity::capture(&root, &path, false).unwrap();
        let second = object_key(&other).unwrap();
        let file = fs::File::open(&path).unwrap();
        assert!(!numbers_change(&root));
        assert!(!is_another_file(&path, &file, None));
        assert!(!is_another_file(&path, &file, first.object));
        assert!(is_another_file(&path, &file, Some(second)));
        assert!(!first.matches_catalog(&first.fingerprint().with_object(Some(second))));

        pretend_fat(&root);
        assert!(numbers_change(&root) && numbers_change(&path));
        assert!(!numbers_change(&scratch.0), "only below that folder");
        // A number saved there by an earlier version says nothing.
        assert!(!is_another_file(&path, &file, Some(second)));
        let now = Identity::capture(&root, &path, false).unwrap();
        assert_eq!(now.fingerprint(), first.fingerprint().content_stamp());
        assert!(now.matches_catalog(&first.fingerprint().with_object(Some(second))));
        assert!(now.unchanged(&root, &path));
        fs::write(&path, b"longer video").unwrap();
        assert!(!now.unchanged(&root, &path));
        // The library itself is known by its drive.
        let drive = root_id(&root).unwrap();
        assert!(drive != numbered && drive.ends_with('0'));
        check_root(&root, &numbered).unwrap();
        check_root(&root, &drive).unwrap();
    }

    #[test]
    fn a_library_folder_without_a_lasting_number_is_known_by_its_drive() {
        let drive = "win-1a2b3c4d-0000000000000000";
        let numbered = "win-1a2b3c4d-000000000000002a";
        assert!(same_root(drive, drive) && same_root(numbered, numbered));
        assert!(same_root(numbered, drive), "saved by an earlier version");
        // On a drive whose numbers last, the number has to be the same.
        assert!(!same_root(drive, numbered));
        assert!(!same_root("win-1a2b3c4d-000000000000002b", numbered));
        assert!(!same_root("win-ffffffff-000000000000002a", drive));
        assert!(!same_root("", drive) && !same_root(drive, ""));
        assert!(!same_root("unix-803-10", "unix-803-1"));
        assert!(same_root("unix-803-10", "unix-803-0"));
    }

    #[test]
    fn moving_the_library_preserves_its_identity_but_reusing_its_path_does_not() {
        let scratch = Scratch::new("move");
        let root = scratch.directory("Movies");
        let expected = root_id(&root).unwrap();
        let moved = scratch.0.join("Relocated");
        fs::rename(&root, &moved).unwrap();
        assert!(check_root(&root, &expected).is_err());
        check_root(&moved, &expected).unwrap();
        fs::create_dir(&root).unwrap();
        assert_ne!(root_id(&root).unwrap(), expected);
        assert!(check_root(&root, &expected).is_err());
        assert!(reveal_directory(&root, &root, &expected).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn playback_follows_internal_file_links_but_removal_never_follows_links() {
        use std::os::unix::fs::symlink;

        let scratch = Scratch::new("links");
        let root = scratch.directory("Movies");
        let outside = scratch.directory("Archive");
        let video = root.join("Original.mkv");
        fs::write(&video, b"movie").unwrap();
        let alias = root.join("Alias.mkv");
        symlink(video.canonicalize().unwrap(), &alias).unwrap();
        assert_eq!(
            playable(&root, &alias).unwrap(),
            video.canonicalize().unwrap()
        );
        assert!(Identity::capture(&root, &alias, false).is_err());

        let nested = root.join("Originals");
        fs::create_dir(&nested).unwrap();
        fs::write(nested.join("Another.mkv"), b"movie").unwrap();
        symlink(&nested, root.join("DirectoryLink")).unwrap();
        assert!(playable(&root, &root.join("DirectoryLink/Another.mkv")).is_err());

        fs::write(outside.join("Another.mkv"), b"movie").unwrap();
        let linked = root.join("Linked");
        symlink(outside.canonicalize().unwrap(), &linked).unwrap();
        let external = linked.join("Another.mkv");
        assert!(external.is_file());
        assert!(playable(&root, &external).is_err());
        assert!(reveal_directory(&root, &linked, &root_id(&root).unwrap()).is_err());
        assert!(Identity::capture(&root, &external, false).is_err());
    }
}
