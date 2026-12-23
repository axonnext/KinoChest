//! Deletes KinoChest's folder for the KinoChest uninstaller: the program and Help, the settings,
//! the owner record, and the data folder with its catalogue, keys, exports and posters, along with
//! anything else in there. Everything moves aside first, so a file that is still in use stops the
//! removal with nothing changed. A movie or television file in there stops it too: the uninstaller
//! never deletes one.
//!
//! The folder is never a parameter. It is always KinoChest in the 64-bit Program Files folder, so
//! nothing can point this program at another one while it has administrator rights.
use std::{
    env,
    ffi::OsString,
    fs::{self, File, TryLockError},
    io::{Error, ErrorKind, Result},
    path::{Path, PathBuf},
    process::ExitCode,
    thread,
    time::Duration,
};

#[path = "../../../installer/reply.rs"]
mod reply;
#[path = "../../../src/KinoChest/Core/video_files.rs"]
mod video_files;
use video_files::{VideoExtension, video_extension};

/// KinoChest holds this record open while it runs, and nobody can move it meanwhile.
const MARK: &str = "KinoChest.install";
/// KinoChest also locks the library it has open.
const LOCKS: [&str; 2] = ["data/kinochest.lock", "kinochest.lock"];
/// KinoChest does not start while this folder is there.
const WORK: &str = ".KinoChest-transaction";
const CLOSE: &str = "Close KinoChest in every Windows account and try again.";

/// Exit codes for the uninstaller.
const NOTHING_THERE: u8 = 4;
const STOPPED: u8 = 5;
const RESTART: u8 = 7;

fn main() -> ExitCode {
    let command = env::args().nth(1);
    let result = program_folder().and_then(|root| match command.as_deref() {
        Some("check") => check(&root).map(|found| match found {
            true => (0, "Ready to remove KinoChest."),
            false => (NOTHING_THERE, "KinoChest's folder is already gone."),
        }),
        Some("remove") => remove(&root, usize::MAX).map(|gone| match gone {
            true => (0, "Deleted KinoChest's folder."),
            false => (
                RESTART,
                "Windows deletes the files still in use when it restarts.",
            ),
        }),
        _ => Ok((2, "Use check or remove.")),
    });
    let (code, message) = match result {
        Ok((code, message)) => (code, message.to_owned()),
        Err(error) => (STOPPED, error.to_string()),
    };
    reply::reply(&message);
    ExitCode::from(code)
}

/// Says whether there is a folder to delete. An error says why it cannot be deleted now.
fn check(root: &Path) -> Result<bool> {
    if !folder(root)? {
        return Ok(false);
    }
    for name in LOCKS {
        hold(&root.join(name))?;
    }
    #[cfg(windows)]
    {
        use std::{fs::OpenOptions, os::windows::fs::OpenOptionsExt};
        const DELETE: u32 = 0x0001_0000;
        match OpenOptions::new().access_mode(DELETE).open(root.join(MARK)) {
            Err(error) if error.kind() != ErrorKind::NotFound => return Err(in_use(MARK, &error)),
            _ => {}
        }
    }
    if let Some(video) = find_video(root)? {
        return Err(Error::other(format!(
            "Move {} to another folder and try again. The uninstaller never deletes movie or television files.",
            video.display()
        )));
    }
    Ok(true)
}

/// The first movie or television file in the folder. A link to one is only a link.
fn find_video(folder: &Path) -> Result<Option<PathBuf>> {
    for entry in fs::read_dir(folder)? {
        let path = entry?.path();
        let kind = path.symlink_metadata()?;
        if kind.is_dir() {
            if let Some(video) = find_video(&path)? {
                return Ok(Some(video));
            }
        } else if kind.is_file() && video_extension(&path) != VideoExtension::No {
            return Ok(Some(path));
        }
    }
    Ok(None)
}

/// Whether the folder is there. A link in its place could lead out of KinoChest's folder.
fn folder(path: &Path) -> Result<bool> {
    match path.symlink_metadata() {
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
        Ok(found) if found.is_dir() => Ok(true),
        Ok(_) => Err(Error::other(format!(
            "{} is a link or a file, not a folder. Delete it yourself and try again.",
            path.display()
        ))),
    }
}

/// Locks a library as KinoChest does while it has it open.
fn hold(path: &Path) -> Result<Option<File>> {
    if !path.symlink_metadata().is_ok_and(|found| found.is_file()) {
        return Ok(None);
    }
    let library = File::open(path).map_err(|error| in_use(MARK, &error))?;
    library.try_lock().map_err(|error| match error {
        TryLockError::WouldBlock => Error::other(CLOSE),
        TryLockError::Error(error) => in_use(MARK, &error),
    })?;
    Ok(Some(library))
}

fn in_use(name: &str, error: &Error) -> Error {
    // Sharing and lock violations. Windows answers a folder with an open file inside with 5.
    match error.raw_os_error() {
        Some(32 | 33) if name == MARK => Error::other(CLOSE),
        Some(5 | 32 | 33) if name != MARK => Error::other(format!(
            "Close the programs and windows that use {name} and try again. {error}"
        )),
        _ => Error::other(format!("Windows could not move {name}. {error}")),
    }
}

/// Deletes the folder. False when a file could not be deleted yet: KinoChest is gone by then, and
/// Windows deletes the rest when it restarts.
fn remove(root: &Path, fail: usize) -> Result<bool> {
    if !check(root)? {
        return Ok(true);
    }
    let locks = [hold(&root.join(LOCKS[0]))?, hold(&root.join(LOCKS[1]))?];
    // An interrupted Setup or removal can have left the folder. Its contents go too.
    let work = root.join(WORK);
    let left_before = folder(&work)?;
    if !left_before {
        fs::create_dir(&work)?;
    }
    let aside = (0..)
        .map(|number| work.join(format!("removed-{number}")))
        .find(|path| path.symlink_metadata().is_err())
        .expect("a free name");
    fs::create_dir(&aside)?;
    // KinoChest cannot start any more. Windows does not move a folder with an open file inside.
    drop(locks);
    let mut moved = Vec::new();
    if let Err(error) = set_aside(root, &aside, &mut moved, fail) {
        for name in moved.iter().rev() {
            put_back(&aside.join(name), &root.join(name))?;
        }
        fs::remove_dir(aside)?;
        if !left_before {
            fs::remove_dir(work)?;
        }
        return Err(error);
    }
    // A virus scanner can hold a file for a moment, and a window can keep the folder open.
    let gone = [0, 200, 500, 1000, 2000].into_iter().any(|wait| {
        thread::sleep(Duration::from_millis(wait));
        let Err(error) = fs::remove_dir_all(root) else {
            return true;
        };
        #[cfg(windows)]
        clear_read_only(root);
        error.kind() == ErrorKind::NotFound
    });
    #[cfg(windows)]
    if !gone {
        delete_at_restart(root);
    }
    Ok(gone)
}

/// Moves everything in the folder, whatever it is. A link moves as a link.
fn set_aside(root: &Path, aside: &Path, moved: &mut Vec<OsString>, fail: usize) -> Result<()> {
    let mut names = Vec::new();
    for entry in fs::read_dir(root)? {
        let name = entry?.file_name();
        if name != WORK {
            names.push(name);
        }
    }
    // The record first: a running KinoChest stops the removal before anything has moved.
    names.sort_by_key(|name| (name != MARK, name.clone()));
    for (number, name) in names.into_iter().enumerate() {
        fs::rename(root.join(&name), aside.join(&name))
            .map_err(|error| in_use(&name.to_string_lossy(), &error))?;
        moved.push(name);
        if number == fail {
            return Err(Error::other("Simulated interruption"));
        }
    }
    Ok(())
}

fn put_back(from: &Path, to: &Path) -> Result<()> {
    if to.symlink_metadata().is_err() && fs::rename(from, to).is_ok() {
        return Ok(());
    }
    Err(Error::other(format!(
        "KinoChest is only partly removed. Close the programs and windows that use {} and run the uninstaller again.",
        to.display()
    )))
}

/// Older versions of Windows do not delete a read-only file. Links are not followed.
#[cfg(windows)]
#[allow(clippy::permissions_set_readonly_false)] // It only clears the attribute on Windows.
fn clear_read_only(path: &Path) {
    let Ok(found) = path.symlink_metadata() else {
        return;
    };
    let mut rights = found.permissions();
    if rights.readonly() && !found.is_symlink() {
        rights.set_readonly(false);
        let _ = fs::set_permissions(path, rights);
    }
    if found.is_dir() {
        for entry in fs::read_dir(path).into_iter().flatten().flatten() {
            clear_read_only(&entry.path());
        }
    }
}

/// Leaves what is still there for Windows to delete when it restarts, the contents of a folder
/// before the folder. Links are deleted, never followed.
#[cfg(windows)]
fn delete_at_restart(path: &Path) {
    use std::os::windows::ffi::OsStrExt;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn MoveFileExW(from: *const u16, to: *const u16, flags: u32) -> i32;
    }
    const DELAY_UNTIL_REBOOT: u32 = 4;
    if path.symlink_metadata().is_ok_and(|found| found.is_dir()) {
        for entry in fs::read_dir(path).into_iter().flatten().flatten() {
            delete_at_restart(&entry.path());
        }
    }
    let name: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: The name is a live, NUL-terminated buffer. Without a new name Windows deletes the file.
    unsafe { MoveFileExW(name.as_ptr(), std::ptr::null(), DELAY_UNTIL_REBOOT) };
}

/// KinoChest in the 64-bit Program Files folder, as Windows names it.
#[cfg(windows)]
fn program_folder() -> Result<PathBuf> {
    use std::{ffi::c_void, os::windows::ffi::OsStringExt, ptr::null_mut};
    #[link(name = "shell32")]
    unsafe extern "system" {
        fn SHGetFolderPathW(
            window: *mut c_void,
            folder: i32,
            token: *mut c_void,
            flags: u32,
            path: *mut u16,
        ) -> i32;
    }
    const PROGRAM_FILES: i32 = 0x26;
    let mut path = [0_u16; 260];
    // SAFETY: SHGetFolderPathW writes at most MAX_PATH characters, with their terminator.
    let status =
        unsafe { SHGetFolderPathW(null_mut(), PROGRAM_FILES, null_mut(), 0, path.as_mut_ptr()) };
    match path.iter().position(|unit| *unit == 0) {
        Some(end) if status == 0 && end > 0 => {
            Ok(PathBuf::from(OsString::from_wide(&path[..end])).join("KinoChest"))
        }
        _ => Err(Error::other(
            "Windows could not name the Program Files folder.",
        )),
    }
}

#[cfg(not(windows))]
fn program_folder() -> Result<PathBuf> {
    Err(ErrorKind::Unsupported.into())
}

#[cfg(test)]
mod tests;
