//! Where the program, its settings and its data are.
use super::*;

/// Keep the marker open until shutdown so Setup cannot replace a running copy.
pub struct AppFolders {
    pub program: PathBuf,
    marker: Option<File>,
}

impl AppFolders {
    pub fn installed(&self) -> bool {
        self.marker.is_some()
    }
}

// Setup publishes the installation record before its final verification.
// The transaction directory remains authoritative until verification succeeds.
fn check_setup_idle(program: &Path) -> io::Result<()> {
    match fs::symlink_metadata(program.join(".KinoChest-transaction")) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
        Ok(_) => Err(io::Error::other(
            "KinoChest Setup is still running or was interrupted. Wait for Setup to finish before opening KinoChest.",
        )),
    }
}

fn startup_file_options() -> OpenOptions {
    let mut options = media_identity::read_options();
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(0x0020_0000); // FILE_FLAG_OPEN_REPARSE_POINT
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW);
    }
    options
}

impl AppFolders {
    /// The lock can hold the catalogue creation journal. Never create it
    /// through a redirected data folder or share it with an unrelated file.
    pub(crate) fn lock_library(&self) -> io::Result<File> {
        check_setup_idle(&self.program)?;
        let directory = if self.installed() {
            self.program.join("data")
        } else {
            self.program.clone()
        };
        let path = directory.join("kinochest.lock");
        let check_parent = || {
            if !media_identity::plain_parent(&self.program, &path) {
                return Err(io::Error::other(
                    "Check the KinoChest data folder. Run Setup to repair a missing folder.",
                ));
            }
            Ok(())
        };
        check_parent()?;
        update::present(&path, false)?;
        let mut options = startup_file_options();
        options.write(true).create(true).truncate(false);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            options.share_mode(3); // Hold the name while permitting other lock attempts.
        }
        let file = options.open(&path)?;
        file.try_lock().map_err(|error| match error {
            fs::TryLockError::WouldBlock => io::Error::other("KinoChest is already open."),
            fs::TryLockError::Error(error) => error,
        })?;
        check_parent()?;
        if !update::present(&path, false)? || !file.metadata()?.is_file() {
            return Err(io::Error::other("Expected a regular KinoChest lock file."));
        }
        #[cfg(any(unix, windows))]
        if !media_identity::single_link(&file)? || !owns_sibling(&path, &file) {
            return Err(io::Error::other(
                "The KinoChest lock file is linked or was replaced.",
            ));
        }
        check_setup_idle(&self.program)?;
        Ok(file)
    }
}

pub fn app_folders() -> io::Result<AppFolders> {
    let program = executable_directory(std::env::current_exe())?;
    resolve_folders(program)
}

pub fn app_dir() -> io::Result<PathBuf> {
    Ok(app_folders()?.program)
}

pub(super) fn resolve_folders(program: PathBuf) -> io::Result<AppFolders> {
    check_setup_idle(&program)?;
    let marker = program.join("KinoChest.install");
    let repair = || io::Error::other("Run KinoChest Setup to repair the installation record.");
    if !update::present(&marker, false)? {
        if update::present(&program.join("KinoChest.owner"), false)? {
            return Err(repair());
        }
        check_setup_idle(&program)?;
        return Ok(AppFolders {
            program,
            marker: None,
        });
    }
    let options = startup_file_options();
    #[cfg(windows)]
    let options = {
        let mut options = options;
        use std::os::windows::fs::OpenOptionsExt;
        // FILE_SHARE_READ prevents replacing the record during this session.
        options.share_mode(1);
        options
    };
    let mut file = options.open(&marker)?;
    #[cfg(any(unix, windows))]
    if !media_identity::single_link(&file)? || !owns_sibling(&marker, &file) {
        return Err(repair());
    }
    const EXPECTED: &[u8] = b"KinoChest NSIS v1";
    let mut data = [0u8; EXPECTED.len()];
    if file.metadata()?.len() != EXPECTED.len() as u64
        || file.read_exact(&mut data).is_err()
        || data.as_slice() != EXPECTED
    {
        return Err(repair());
    }
    check_setup_idle(&program)?;
    Ok(AppFolders {
        program,
        marker: Some(file),
    })
}

pub(super) fn executable_directory(executable: io::Result<PathBuf>) -> io::Result<PathBuf> {
    let exe = executable?;
    exe.parent()
        .filter(|dir| dir.is_absolute() && exe.file_name().is_some())
        .map(Path::to_path_buf)
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "Expected an absolute executable path.",
            )
        })
}

/// Where a copy keeps its keys: `keys.axn2`, in the data folder below the settings file (`config_path`). It is
/// written only once there are keys to keep, so a new copy's folder has none until then, and a
/// `keys.axn2` copied there before the copy's first start is read, not replaced.
pub fn keys_file_path(config_path: &Path) -> PathBuf {
    config_path.with_file_name("data").join(KEYS_AXN2_FILE)
}
