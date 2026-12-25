//! Hands a video, a folder or a web page to Windows, as a double-click in File Explorer does.
//! Windows answers at once whether it opened, so nothing that stayed shut counts as opened.
//! These calls can wait for a sleeping drive. Make them on a background thread.
use std::borrow::Cow;
use std::io;
use std::path::Path;

/// Who has a file that Windows opened.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Opened {
    /// The program for its kind.
    Program,
    /// Nobody yet. Windows has no program for its kind and asks the user to choose one. It calls
    /// that a success, and never says whether anyone chose.
    Choice,
}

/// Opens a file with the program Windows has for its kind.
pub(crate) fn open_file(path: &Path) -> io::Result<Opened> {
    let path = ordinary(path);
    // Ask first: what the user chooses can be the program for that kind a moment later.
    let known = system::has_program(&path);
    system::open(path.as_os_str(), None)?;
    Ok(if known {
        Opened::Program
    } else {
        Opened::Choice
    })
}

/// Opens a folder in File Explorer.
pub(crate) fn open_folder(path: &Path) -> io::Result<()> {
    system::open(folder_target(&ordinary(path)).as_os_str(), Some("open"))
}

/// Opens a web page in the browser.
pub(crate) fn open_page(url: &str) -> io::Result<()> {
    system::open(url.as_ref(), Some("open"))
}

/// Why [`open_file`] did not open a file that is there. Windows' own words for a missing player
/// speak of a missing file, which sounds as if the video were gone.
pub(crate) fn reason(err: &io::Error) -> String {
    match err.raw_os_error() {
        // ERROR_NO_ASSOCIATION
        Some(1155) if cfg!(windows) => {
            "Windows has no program for this kind of file. Open the file once in File Explorer \
             and choose one there."
                .into()
        }
        // ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND
        Some(2 | 3) if cfg!(windows) => {
            "the program that Windows starts for this kind of file is missing. Install it again, \
             or open the file once in File Explorer and choose another."
                .into()
        }
        _ => err.to_string(),
    }
}

/// A resolved path carries the prefix `\\?\`, which file functions take and the shell does not
/// always. Hand over the ordinary form of the same path.
fn ordinary(path: &Path) -> Cow<'_, Path> {
    #[cfg(windows)]
    if let Some(path) = path
        .to_str()
        .and_then(crate::Core::models::ordinary_windows_path)
    {
        return Cow::Owned(path.into());
    }
    Cow::Borrowed(path)
}

/// The separator at the end says that the folder is meant. Without it Windows could start a program
/// of the same name beside the folder, `Alien.exe` for the folder `Alien`.
fn folder_target(path: &Path) -> std::path::PathBuf {
    path.join("")
}

#[cfg(windows)]
mod system {
    use std::ffi::{OsStr, OsString, c_void};
    use std::io;
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;
    use std::ptr::{null, null_mut};

    /// SHELLEXECUTEINFOW
    #[repr(C)]
    struct ExecuteInfo {
        size: u32,
        mask: u32,
        window: *mut c_void,
        verb: *const u16,
        file: *const u16,
        parameters: *const u16,
        directory: *const u16,
        show: i32,
        instance: *mut c_void,
        id_list: *mut c_void,
        class: *const u16,
        class_key: *mut c_void,
        hot_key: u32,
        icon: *mut c_void,
        process: *mut c_void,
    }

    #[cfg(target_pointer_width = "64")]
    const _: () = assert!(size_of::<ExecuteInfo>() == 112);

    #[link(name = "shell32")]
    unsafe extern "system" {
        fn ShellExecuteExW(info: *mut ExecuteInfo) -> i32;
    }

    #[link(name = "shlwapi")]
    unsafe extern "system" {
        fn AssocQueryStringW(
            flags: u32,
            question: i32,
            kind: *const u16,
            verb: *const u16,
            answer: *mut u16,
            length: *mut u32,
        ) -> i32;
    }

    #[link(name = "ole32")]
    unsafe extern "system" {
        fn CoInitializeEx(reserved: *mut c_void, mode: u32) -> i32;
        fn CoUninitialize();
    }

    /// The shell can hand the work to components that need COM on the calling thread.
    struct Com {
        ours: bool,
    }

    impl Com {
        fn start() -> Self {
            // COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE
            // SAFETY: the reserved pointer is null. A successful call is paired with
            // CoUninitialize on the same thread, because the guard cannot leave it.
            let result = unsafe { CoInitializeEx(null_mut(), 2 | 4) };
            // A thread that already uses COM in another mode keeps it as it is.
            Self { ours: result >= 0 }
        }
    }

    impl Drop for Com {
        fn drop(&mut self) {
            if self.ours {
                // SAFETY: balances the successful CoInitializeEx above.
                unsafe { CoUninitialize() };
            }
        }
    }

    fn wide(text: &OsStr) -> io::Result<Vec<u16>> {
        let mut units: Vec<u16> = text.encode_wide().collect();
        if units.contains(&0) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        units.push(0);
        Ok(units)
    }

    /// ASSOCF_INIT_IGNOREUNKNOWN. A kind that Windows does not know has no answer then. Without it,
    /// the answer is the window that asks the user for a program.
    const ONLY_KNOWN: u32 = 0x400;
    /// ASSOCSTR_COMMAND, ASSOCSTR_DELEGATEEXECUTE and ASSOCSTR_APPID. An app from the Store has no
    /// command line.
    const QUESTIONS: [i32; 3] = [1, 18, 21];

    /// Whether Windows has a program for files with the ending of this one.
    pub(super) fn has_program(file: &Path) -> bool {
        let Some(ending) = file.extension() else {
            return false;
        };
        let mut kind = OsString::from(".");
        kind.push(ending);
        let Ok(kind) = wide(&kind) else {
            return false;
        };
        let _com = Com::start();
        QUESTIONS.into_iter().any(|question| {
            let mut answer = [0u16; 1024];
            let mut length = answer.len() as u32;
            // SAFETY: kind is NUL-terminated and outlives the call. length is the number of
            // characters that answer has room for. The null verb asks for the default one.
            let result = unsafe {
                AssocQueryStringW(
                    ONLY_KNOWN,
                    question,
                    kind.as_ptr(),
                    null(),
                    answer.as_mut_ptr(),
                    &mut length,
                )
            };
            // E_POINTER: there is an answer, but no room for it.
            result >= 0 || result == 0x8000_4003_u32 as i32
        })
    }

    /// SEE_MASK_NOASYNC. This thread has no message loop, so the call must finish before it returns.
    const WAIT: u32 = 0x100;
    /// SEE_MASK_FLAG_NO_UI. KinoChest reports an error itself.
    const NO_ERROR_WINDOW: u32 = 0x400;

    /// Without a verb, Windows does what a double-click does.
    pub(super) fn open(target: &OsStr, verb: Option<&str>) -> io::Result<()> {
        let verb = verb.map(|verb| wide(verb.as_ref())).transpose()?;
        let target = wide(target)?;
        let _com = Com::start();
        let mut info = ExecuteInfo {
            size: size_of::<ExecuteInfo>() as u32,
            mask: WAIT | NO_ERROR_WINDOW,
            window: null_mut(),
            verb: verb.as_ref().map_or(null(), |verb| verb.as_ptr()),
            file: target.as_ptr(),
            parameters: null(),
            directory: null(),
            show: 1, // SW_SHOWNORMAL
            instance: null_mut(),
            id_list: null_mut(),
            class: null(),
            class_key: null_mut(),
            hot_key: 0,
            icon: null_mut(),
            process: null_mut(),
        };
        // SAFETY: info has the C layout and size of SHELLEXECUTEINFOW. The strings are
        // NUL-terminated and outlive the call; every other pointer is null, as the mask allows.
        if unsafe { ShellExecuteExW(&mut info) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

/// The systems that KinoChest also builds on for testing.
#[cfg(not(windows))]
mod system {
    use std::{ffi::OsStr, io, path::Path};

    pub(super) fn has_program(_: &Path) -> bool {
        true
    }

    pub(super) fn open(target: &OsStr, _: Option<&str>) -> io::Result<()> {
        open::that_detached(target)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_is_handed_over_with_a_separator_at_its_end() {
        let end = std::path::MAIN_SEPARATOR;
        let folder = Path::new("Films").join("Alien");
        for path in [folder.clone(), folder.join("")] {
            let target = folder_target(&path);
            assert_eq!(target, folder);
            assert_eq!(
                target.to_str().unwrap(),
                format!("Films{end}Alien{end}"),
                "{path:?}"
            );
        }
    }

    /// Opening one would put Windows' own window on the screen.
    #[cfg(windows)]
    #[test]
    fn a_kind_of_file_without_a_program_is_known_before_it_is_opened() {
        // Every Windows installs packages itself.
        for name in [r"C:\Downloads\Player.msi", "PLAYER.MSI"] {
            assert!(system::has_program(Path::new(name)), "{name}");
        }
        for name in [r"C:\Films\Alien.kinochest-no-program", r"C:\Films\Alien"] {
            assert!(!system::has_program(Path::new(name)), "{name}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn what_is_not_there_is_reported_and_not_opened() {
        let path = std::env::temp_dir().join(format!("kinochest-shell-{}.txt", std::process::id()));
        assert!(!path.exists());
        assert!(open_file(&path).is_err());
        assert!(open_folder(&path).is_err());
        assert!(open_page("https://example.invalid/\0page").is_err());
    }

    #[cfg(windows)]
    #[test]
    fn a_missing_player_is_not_reported_as_a_missing_video() {
        let text = |code| reason(&io::Error::from_raw_os_error(code));
        assert!(text(1155).contains("has no program"));
        for code in [2, 3] {
            assert!(text(code).contains("the program that Windows starts"));
        }
        assert!(!text(5).contains("program that Windows"));
    }
}
