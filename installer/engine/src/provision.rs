//! Provision the two writable locations in the application folder. Setup
//! runs elevated. Only the interactive desktop shell may launch KinoChest.
use std::{
    ffi::c_void,
    fs::{File, OpenOptions},
    io::{self, Error, Read, Result, Write},
    os::windows::{
        fs::OpenOptionsExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::Path,
    ptr::null_mut,
};
type Ptr = *mut c_void;

pub fn check_update_root(root: &Path) -> Result<()> {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    use std::path::PathBuf;
    #[link(name = "shell32")]
    unsafe extern "system" {
        fn SHGetFolderPathW(hwnd: Ptr, id: i32, token: Ptr, flags: u32, path: *mut u16) -> i32;
    }
    // This helper is x64. CSIDL_PROGRAM_FILES therefore resolves to the
    // machine's native Program Files directory, independent of the command
    // line or the caller's environment variables.
    let mut path = [0u16; 260];
    // SAFETY: SHGetFolderPathW writes to a MAX_PATH buffer.
    let status = unsafe { SHGetFolderPathW(null_mut(), 0x26, null_mut(), 0, path.as_mut_ptr()) };
    if status == 0
        && let Some(end) = path.iter().position(|&v| v == 0)
    {
        let expected = PathBuf::from(OsString::from_wide(&path[..end])).join("KinoChest");
        if root.as_os_str().eq_ignore_ascii_case(expected.as_os_str()) {
            return Ok(());
        }
    }
    Err(Error::other(
        "Run Setup to update the KinoChest installation in 64-bit Program Files.",
    ))
}

#[link(name = "user32")]
unsafe extern "system" {
    fn GetShellWindow() -> Ptr;
    fn GetWindowThreadProcessId(window: Ptr, id: *mut u32) -> u32;
}
#[link(name = "kernel32")]
unsafe extern "system" {
    fn OpenProcess(access: u32, inherit: i32, id: u32) -> Ptr;
    fn LocalFree(p: Ptr) -> Ptr;
}
#[link(name = "advapi32")]
unsafe extern "system" {
    fn OpenProcessToken(process: Ptr, access: u32, token: *mut Ptr) -> i32;
    fn GetTokenInformation(
        token: Ptr,
        class: u32,
        buffer: Ptr,
        size: u32,
        written: *mut u32,
    ) -> i32;
    fn ConvertSidToStringSidW(sid: Ptr, output: *mut *mut u16) -> i32;
    fn ConvertStringSecurityDescriptorToSecurityDescriptorW(
        text: *const u16,
        revision: u32,
        descriptor: *mut Ptr,
        size: *mut u32,
    ) -> i32;
    fn GetSecurityDescriptorOwner(sd: Ptr, owner: *mut Ptr, defaulted: *mut i32) -> i32;
    fn GetSecurityDescriptorDacl(
        sd: Ptr,
        present: *mut i32,
        acl: *mut Ptr,
        defaulted: *mut i32,
    ) -> i32;
    fn SetSecurityInfo(
        handle: Ptr,
        kind: u32,
        flags: u32,
        owner: Ptr,
        group: Ptr,
        dacl: Ptr,
        sacl: Ptr,
    ) -> u32;
}
struct Local(Ptr);
impl Drop for Local {
    fn drop(&mut self) {
        unsafe {
            LocalFree(self.0);
        }
    }
}
fn success(ok: i32) -> Result<()> {
    if ok == 0 {
        Err(Error::last_os_error())
    } else {
        Ok(())
    }
}

// The shell belongs to the interactive account, even when a different
// administrator approved the installer. Never fall back on access failure.
fn interactive_sid(require_unelevated: bool) -> Result<String> {
    unsafe {
        let window = GetShellWindow();
        if window.is_null() {
            return Err(Error::other(
                "Cannot identify the desktop account. Sign in to the intended Windows desktop and run Setup again.",
            ));
        }
        let mut pid = 0;
        if GetWindowThreadProcessId(window, &mut pid) == 0 || pid == 0 {
            return Err(Error::other("Cannot identify the Windows desktop account."));
        }
        let handle = OpenProcess(0x1000, 0, pid); // PROCESS_QUERY_LIMITED_INFORMATION
        if handle.is_null() {
            return Err(Error::last_os_error());
        }
        let shell = OwnedHandle::from_raw_handle(handle);
        let process = shell.as_raw_handle();
        let mut token = null_mut();
        success(OpenProcessToken(process, 8, &mut token))?; // TOKEN_QUERY
        let token = OwnedHandle::from_raw_handle(token);
        // TOKEN_USER starts with a pointer to the SID in this same aligned
        // buffer. A maximum-length Windows SID is 68 bytes.
        let mut storage = [0usize; 32];
        let mut size = 0;
        if require_unelevated {
            let mut elevated = 0u32;
            success(GetTokenInformation(
                token.as_raw_handle(),
                20, // TokenElevation
                std::ptr::addr_of_mut!(elevated).cast(),
                size_of_val(&elevated) as u32,
                &mut size,
            ))?;
            if elevated != 0 {
                return Err(Error::other("Open KinoChest from a standard desktop."));
            }
        }
        success(GetTokenInformation(
            token.as_raw_handle(),
            1,
            storage.as_mut_ptr().cast(),
            size_of_val(&storage) as u32,
            &mut size,
        ))?;
        let mut text = null_mut();
        success(ConvertSidToStringSidW(storage[0] as Ptr, &mut text))?;
        let _text = Local(text.cast());
        let mut len = 0;
        while *text.add(len) != 0 {
            len += 1;
        }
        let sid = String::from_utf16(std::slice::from_raw_parts(text, len))
            .map_err(|_| Error::other("Invalid Windows account identifier."))?;
        Ok(sid)
    }
}

pub fn open_installed(root: &Path) -> Result<()> {
    check_update_root(root)?;
    let executable = crate::launch_target(root, &crate::FILES, &interactive_sid(true)?)?;
    desktop_open(&executable, root).map_err(Error::other)
}

// Ask the existing Explorer desktop to perform the ordinary Open action.
// In particular, the person who approved UAC may be a different user.
// A missing desktop or failed COM call never falls back to elevated launch.
fn desktop_open(executable: &Path, root: &Path) -> windows::core::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows::{
        Win32::{
            System::{
                Com::{
                    CLSCTX_LOCAL_SERVER, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE,
                    CoAllowSetForegroundWindow, CoCreateInstance, CoInitializeEx, CoUninitialize,
                    IDispatch, IServiceProvider,
                },
                Variant::VARIANT,
            },
            UI::Shell::{
                CSIDL_DESKTOP, IShellBrowser, IShellDispatch2, IShellFolderViewDual, IShellWindows,
                SID_STopLevelBrowser, SVGIO_BACKGROUND, SWC_DESKTOP, SWFO_NEEDDISPATCH,
                ShellWindows,
            },
        },
        core::{BSTR, Interface},
    };
    struct Apartment;
    impl Drop for Apartment {
        fn drop(&mut self) {
            // SAFETY: Created only after a successful CoInitializeEx on this thread.
            unsafe { CoUninitialize() }
        }
    }
    let wide = |path: &Path| BSTR::from_wide(&path.as_os_str().encode_wide().collect::<Vec<_>>());
    // SAFETY: All interfaces and automation values outlive their calls and
    // are released before uninitialising the single-threaded COM apartment.
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE).ok()?;
        let _apartment = Apartment;
        let windows: IShellWindows = CoCreateInstance(&ShellWindows, None, CLSCTX_LOCAL_SERVER)?;
        let empty = VARIANT::default();
        let mut hwnd = 0;
        let desktop = windows.FindWindowSW(
            &VARIANT::from(CSIDL_DESKTOP as i32),
            &empty,
            SWC_DESKTOP,
            &mut hwnd,
            SWFO_NEEDDISPATCH,
        )?;
        let services: IServiceProvider = desktop.cast()?;
        let browser: IShellBrowser = services.QueryService(&SID_STopLevelBrowser)?;
        let background: IDispatch = browser
            .QueryActiveShellView()?
            .GetItemObject(SVGIO_BACKGROUND)?;
        let folder: IShellFolderViewDual = background.cast()?;
        let shell: IShellDispatch2 = folder.Application()?.cast()?;
        let _ = CoAllowSetForegroundWindow(&shell, None);
        shell.ShellExecute(
            &wide(executable),
            &empty,
            &VARIANT::from(wide(root)),
            &VARIANT::from("open"),
            &VARIANT::from(1i32),
        )
    }
}

fn checked(path: &Path, dir: bool, create: bool) -> Result<File> {
    // Open the actual object, with no delete sharing, and validate the same
    // handle that receives the ACL. Never follow a final junction or symlink.
    // MAXIMUM_ALLOWED prevents SetSecurityInfo from propagating this update
    // to existing children. Inheritance applies to future files only.
    let file = OpenOptions::new()
        .access_mode(0x02000000)
        .share_mode(0)
        .custom_flags(0x00200000 | 0x02000000) // OPEN_REPARSE_POINT | BACKUP_SEMANTICS
        .read(true)
        .write(create)
        .create_new(create)
        .open(path)?;
    crate::check_open_object(&file, path, dir)?;
    Ok(file)
}

fn protect(file: &File, rules: &str) -> Result<()> {
    // Make Administrators the owner so the unelevated installer account
    // cannot take advantage of implicit owner rights to rewrite the DACL.
    let sddl: Vec<u16> = format!("O:BAD:P{rules}")
        .encode_utf16()
        .chain([0])
        .collect();
    let mut descriptor = null_mut();
    unsafe {
        success(ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            1,
            &mut descriptor,
            null_mut(),
        ))?;
        let _descriptor = Local(descriptor);
        let mut owner = null_mut();
        let mut acl = null_mut();
        let (mut present, mut defaulted) = (0, 0);
        success(GetSecurityDescriptorOwner(
            descriptor,
            &mut owner,
            &mut defaulted,
        ))?;
        success(GetSecurityDescriptorDacl(
            descriptor,
            &mut present,
            &mut acl,
            &mut defaulted,
        ))?;
        if owner.is_null() || present == 0 || acl.is_null() {
            return Err(Error::other("Invalid file permissions."));
        }
        // SE_FILE_OBJECT, PROTECTED_DACL | DACL | OWNER_SECURITY_INFORMATION
        let err = SetSecurityInfo(
            file.as_raw_handle(),
            1,
            0x80000005,
            owner,
            null_mut(),
            acl,
            null_mut(),
        );
        if err != 0 {
            return Err(Error::from_raw_os_error(err as i32));
        }
    }
    Ok(())
}

fn resolve_owner(root: &Path) -> Result<(String, bool)> {
    let marker = root.join("KinoChest.owner");
    match checked(&marker, false, false) {
        Ok(mut file) => {
            if file.metadata()?.len() > 192 {
                return Err(Error::other("Invalid KinoChest.owner."));
            }
            let mut sid = String::new();
            file.read_to_string(&mut sid)?;
            crate::validate_owner_sid(&sid)?;
            return Ok((sid, false));
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => (),
        Err(e) => return Err(e),
    }
    crate::check_unowned_library(root, &crate::FILES)?;
    let sid = interactive_sid(false).map_err(|e| {
        Error::other(format!(
            "Sign in to the intended Windows desktop and retry. {e}"
        ))
    })?;
    crate::validate_owner_sid(&sid)?;
    Ok((sid, true))
}

pub fn preflight(root: &Path) -> Result<()> {
    resolve_owner(root)?;
    for (name, directory) in [("data", true), ("settings.axn2", false)] {
        let path = root.join(name);
        if crate::check(&path, directory)? {
            drop(checked(&path, directory, false)?);
        }
    }
    Ok(())
}

fn owner(root: &Path) -> Result<String> {
    let (sid, create) = resolve_owner(root)?;
    if !create {
        return Ok(sid);
    }
    let marker = root.join("KinoChest.owner");
    // Publish a complete record on the same volume before granting access.
    // Setup owns this private transaction directory and cleans it on failure.
    let pending = root.join(crate::TRANSACTION).join("owner.new");
    let mut file = checked(&pending, false, true)?;
    protect(&file, "(A;;FA;;;SY)(A;;FA;;;BA)")?;
    file.write_all(sid.as_bytes())?;
    file.sync_all()?;
    drop(file);
    crate::move_without_replacing(&pending, &marker)?;
    Ok(sid)
}

pub fn prepare(root: &Path) -> Result<()> {
    // The caller has checked all ancestors for reparse points and holds
    // the setup lock. No recursive access to the content of a library.
    let data = root.join("data");
    drop(checked(&data, true, false)?);
    let sid = owner(root)?;
    let path = root.join("settings.axn2");
    let settings = match checked(&path, false, false) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => checked(&path, false, true)?,
        other => other?,
    };
    protect(
        &settings,
        &format!("(A;;FA;;;SY)(A;;FA;;;BA)(A;;FRFW;;;{sid})"),
    )?;
    let dir = checked(&data, true, false)?;
    // This directory: read, traverse and add files/subdirectories only.
    // Inherited on children: Modify. The user cannot remove or rename
    // data itself, replace settings.axn2, or add siblings to the program.
    protect(
        &dir,
        &format!(
            "(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;;0x1200af;;;{sid})(A;OICIIO;0x1301bf;;;{sid})"
        ),
    )
}
