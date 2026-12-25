mod inspect;
#[cfg(all(windows, not(test)))]
mod provision;
#[cfg(not(test))]
#[path = "../../reply.rs"]
mod reply;
use sha2::{Digest, Sha256};
use std::{
    env,
    fmt::Write,
    fs,
    io::{self, Error, Read, Result},
    path::Path,
};
// The files that Setup installs, each with its SHA-256 digest. installer/build.ps1 lists the files
// it packs in manifest.txt, and Setup unpacks that list beside this engine.
#[cfg(not(test))]
static FILES: std::sync::LazyLock<Vec<(&str, &str)>> = std::sync::LazyLock::new(|| {
    env::current_exe()
        .and_then(|engine| fs::read_to_string(engine.with_file_name("manifest.txt")))
        .ok()
        .and_then(|list| parse_manifest(list.leak()))
        .unwrap_or_else(|| {
            reply::reply("This copy of Setup is incomplete. Download it again.");
            std::process::exit(2)
        })
});
const MARK: &str = "KinoChest.install";
const MARK_CONTENTS: &[u8] = b"KinoChest NSIS v1";
const HINT: &str = "KinoChest.source";
/// The uninstaller, a program of its own and one of the files Setup installs.
const UN: &str = "Uninstall KinoChest.exe";
const TRANSACTION: &str = ".KinoChest-transaction";
/// Reads a list of names and digests. One damaged line makes the whole list worthless.
fn parse_manifest(list: &str) -> Option<Vec<(&str, &str)>> {
    let mut files = Vec::new();
    for line in list.lines() {
        let (digest, name) = line.split_once("  ")?;
        let hex = |c| matches!(c, b'0'..=b'9' | b'a'..=b'f');
        let local = |part: &str| !matches!(part, "" | "." | "..") && !part.contains(['\\', ':']);
        if digest.len() != 64 || !digest.bytes().all(hex) || !name.split('/').all(local) {
            return None;
        }
        files.push((name, digest));
    }
    ["kinochest.exe", UN]
        .iter()
        .all(|program| files.iter().any(|(name, _)| name == program))
        .then_some(files)
}
fn validate_owner_sid(sid: &str) -> Result<()> {
    // SID strings recorded by this installer consist solely of decimal
    // authority and subauthority components. Do not interpolate arbitrary
    // descriptor syntax or bind a new library to a system service.
    let account = sid
        .strip_prefix("S-1-5-21-")
        .or_else(|| sid.strip_prefix("S-1-12-1-"));
    if !account.is_some_and(|a| {
        let parts = a.split('-');
        parts.clone().count() == 4
            && parts
                .clone()
                .all(|part| part.parse::<u32>().is_ok_and(|n| n.to_string() == part))
    }) {
        return Err(Error::other(
            "Cannot identify the library owner. Run Setup from the intended user's desktop, or restore KinoChest.owner if it was damaged.",
        ));
    }
    Ok(())
}

fn check(p: &Path, dir: bool) -> Result<bool> {
    let m = match p.symlink_metadata() {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e),
    };
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if m.file_attributes() & 1024 != 0 {
            return Err(Error::other("Choose a folder without junctions or links."));
        }
    }
    if m.is_symlink() || m.is_dir() != dir || (!dir && !m.is_file()) {
        return Err(Error::other(format!(
            "Unexpected file type at {}",
            p.display()
        )));
    }
    Ok(true)
}

fn check_destination(root: &Path) -> Result<()> {
    if !root.is_absolute() || root.file_name().is_none() {
        return Err(Error::other("Choose a dedicated KinoChest folder."));
    }
    // Check each parent before looking up a child through it.
    for p in root.ancestors().collect::<Vec<_>>().into_iter().rev() {
        check(p, true)?;
    }
    if check(&root.join(TRANSACTION), true)? {
        return Err(Error::other(
            "An interrupted installation was found. Preserve .KinoChest-transaction and check its old and new folders before retrying.",
        ));
    }
    Ok(())
}

// A guide page can have the expected digest and still point outside the
// installation. Check hard links as well as symlinks and reparse points.
fn check_program_file(path: &Path) -> Result<bool> {
    if !check(path, false)? {
        return Ok(false);
    }
    #[cfg(windows)]
    check_open_object(&fs::File::open(path)?, path, false)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if path.symlink_metadata()?.nlink() != 1 {
            return Err(Error::other(format!("Linked file at {}", path.display())));
        }
    }
    Ok(true)
}

fn valid_marker(marker: &Path) -> Result<bool> {
    Ok(fs::metadata(marker)?.len() == MARK_CONTENTS.len() as u64
        && fs::read(marker)? == MARK_CONTENTS)
}

// Before assigning a new owner, accept only program files and an empty
// data directory. Never infer that an unfamiliar file is safe to take over.
#[cfg(any(test, windows))]
fn check_unowned_library(root: &Path, files: &[(&str, &str)]) -> Result<()> {
    if !check(root, true)? {
        return Ok(());
    }
    for entry in fs::read_dir(root)? {
        let name = entry?.file_name();
        let known = [MARK, HINT, TRANSACTION, "data", "resources", "Help"]
            .into_iter()
            .chain(files.iter().map(|f| f.0))
            .any(|allowed| name.eq_ignore_ascii_case(std::ffi::OsStr::new(allowed)));
        if !known {
            return Err(Error::other(
                "Restore KinoChest.owner before repairing an existing library.",
            ));
        }
    }
    let data = root.join("data");
    if check(&data, true)? && fs::read_dir(&data)?.next().transpose()?.is_some() {
        return Err(Error::other(
            "The data folder already contains files. Restore KinoChest.owner before continuing.",
        ));
    }
    Ok(())
}

// Someone can put a saved library back before running Setup again. A missing
// or broken marker alone is never evidence of a library to keep.
fn retained_library(root: &Path) -> Result<bool> {
    let owner = root.join("KinoChest.owner");
    if !check_program_file(&owner)? || fs::metadata(&owner)?.len() > 192 {
        return Ok(false);
    }
    validate_owner_sid(&fs::read_to_string(owner)?)?;
    Ok(check_program_file(&root.join("settings.axn2"))?
        || check(&root.join("data/catalogue"), true)?
        || check_program_file(&root.join("data/keys.axn2"))?
        || check_program_file(&root.join("data/media_catalog.axn2"))?
        || check_program_file(&root.join("data/settings.axn2.pending"))?
        || check_program_file(&root.join("data/kinochest.lock"))?)
}

#[cfg(windows)]
fn check_open_object(file: &fs::File, path: &Path, dir: bool) -> Result<()> {
    use std::os::windows::io::AsRawHandle;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetFileInformationByHandle(file: *mut std::ffi::c_void, info: *mut [u32; 13]) -> i32;
    }
    // BY_HANDLE_FILE_INFORMATION contains 13 DWORDs. Check the actual handle
    // used for locking or permissions, even if the directory entry changed.
    let mut info = [0u32; 13];
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return Err(Error::last_os_error());
    }
    let attr = info[0];
    if attr & 0x400 != 0 || (attr & 0x10 != 0) != dir || (!dir && info[10] != 1) {
        return Err(Error::other(format!(
            "Refusing linked or unexpected object at {}",
            path.display()
        )));
    }
    Ok(())
}

fn setup_access_error(e: Error, operation: &str) -> Error {
    // Windows can reject the open itself, before a lock or rename is
    // attempted. Only sharing and byte-range conflicts mean a busy file.
    if cfg!(windows) && matches!(e.raw_os_error(), Some(32 | 33)) {
        Error::other(format!(
            "Close KinoChest in every Windows account and retry. {e}"
        ))
    } else {
        Error::other(format!("Setup could not {operation}. {e}"))
    }
}

fn marker_error(e: Error) -> Error {
    setup_access_error(e, &format!("access {MARK}"))
}

fn library_access_error(e: Error) -> Error {
    setup_access_error(e, "access the library lock file")
}

fn library_lock_error(e: fs::TryLockError) -> Error {
    match e {
        fs::TryLockError::WouldBlock => {
            Error::other("Close KinoChest in every Windows account and retry.")
        }
        fs::TryLockError::Error(cause) => setup_access_error(cause, "lock the library"),
    }
}

// A library lock file can contain a recovery journal. Never create,
// truncate or rewrite it. Keep each existing lock until the operation ends.
fn hold_writer_lock(path: &Path) -> Result<Option<fs::File>> {
    if !check(path, false).map_err(library_access_error)? {
        return Ok(None);
    }
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.share_mode(3).custom_flags(0x0020_0000); // No delete sharing or redirection.
    }
    let file = options.open(path).map_err(library_access_error)?;
    #[cfg(windows)]
    check_open_object(&file, path, false)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let opened = file.metadata()?;
        let named = path.symlink_metadata()?;
        if !opened.is_file()
            || opened.nlink() != 1
            || (opened.dev(), opened.ino()) != (named.dev(), named.ino())
        {
            return Err(Error::other(format!(
                "Invalid lock file at {}",
                path.display()
            )));
        }
    }
    file.try_lock().map_err(library_lock_error)?;
    Ok(Some(file))
}

fn matches_hash(p: &Path, h: &str) -> Result<bool> {
    file_matches_hash(fs::File::open(p)?, h)
}

fn file_matches_hash(file: impl Read, h: &str) -> Result<bool> {
    Ok(file_digest(file)? == h)
}

fn file_digest(mut file: impl Read) -> Result<String> {
    let mut d = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        match file.read(&mut buffer) {
            Ok(0) => break,
            Ok(n) => d.update(&buffer[..n]),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    let mut actual = String::with_capacity(64);
    for byte in d.finalize() {
        write!(actual, "{byte:02x}").unwrap();
    }
    Ok(actual)
}

fn verify(p: &Path, h: &str) -> Result<()> {
    if !matches_hash(p, h)? {
        return Err(Error::other(format!(
            "Verification failed for {}",
            p.display()
        )));
    }
    Ok(())
}
#[derive(Clone, Copy, PartialEq)]
enum Action {
    Install,
    Update,
    Repair,
}

impl Action {
    // Only a new installation or an explicit repair can create writable
    // personal locations, assign an owner or refresh their permissions.
    fn provision_library(self) -> bool {
        matches!(self, Self::Install | Self::Repair)
    }
}

#[cfg(test)]
fn transact(
    root: &Path,
    src: &Path,
    action: Action,
    files: &[(&str, &str)],
    fail: usize,
) -> Result<()> {
    transact_with_source(root, src, action, files, fail, None).map(|_| ())
}

// Record only the directory of a neighbouring executable. The normal
// user, never the elevated installer, opens the source library.
fn source_hint<'a>(old: Option<&'a Path>, root: &Path) -> Option<&'a str> {
    let exe = old?;
    let folder = exe.parent()?;
    if !exe.is_absolute()
        || exe.file_name()? != "kinochest.exe"
        || folder == root
        || folder.parent().is_none()
    {
        return None;
    }
    #[cfg(windows)]
    if !matches!(folder.components().next(),Some(std::path::Component::Prefix(p)) if matches!(p.kind(), std::path::Prefix::Disk(_)))
    {
        return None;
    }
    if !exe.symlink_metadata().ok()?.is_file() {
        return None;
    }
    folder.to_str()
}

// A failed first install can leave empty destination folders and an owner
// record if Setup stopped between assigning ownership and creating settings.
// Recognise only those exact leftovers. Never clear an unfamiliar folder.
fn empty_or_unfinished_install(root: &Path) -> Result<bool> {
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let path = entry.path();
        match entry.file_name().to_str() {
            Some("data" | "resources" | "Help") => {
                if !check(&path, true)? || fs::read_dir(path)?.next().transpose()?.is_some() {
                    return Ok(false);
                }
            }
            Some("KinoChest.owner") => {
                if !check(&path, false)? || fs::metadata(&path)?.len() > 192 {
                    return Err(Error::other("Invalid KinoChest.owner."));
                }
                validate_owner_sid(&fs::read_to_string(path)?)?;
            }
            _ => return Ok(false),
        }
    }
    Ok(true)
}

// A file can appear at a vacated path during either publication or rollback.
// Reserve the name as part of the move, including for the installation and
// ownership records. A separate existence check leaves a window for collisions.
#[cfg(windows)]
fn move_without_replacing(source: &Path, destination: &Path) -> Result<()> {
    use std::os::windows::ffi::OsStrExt;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn MoveFileExW(from: *const u16, to: *const u16, flags: u32) -> i32;
    }
    let wide = |p: &Path| p.as_os_str().encode_wide().chain([0]).collect::<Vec<_>>();
    let from = wide(source);
    let to = wide(destination);
    // SAFETY: Both paths are live, NUL-terminated buffers. Use
    // MOVEFILE_WRITE_THROUGH without MOVEFILE_REPLACE_EXISTING.
    if unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), 8) } == 0 {
        return Err(Error::last_os_error());
    }
    Ok(())
}

#[cfg(not(windows))]
fn move_without_replacing(source: &Path, destination: &Path) -> Result<()> {
    // Both locations are on the same volume, inside the installation.
    fs::hard_link(source, destination)?;
    fs::remove_file(source)
}

// Remember the bytes we published, including the transfer hint and marker,
// which have no entry in the payload manifest.
fn publish<'a>(
    root: &Path,
    new: &Path,
    name: &'a str,
    expected: Option<&str>,
) -> Result<(&'a str, String)> {
    let staged = new.join(name);
    let digest = match expected {
        Some(hash) => hash.to_owned(),
        None => file_digest(fs::File::open(&staged)?)?,
    };
    move_without_replacing(&staged, &root.join(name))?;
    Ok((name, digest))
}

// A different file could now occupy a path that Setup successfully wrote.
// Move it back to staging before checking the contents. Checking the digest
// and then deleting by name would still leave a window for a substitution.
fn withdraw(root: &Path, name: &str, expected: &str) -> Result<()> {
    let dest = root.join(name);
    if !check_program_file(&dest)? {
        // Already absent. The caller can still restore the previous copy.
        return Ok(());
    }
    let staged = root.join(TRANSACTION).join("new").join(name);
    move_without_replacing(&dest, &staged)?;
    if matches!(check_program_file(&staged), Ok(true)) && verify(&staged, expected).is_ok() {
        return Ok(());
    }
    // Preserve both this copy and any earlier one in old. If the name was
    // taken again, leave this copy in new for manual recovery.
    move_without_replacing(&staged, &dest)?;
    Err(Error::other("A published file changed during Setup."))
}

fn roll_back(root: &Path, placed: &[(&str, String)], moved: &[&str]) -> Result<()> {
    let old = root.join(TRANSACTION).join("old");
    let mut ok = true;
    for (name, digest) in placed.iter().rev() {
        ok &= withdraw(root, name, digest).is_ok();
    }
    for name in moved.iter().rev() {
        ok &= move_without_replacing(&old.join(name), &root.join(name)).is_ok();
    }
    if !ok {
        return Err(Error::other(
            "Recovery incomplete. Preserve .KinoChest-transaction and check its old and new folders before retrying.",
        ));
    }
    Ok(())
}

fn transact_with_source(
    root: &Path,
    src: &Path,
    action: Action,
    files: &[(&str, &str)],
    fail: usize,
    previous: Option<&Path>,
) -> Result<usize> {
    let inspect::Layout {
        had_data,
        had_resources,
        had_help,
        has_marker,
        fresh_install,
    } = inspect::layout(root, action)?;
    if action.provision_library() {
        fs::create_dir_all(root)?;
    }
    let data = root.join("data");
    let resources = root.join("resources");
    let help = root.join("Help");
    let work = root.join(TRANSACTION);
    let marker = root.join(MARK);
    for dir in [src.to_owned(), src.join("resources"), src.join("Help")] {
        if !check(&dir, true)? {
            return Err(Error::other(format!("Missing folder {}", dir.display())));
        }
    }
    for &(name, _) in files {
        if !check_program_file(&src.join(name))? {
            return Err(Error::other(format!("Missing {name}")));
        }
    }
    let locks = [
        hold_writer_lock(&root.join("kinochest.lock"))?,
        hold_writer_lock(&data.join("kinochest.lock"))?,
    ];
    if action == Action::Update {
        // Recheck the original library under the writer locks. No owner,
        // settings, access rules or first-launch hints are changed here.
        inspect::check_library(root)?;
    }
    fs::create_dir(&work).map_err(|_| {
        Error::other("Cannot create the transaction folder. Check write access and look for an interrupted installation.")
    })?;
    let mut created = Vec::new();
    let mut moved = Vec::new();
    let mut placed = Vec::new();
    let mut unchanged = 0;
    let result = (|| -> Result<()> {
        let new = work.join("new");
        let old = work.join("old");
        for dir in [&new, &old] {
            fs::create_dir_all(dir.join("resources"))?;
            fs::create_dir(dir.join("Help"))?;
        }
        if fresh_install && let Some(hint) = source_hint(previous, root) {
            fs::write(new.join(HINT), hint.as_bytes())?;
        }
        for &(name, h) in files {
            fs::copy(src.join(name), new.join(name))?;
            verify(&new.join(name), h)?;
        }
        fs::write(new.join(MARK), MARK_CONTENTS)?;
        // Each running Windows instance holds the marker without
        // FILE_SHARE_DELETE. Reserve it before replacing any executable.
        // Until it is published again, the transaction directory prevents
        // a new instance from treating Program Files as a portable copy.
        if has_marker {
            fs::rename(&marker, old.join(MARK)).map_err(marker_error)?;
            moved.push(MARK);
        }
        for (dir, existed) in [
            (&data, had_data || !action.provision_library()),
            (&resources, had_resources),
            (&help, had_help),
        ] {
            if !existed {
                fs::create_dir(dir)?;
                created.push(dir.clone());
            }
        }
        #[cfg(all(windows, not(test)))]
        if action.provision_library() {
            provision::prepare(root).map_err(|e| {
                Error::other(format!("Could not prepare the KinoChest library. {e}"))
            })?;
        }
        let include_hint = new.join(HINT).try_exists()?;
        let names = files
            .iter()
            .map(|f| f.0)
            .chain(include_hint.then_some(HINT));
        for (i, name) in names.enumerate() {
            let dest = root.join(name);
            if check_program_file(&dest)? {
                // Keep healthy program files in place. The source payload still
                // has to pass staging, even for a file we end up reusing.
                if matches!(action, Action::Update | Action::Repair)
                    && i < files.len()
                    && matches_hash(&dest, files[i].1)?
                {
                    if i == fail {
                        return Err(Error::other("Simulated interruption"));
                    }
                    unchanged += 1;
                    continue;
                }
                fs::rename(&dest, old.join(name))?;
                moved.push(name);
            }
            if i == fail {
                return Err(Error::other("Simulated interruption"));
            }
            placed.push(publish(
                root,
                &new,
                name,
                files.get(i).map(|entry| entry.1),
            )?);
        }
        if fail == files.len() + usize::from(include_hint) {
            return Err(Error::other("Simulated interruption before commit"));
        }
        #[cfg(test)]
        if fail == files.len() + 2 + usize::from(include_hint) {
            fs::write(&marker, b"late file")?;
        }
        #[cfg(test)]
        if fail == files.len() + 1 + usize::from(include_hint) {
            fs::write(new.join(MARK), b"damaged marker")?;
        }
        placed.push(publish(root, &new, MARK, None)?);
        // The transaction still guards application startup. Include
        // the final marker in the rollback boundary.
        #[cfg(test)]
        if fail == files.len() + 3 + usize::from(include_hint) {
            let topic = root.join("Help/topic.html");
            fs::remove_file(&topic)?;
            fs::write(&topic, b"new personal notes")?;
        }
        #[cfg(test)]
        if fail == files.len() + 4 + usize::from(include_hint) {
            fs::remove_file(root.join("kinochest.exe"))?;
        }
        #[cfg(test)]
        if fail == files.len() + 5 + usize::from(include_hint) {
            let last = if include_hint { HINT } else { UN };
            fs::write(root.join(last), b"replacement")?;
        }
        check_published(root, files)?;
        // The hint is written during Setup and has no manifest entry. Check
        // the exact bytes we published before discarding the transaction
        // backup. Leave any existing hint alone.
        for (name, digest) in &placed {
            if *name == HINT {
                verify_program_file(root, name, digest)?;
            }
        }
        Ok(())
    })();
    if result.is_err() {
        roll_back(root, &placed, &moved)?;
        // Only undo our own directory creations. A new personal file or a
        // pre-existing empty folder must survive a failed installation.
        for dir in created.into_iter().rev() {
            let _ = fs::remove_dir(dir);
        }
    }
    fs::remove_dir_all(work)?;
    drop(locks);
    result.map(|_| unchanged)
}

fn audit(root: &Path, files: &[(&str, &str)]) -> Result<()> {
    check_destination(root)?;
    check_published(root, files)
}

// Finish can stay open indefinitely. Recheck the installation and owner at
// the click, and accept no executable name or arguments from the caller.
#[cfg(any(windows, test))]
fn launch_target(root: &Path, files: &[(&str, &str)], desktop: &str) -> Result<std::path::PathBuf> {
    validate_owner_sid(desktop)?;
    audit(root, files)?;
    let owner = root.join("KinoChest.owner");
    if !check_program_file(&owner)?
        || fs::metadata(&owner)?.len() > 192
        || fs::read_to_string(&owner)? != desktop
    {
        return Err(Error::other(
            "Open KinoChest from the library owner's desktop.",
        ));
    }
    if !check_program_file(&root.join("settings.axn2"))?
        || !check(&root.join("data"), true)?
        || !files.iter().any(|&(file, _)| file == "kinochest.exe")
    {
        return Err(Error::other("Repair KinoChest before opening it."));
    }
    Ok(root.join("kinochest.exe"))
}

fn verify_program_file(root: &Path, name: &str, digest: &str) -> Result<()> {
    let path = root.join(name);
    if !check_program_file(&path)? {
        return Err(Error::other(format!("Missing {name}")));
    }
    verify(&path, digest)
}

fn check_published(root: &Path, files: &[(&str, &str)]) -> Result<()> {
    let marker = root.join(MARK);
    if !check_program_file(&marker)? || !valid_marker(&marker)? {
        return Err(Error::other("Missing or damaged KinoChest.install."));
    }
    for folder in ["resources", "Help"] {
        if !check(&root.join(folder), true)? {
            return Err(Error::other(format!("Missing {folder} folder.")));
        }
    }
    for &(file, h) in files {
        verify_program_file(root, file, h)?;
    }
    Ok(())
}
#[cfg(not(test))]
fn main() {
    let a: Vec<_> = env::args_os().collect();
    let src = env::current_exe().unwrap().with_file_name("payload");
    #[cfg(windows)]
    if a.len() == 3 && a[1] == "open" {
        if let Err(e) = provision::open_installed(Path::new(&a[2])) {
            reply::reply(&inspect::message(&e.to_string(), 200));
            std::process::exit(6);
        }
        return;
    }
    if (3..=4).contains(&a.len()) && a[1] == "preflight" {
        let mode = match a.get(3) {
            None => Action::Install,
            Some(mode) if mode == "update" => Action::Update,
            Some(mode) if mode == "repair" => Action::Repair,
            Some(_) => std::process::exit(2),
        };
        match inspect::preflight(Path::new(&a[2]), mode, &FILES) {
            Ok(message) => reply::reply(message),
            Err(err) => {
                reply::reply(&inspect::message(&err.to_string(), 200));
                std::process::exit(5);
            }
        }
        return;
    }
    if a.len() == 3 && a[1] == "audit" {
        let (clean, summary) = inspect::summary(Path::new(&a[2]), &FILES)
            .unwrap_or_else(|err| (false, inspect::message(&err.to_string(), 900)));
        reply::reply(&summary);
        if !clean {
            std::process::exit(4);
        }
        return;
    }
    if a.len() == 3 && a[1] == "verify" {
        if let Err(e) = audit(Path::new(&a[2]), &FILES) {
            reply::reply(&e.to_string());
            std::process::exit(4)
        }
        return;
    }
    if !(3..=4).contains(&a.len()) {
        std::process::exit(2)
    }
    let action = match a[1].to_str() {
        Some("install") => Action::Install,
        Some("update") => Action::Update,
        Some("repair") => Action::Repair,
        _ => std::process::exit(2),
    };
    match transact_with_source(
        Path::new(&a[2]),
        &src,
        action,
        &FILES,
        usize::MAX,
        a.get(3).map(Path::new),
    ) {
        Ok(unchanged) => {
            let mut done = format!(
                "SHA-256 verified {} files. {} written, {unchanged} unchanged.",
                FILES.len(),
                FILES.len() - unchanged
            );
            if action == Action::Update && inspect::needs_repair(Path::new(&a[2])) {
                done = format!("{done} {}", inspect::REPAIR_GUIDANCE);
            }
            reply::reply(&done);
        }
        Err(e) => {
            reply::reply(&e.to_string());
            std::process::exit(3)
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    // Files outside the manifest are never program-owned, even when their
    // contents happen to match a packaged file.
    const PERSONAL_REFERENCE: &str = "resources/personal.axn2";
    const USER_REGIONS: &str = "data/region-codes.axn2";
    const USER_LICENSE: &str = "data/LICENSE-UNICODE.txt";
    const LICENSE: &str = "resources/LICENSE-UNICODE.txt";
    const PERSONAL_INDEX: &str = "Help/personal.html";
    /// A library document inside the installed catalogue.
    const LIBRARY_DOCUMENT: &str = "data/catalogue/videos-0123456789abcdef.axn2";

    #[test]
    fn a_damaged_list_of_files_is_never_used_in_part() {
        let good =
            format!("{ABC}  Help/a.html\n{ABC}  Uninstall KinoChest.exe\n{ABC}  kinochest.exe\n");
        assert_eq!(
            parse_manifest(&good),
            Some(vec![
                ("Help/a.html", ABC),
                (UN, ABC),
                ("kinochest.exe", ABC)
            ])
        );
        // A checkout on Windows can give a text file other line endings.
        assert_eq!(
            parse_manifest(&good.replace('\n', "\r\n")),
            parse_manifest(&good)
        );
        for (from, to) in [
            ("  kinochest.exe", " kinochest.exe"),
            ("  kinochest.exe", "  other.exe"),
            ("  Uninstall KinoChest.exe", "  uninstall.exe"),
            ("Help/a.html", ""),
            ("Help/a.html", "Help//a.html"),
            ("Help/a.html", "../a.html"),
            ("Help/a.html", "Help/../a.html"),
            ("Help/a.html", "/a.html"),
            ("Help/a.html", "C:/a.html"),
            ("Help/a.html", "Help\\a.html"),
            (ABC, &ABC[1..]),
            (ABC, &ABC.to_uppercase()),
        ] {
            assert!(good.contains(from), "{from}");
            assert_eq!(
                parse_manifest(&good.replacen(from, to, 1)),
                None,
                "{from} -> {to}"
            );
        }
        assert_eq!(parse_manifest(""), None);
    }

    #[test]
    fn validates_owner_records() {
        assert!(validate_owner_sid("S-1-5-21-11-22-33-1001").is_ok());
        assert!(validate_owner_sid("S-1-12-1-11-22-33-44").is_ok());
        for sid in [
            "S-1-5-18",
            "S-1-5-21-",
            "S-1-5-21-22)",
            "S-1-5-21-1-2-3",
            "S-1-5-21-1-2-3-4294967296",
            "S-1-5-32-544",
            "",
        ] {
            assert!(validate_owner_sid(sid).is_err());
        }
    }

    #[test]
    fn verify_sha256_empty_and_multi_buffer_files() {
        let dir = env::temp_dir().join(format!("kc-sha256-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let path = dir.join("payload");
        fs::write(&path, b"").unwrap();
        verify(
            &path,
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
        )
        .unwrap();
        let expected = "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0";
        let mut payload = vec![b'a'; 1_000_000];
        fs::write(&path, &payload).unwrap();
        verify(&path, expected).unwrap();
        *payload.last_mut().unwrap() = b'b';
        fs::write(&path, &payload).unwrap();
        assert!(verify(&path, expected).is_err());
        fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn only_a_distinct_local_kinochest_copy_is_a_transfer_hint() {
        let root = env::temp_dir().join(format!("kc-old-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let old = root.join("kinochest.exe");
        let program = root.join("Program Files/KinoChest");
        assert_eq!(source_hint(Some(&old), &program), None);
        fs::write(&old, b"old").unwrap();
        assert_eq!(source_hint(Some(&old), &program), root.to_str());
        assert_eq!(source_hint(Some(&old), &root), None);
        fs::remove_dir_all(root).unwrap();
    }
    const ABC: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
    const PAYLOAD: [(&str, &str); 7] = [
        ("kinochest.exe", ABC),
        ("resources/reference", ABC),
        ("KCW_Help.html", ABC),
        ("Help/topic.html", ABC),
        ("Help/layout.css", ABC),
        ("Help/detail-2.png", ABC),
        (UN, ABC),
    ];

    fn fixture(kind: &str) -> (std::path::PathBuf, std::path::PathBuf, std::path::PathBuf) {
        let base = env::temp_dir().join(format!("kc-{}-{kind}", std::process::id()));
        fs::create_dir(&base).unwrap();
        let r = base.join("KinoChest ü");
        let s = base.join("src");
        fs::create_dir_all(s.join("resources")).unwrap();
        fs::create_dir(s.join("Help")).unwrap();
        for (n, _) in PAYLOAD {
            fs::write(s.join(n), "abc").unwrap();
        }
        (base, r, s)
    }

    /// A library without its program, as someone can restore it from a backup.
    fn leave_only_the_library(root: &Path, files: &[(&str, &str)]) {
        for name in files.iter().map(|file| file.0).chain([MARK]) {
            fs::remove_file(root.join(name)).unwrap();
        }
        for folder in ["resources", "Help"] {
            fs::remove_dir(root.join(folder)).unwrap();
        }
    }

    #[test]
    fn a_late_publication_collision_preserves_the_new_file_and_previous_installation() {
        let (base, root, src) = fixture("publish-collision");
        transact(&root, &src, Action::Install, &PAYLOAD, usize::MAX).unwrap();
        let program = root.join("kinochest.exe");
        fs::write(&program, b"previous executable").unwrap();
        fs::write(root.join("settings.axn2"), b"my preferences").unwrap();
        let err = transact(&root, &src, Action::Update, &PAYLOAD, PAYLOAD.len() + 2).unwrap_err();
        assert!(err.to_string().contains("Recovery incomplete"));
        assert_eq!(fs::read(root.join(MARK)).unwrap(), b"late file");
        assert_eq!(
            fs::read(root.join(TRANSACTION).join("old").join(MARK)).unwrap(),
            MARK_CONTENTS
        );
        assert_eq!(fs::read(program).unwrap(), b"previous executable");
        assert_eq!(
            fs::read(root.join("settings.axn2")).unwrap(),
            b"my preferences"
        );
        assert!(check_destination(&root).is_err());
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn rollback_preserves_a_replaced_publication_and_restores_the_other_files() {
        let (base, root, src) = fixture("changed-after-publication");
        transact(&root, &src, Action::Install, &PAYLOAD, usize::MAX).unwrap();
        let topic = root.join("Help/topic.html");
        fs::write(&topic, b"previous help").unwrap();
        fs::write(root.join("kinochest.exe"), b"existing program").unwrap();
        fs::write(root.join(UN), b"existing uninstaller").unwrap();
        fs::write(root.join("data/keys.axn2"), b"saved keys").unwrap();
        let error = transact(&root, &src, Action::Update, &PAYLOAD, PAYLOAD.len() + 3).unwrap_err();
        assert!(error.to_string().contains("Recovery incomplete"));
        assert_eq!(fs::read(topic).unwrap(), b"new personal notes");
        assert_eq!(
            fs::read(root.join(TRANSACTION).join("old/Help/topic.html")).unwrap(),
            b"previous help"
        );
        assert_eq!(
            fs::read(root.join("kinochest.exe")).unwrap(),
            b"existing program"
        );
        assert_eq!(fs::read(root.join(UN)).unwrap(), b"existing uninstaller");
        assert_eq!(
            fs::read(root.join("data/keys.axn2")).unwrap(),
            b"saved keys"
        );
        assert!(valid_marker(&root.join(MARK)).unwrap());
        assert!(check_destination(&root).is_err());
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn a_changed_uninstaller_blocks_commit_and_keeps_both_copies() {
        let (base, root, src) = fixture("changed-uninstaller");
        transact(&root, &src, Action::Install, &PAYLOAD, usize::MAX).unwrap();
        fs::write(root.join(UN), b"existing uninstaller").unwrap();
        fs::write(root.join("kinochest.exe"), b"existing program").unwrap();
        fs::write(root.join(HINT), b"original source").unwrap();
        fs::write(root.join("data/keys.axn2"), b"my keys").unwrap();
        let error = transact(&root, &src, Action::Update, &PAYLOAD, PAYLOAD.len() + 5).unwrap_err();
        assert!(error.to_string().contains("Recovery incomplete"));
        assert_eq!(fs::read(root.join(UN)).unwrap(), b"replacement");
        assert_eq!(
            fs::read(root.join(TRANSACTION).join("old").join(UN)).unwrap(),
            b"existing uninstaller"
        );
        assert_eq!(
            fs::read(root.join("kinochest.exe")).unwrap(),
            b"existing program"
        );
        assert_eq!(fs::read(root.join(HINT)).unwrap(), b"original source");
        assert_eq!(fs::read(root.join("data/keys.axn2")).unwrap(), b"my keys");
        assert!(valid_marker(&root.join(MARK)).unwrap());
        assert!(check_destination(&root).is_err());
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn a_changed_new_transfer_hint_blocks_commit_and_preserves_the_replacement() {
        let (base, root, src) = fixture("changed-transfer-hint");
        let previous = src.join("kinochest.exe");
        let error = transact_with_source(
            &root,
            &src,
            Action::Install,
            &PAYLOAD,
            PAYLOAD.len() + 6,
            Some(&previous),
        )
        .unwrap_err();
        assert!(error.to_string().contains("Recovery incomplete"));
        assert_eq!(fs::read(root.join(HINT)).unwrap(), b"replacement");
        assert_eq!(fs::read(previous).unwrap(), b"abc");
        for name in ["kinochest.exe", UN, MARK] {
            assert!(!root.join(name).exists());
        }
        assert!(check_destination(&root).is_err());
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn rollback_checks_generated_files_even_without_a_manifest_entry() {
        let (base, root, _) = fixture("edited-setup-files");
        let work = root.join(TRANSACTION);
        let new = work.join("new");
        let old = work.join("old");
        fs::create_dir_all(&new).unwrap();
        fs::create_dir(&old).unwrap();
        let moved = [MARK, HINT];
        let mut placed = Vec::new();
        for name in moved {
            fs::write(old.join(name), b"original").unwrap();
            fs::write(new.join(name), b"supplied").unwrap();
            placed.push(publish(&root, &new, name, None).unwrap());
            fs::write(root.join(name), b"modified").unwrap();
        }
        let err = roll_back(&root, &placed, &moved).unwrap_err();
        assert!(err.to_string().contains("Recovery incomplete"));
        for name in moved {
            assert_eq!(fs::read(root.join(name)).unwrap(), b"modified");
            assert_eq!(fs::read(old.join(name)).unwrap(), b"original");
        }
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn a_missing_publication_can_be_rolled_back_and_repaired_again() {
        let (base, root, src) = fixture("gone-after-publication");
        transact(&root, &src, Action::Install, &PAYLOAD, usize::MAX).unwrap();
        fs::write(root.join("kinochest.exe"), b"existing program").unwrap();
        let error = transact(&root, &src, Action::Repair, &PAYLOAD, PAYLOAD.len() + 4).unwrap_err();
        assert!(error.to_string().contains("Missing kinochest.exe"));
        assert_eq!(
            fs::read(root.join("kinochest.exe")).unwrap(),
            b"existing program"
        );
        assert!(valid_marker(&root.join(MARK)).unwrap());
        assert!(!root.join(TRANSACTION).exists());
        transact(&root, &src, Action::Repair, &PAYLOAD, usize::MAX).unwrap();
        audit(&root, &PAYLOAD).unwrap();
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn rollback_keeps_both_copies_after_a_collision_and_restores_other_files() {
        let (base, root, _) = fixture("rollback-collision");
        let old = root.join(TRANSACTION).join("old");
        for dir in ["data", "Help", "resources"] {
            fs::create_dir_all(root.join(dir)).unwrap();
            fs::create_dir_all(old.join(dir)).unwrap();
        }
        let occupied = [
            USER_LICENSE,
            USER_REGIONS,
            PERSONAL_REFERENCE,
            PERSONAL_INDEX,
            HINT,
        ];
        for name in occupied {
            fs::write(old.join(name), b"original").unwrap();
            fs::write(root.join(name), b"new personal copy").unwrap();
        }
        // Setup published a new executable and moved the old files aside.
        // Restoring the rest of the application must continue on a collision.
        fs::write(old.join(MARK), MARK_CONTENTS).unwrap();
        fs::write(old.join("kinochest.exe"), b"previous").unwrap();
        fs::create_dir(root.join(TRANSACTION).join("new")).unwrap();
        fs::write(root.join("kinochest.exe"), b"abc").unwrap();
        let mut moved = vec![MARK, "kinochest.exe"];
        moved.extend(occupied);
        let err = roll_back(&root, &[("kinochest.exe", ABC.into())], &moved).unwrap_err();
        assert!(err.to_string().contains("Recovery incomplete"));
        assert!(valid_marker(&root.join(MARK)).unwrap());
        assert_eq!(fs::read(root.join("kinochest.exe")).unwrap(), b"previous");
        for name in occupied {
            assert_eq!(fs::read(old.join(name)).unwrap(), b"original");
            assert_eq!(fs::read(root.join(name)).unwrap(), b"new personal copy");
        }
        assert!(check_destination(&root).is_err());
        fs::remove_dir_all(base).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn a_viewer_reading_a_personal_page_does_not_block_maintenance() {
        use std::os::windows::fs::OpenOptionsExt;
        let (base, root, src) = fixture("personal-index-in-use");
        transact(&root, &src, Action::Install, &PAYLOAD, usize::MAX).unwrap();
        let index = root.join(PERSONAL_INDEX);
        fs::write(&index, b"abc").unwrap();
        let viewer = fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(&index)
            .unwrap();
        let apply = |action| {
            inspect::preflight(&root, action, &PAYLOAD).unwrap();
            transact(&root, &src, action, &PAYLOAD, usize::MAX).unwrap();
            audit(&root, &PAYLOAD).unwrap();
            assert!(!root.join(TRANSACTION).exists());
        };
        for action in [Action::Update, Action::Repair] {
            apply(action);
            assert_eq!(fs::read(&index).unwrap(), b"abc");
        }
        drop(viewer);
        apply(Action::Repair);
        assert_eq!(fs::read(&index).unwrap(), b"abc");
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn personal_help_page_survives_rollback_and_maintenance_even_if_its_contents_match() {
        for (label, action) in [
            ("personal-index-update", Action::Update),
            ("personal-index-repair", Action::Repair),
        ] {
            let (base, root, src) = fixture(label);
            transact(&root, &src, Action::Install, &PAYLOAD, usize::MAX).unwrap();
            let index = root.join(PERSONAL_INDEX);
            let note = root.join("Help/notes.txt");
            fs::write(&note, b"keep").unwrap();
            fs::write(&index, b"abc").unwrap();
            let run = |fail| transact(&root, &src, action, &PAYLOAD, fail);
            assert!(run(1).is_err());
            assert_eq!(fs::read(&index).unwrap(), b"abc");
            assert!(valid_marker(&root.join(MARK)).unwrap());
            run(usize::MAX).unwrap();
            assert_eq!(fs::read(&index).unwrap(), b"abc");
            assert_eq!(fs::read(&note).unwrap(), b"keep");
            fs::remove_dir_all(base).unwrap();
        }
    }

    #[test]
    fn modified_help_index_survives_updates_and_repairs() {
        let (base, root, src) = fixture("personal-help-index");
        transact(&root, &src, Action::Install, &PAYLOAD, usize::MAX).unwrap();
        let index = root.join(PERSONAL_INDEX);
        fs::write(&index, b"custom index").unwrap();
        for action in [Action::Update, Action::Repair] {
            transact(&root, &src, action, &PAYLOAD, usize::MAX).unwrap();
            assert_eq!(fs::read(&index).unwrap(), b"custom index");
        }
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn an_unrelated_directory_or_link_in_help_does_not_block_maintenance() {
        for (kind, directory) in [("index-directory", true), ("index-linked", false)] {
            let (base, root, src) = fixture(kind);
            transact(&root, &src, Action::Install, &PAYLOAD, usize::MAX).unwrap();
            let index = root.join(PERSONAL_INDEX);
            let personal = if directory {
                fs::create_dir(&index).unwrap();
                index.join("notes.txt")
            } else {
                base.join("notes.txt")
            };
            fs::write(&personal, b"abc").unwrap();
            if !directory {
                fs::hard_link(&personal, &index).unwrap();
            }
            for action in [Action::Update, Action::Repair] {
                inspect::preflight(&root, action, &PAYLOAD).unwrap();
                // Even matching contents do not prove ownership of a linked file.
                transact(&root, &src, action, &PAYLOAD, usize::MAX).unwrap();
                assert_eq!(fs::read(&personal).unwrap(), b"abc");
                if !directory {
                    assert_eq!(fs::read(&index).unwrap(), b"abc");
                }
                assert!(!root.join(TRANSACTION).exists());
            }
            fs::remove_dir_all(base).unwrap();
        }
    }

    #[test]
    fn lock_guidance_distinguishes_permissions_from_an_active_writer() {
        let denied = || Error::from(io::ErrorKind::PermissionDenied);
        let lock = library_lock_error(fs::TryLockError::Error(denied())).to_string();
        let open = library_access_error(denied()).to_string();
        let marker = marker_error(denied()).to_string();
        assert!(marker.contains(MARK));
        assert!(lock.contains("library"));
        assert!(open.contains("library lock file"));
        assert!(!open.contains("Close KinoChest"));
        assert!(!marker.contains("Close KinoChest"));
        assert!(!lock.contains("Close KinoChest"));
        assert!(
            library_lock_error(fs::TryLockError::WouldBlock)
                .to_string()
                .contains("Close KinoChest")
        );
    }

    #[cfg(windows)]
    #[test]
    fn exclusive_handles_block_setup_before_try_lock_and_preserve_the_journal() {
        use std::os::windows::fs::OpenOptionsExt;
        let (base, root, src) = fixture("exclusive-journal");
        transact(&root, &src, Action::Install, &PAYLOAD, usize::MAX).unwrap();
        for name in [MARK, "kinochest.lock", "data/kinochest.lock"] {
            let path = root.join(name);
            if name != MARK {
                fs::write(&path, b"pending journal").unwrap();
            }
            let before = fs::read(&path).unwrap();
            let handle = fs::OpenOptions::new()
                .read(true)
                .share_mode(0)
                .open(&path)
                .unwrap();
            for action in [Action::Update, Action::Repair] {
                let probe = inspect::preflight(&root, action, &PAYLOAD).unwrap_err();
                let apply = transact(&root, &src, action, &PAYLOAD, usize::MAX).unwrap_err();
                for error in [probe, apply] {
                    assert!(error.to_string().contains("Close KinoChest"), "{error}");
                }
                assert!(!root.join(TRANSACTION).exists());
            }
            drop(handle);
            assert_eq!(fs::read(&path).unwrap(), before);
            inspect::preflight(&root, Action::Update, &PAYLOAD).unwrap();
        }
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn upgrade_and_repair_replace_the_region_table_without_touching_other_files() {
        let (base, root, src) = fixture("regions");
        let table = "resources/region-codes.axn2";
        let mut files = PAYLOAD;
        files[1] = (table, ABC);
        files[5] = (LICENSE, ABC);
        fs::write(src.join(LICENSE), b"abc").unwrap();
        fs::write(src.join(table), b"abc").unwrap();
        transact(&root, &src, Action::Install, &files, usize::MAX).unwrap();
        fs::write(root.join(PERSONAL_REFERENCE), b"abc").unwrap();
        let personal = root.join(USER_REGIONS);
        fs::write(&personal, b"custom").unwrap();
        let duplicate = root.join(USER_LICENSE);
        fs::write(&duplicate, b"abc").unwrap();
        fs::write(root.join(table), b"changed").unwrap();
        assert!(transact(&root, &src, Action::Update, &files, 1).is_err());
        assert_eq!(fs::read(&duplicate).unwrap(), b"abc");
        transact(&root, &src, Action::Update, &files, usize::MAX).unwrap();
        audit(&root, &files).unwrap();
        assert_eq!(fs::read(&duplicate).unwrap(), b"abc");
        fs::write(&duplicate, b"custom").unwrap();
        fs::write(root.join(table), b"damaged").unwrap();
        assert!(audit(&root, &files).is_err());
        transact(&root, &src, Action::Repair, &files, usize::MAX).unwrap();
        audit(&root, &files).unwrap();
        assert_eq!(fs::read(root.join(PERSONAL_REFERENCE)).unwrap(), b"abc");
        assert_eq!(fs::read(personal).unwrap(), b"custom");
        assert_eq!(fs::read(duplicate).unwrap(), b"custom");
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn unrelated_resource_files_survive_rollback_update_and_repair() {
        let (base, root, src) = fixture("unrelated-region-files");
        let mut files = PAYLOAD;
        files[1] = ("resources/region-codes.axn2", ABC);
        files[5] = (LICENSE, ABC);
        for name in [files[1].0, LICENSE] {
            fs::write(src.join(name), b"abc").unwrap();
        }
        transact(&root, &src, Action::Install, &files, usize::MAX).unwrap();
        fs::write(root.join("KinoChest.owner"), "S-1-5-21-11-22-33-1001").unwrap();
        fs::write(root.join("settings.axn2"), b"settings").unwrap();
        for name in [PERSONAL_REFERENCE, USER_REGIONS] {
            fs::create_dir(root.join(name)).unwrap();
            fs::write(root.join(name).join("notes.txt"), b"personal").unwrap();
        }
        // Matching the shipped licence digest alone cannot establish ownership.
        let personal = base.join("personal.txt");
        fs::write(&personal, b"abc").unwrap();
        fs::hard_link(&personal, root.join(USER_LICENSE)).unwrap();
        let check_personal_files = || {
            for name in [PERSONAL_REFERENCE, USER_REGIONS] {
                assert_eq!(
                    fs::read(root.join(name).join("notes.txt")).unwrap(),
                    b"personal"
                );
            }
            assert_eq!(fs::read(&personal).unwrap(), b"abc");
            assert_eq!(fs::read(root.join(USER_LICENSE)).unwrap(), b"abc");
            assert_eq!(fs::read(root.join("settings.axn2")).unwrap(), b"settings");
            assert!(!root.join(TRANSACTION).exists());
        };
        for action in [Action::Update, Action::Repair] {
            fs::write(root.join("kinochest.exe"), b"old").unwrap();
            inspect::preflight(&root, action, &files).unwrap();
            let err = transact(&root, &src, action, &files, 1).unwrap_err();
            assert_eq!(err.to_string(), "Simulated interruption");
            assert_eq!(fs::read(root.join("kinochest.exe")).unwrap(), b"old");
            assert!(valid_marker(&root.join(MARK)).unwrap());
            check_personal_files();
            transact(&root, &src, action, &files, usize::MAX).unwrap();
            audit(&root, &files).unwrap();
            check_personal_files();
        }
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn personal_library_files_survive_marker_loss_and_rollback() {
        let (base, root, src) = fixture("retained-region-copies");
        let mut files = PAYLOAD;
        files[1] = ("resources/region-codes.axn2", ABC);
        files[5] = (LICENSE, ABC);
        for name in [files[1].0, LICENSE] {
            fs::write(src.join(name), b"abc").unwrap();
        }
        transact(&root, &src, Action::Install, &files, usize::MAX).unwrap();
        fs::write(root.join("KinoChest.owner"), "S-1-5-21-11-22-33-1001").unwrap();
        fs::write(root.join("settings.axn2"), b"settings").unwrap();
        fs::write(root.join("data/media_catalog.axn2"), b"catalogue").unwrap();
        fs::create_dir(root.join("data/catalogue")).unwrap();
        fs::write(root.join(LIBRARY_DOCUMENT), b"library").unwrap();
        fs::write(root.join(USER_REGIONS), b"custom").unwrap();
        for (op, marker) in [
            (Action::Install, None),
            (Action::Repair, None),
            (Action::Repair, Some("damaged")),
        ] {
            fs::write(root.join(USER_LICENSE), b"abc").unwrap();
            if op == Action::Install {
                leave_only_the_library(&root, &files);
            } else if let Some(text) = marker {
                fs::write(root.join(MARK), text).unwrap();
            } else {
                fs::remove_file(root.join(MARK)).unwrap();
            }
            assert!(transact(&root, &src, op, &files, 1).is_err());
            assert_eq!(fs::read(root.join(USER_LICENSE)).unwrap(), b"abc");
            assert_eq!(fs::read_to_string(root.join(MARK)).ok().as_deref(), marker);
            transact(&root, &src, op, &files, usize::MAX).unwrap();
            assert_eq!(fs::read(root.join(USER_LICENSE)).unwrap(), b"abc");
            assert_eq!(fs::read(root.join(LICENSE)).unwrap(), b"abc");
            assert_eq!(fs::read(root.join(USER_REGIONS)).unwrap(), b"custom");
            assert_eq!(fs::read(root.join("settings.axn2")).unwrap(), b"settings");
            assert_eq!(
                fs::read(root.join("data/media_catalog.axn2")).unwrap(),
                b"catalogue"
            );
            assert_eq!(fs::read(root.join(LIBRARY_DOCUMENT)).unwrap(), b"library");
            audit(&root, &files).unwrap();
        }
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn recognising_a_library_without_a_marker_requires_a_valid_owner_and_data() {
        let (base, root, _) = fixture("retained-evidence");
        fs::create_dir_all(root.join("data")).unwrap();
        let owner = root.join("KinoChest.owner");
        let keys = root.join("data/keys.axn2");
        let settings = root.join("settings.axn2");
        fs::write(&keys, "keys").unwrap();
        assert!(!retained_library(&root).unwrap());
        fs::write(&owner, "invalid").unwrap();
        assert!(retained_library(&root).is_err());
        fs::write(&owner, "S-1-5-21-11-22-33-1001").unwrap();
        assert!(retained_library(&root).unwrap());
        fs::remove_file(&keys).unwrap();
        assert!(!retained_library(&root).unwrap());
        fs::write(&settings, "preferences").unwrap();
        assert!(retained_library(&root).unwrap());
        fs::remove_file(&settings).unwrap();
        assert!(!retained_library(&root).unwrap());
        // The catalogue folder is a library of its own, even before its first document.
        fs::create_dir(root.join("data/catalogue")).unwrap();
        assert!(retained_library(&root).unwrap());
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn finish_only_opens_a_verified_program_for_the_desktop_owner() {
        let (base, root, src) = fixture("finish");
        let user = "S-1-5-21-11-22-33-1001";
        let open = || launch_target(&root, &PAYLOAD, user);
        assert!(open().is_err());
        transact(&root, &src, Action::Install, &PAYLOAD, usize::MAX).unwrap();
        fs::write(root.join("KinoChest.owner"), user).unwrap();
        assert!(open().is_err());
        fs::write(root.join("settings.axn2"), "preferences").unwrap();
        assert_eq!(open().unwrap(), root.join("kinochest.exe"));
        assert!(launch_target(&root, &PAYLOAD, "S-1-5-21-11-22-33-1002").is_err());
        assert!(launch_target(&root, &PAYLOAD[1..], user).is_err());
        fs::create_dir(root.join(TRANSACTION)).unwrap();
        assert!(open().is_err());
        fs::remove_dir(root.join(TRANSACTION)).unwrap();
        fs::write(root.join("kinochest.exe"), "damaged").unwrap();
        assert!(open().is_err());
        transact(&root, &src, Action::Repair, &PAYLOAD, usize::MAX).unwrap();
        assert_eq!(open().unwrap(), root.join("kinochest.exe"));
        fs::write(root.join(UN), "different").unwrap();
        assert!(open().is_err());
        fs::write(root.join(UN), "abc").unwrap();
        assert!(open().is_ok());
        fs::remove_file(root.join(MARK)).unwrap();
        assert!(open().is_err());
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn update_requires_a_program_or_its_installation_record() {
        let (base, root, src) = fixture("update-detection");
        let probe = || inspect::preflight(&root, Action::Update, &PAYLOAD);
        let update = || transact(&root, &src, Action::Update, &PAYLOAD, usize::MAX);
        assert!(probe().is_err() && update().is_err());
        assert!(!root.exists());

        // A library without its program cannot by itself turn an update
        // into a new install or let Setup adopt it.
        fs::create_dir_all(root.join("data/catalogue")).unwrap();
        fs::write(root.join("settings.axn2"), "old preferences").unwrap();
        fs::write(root.join("data/media_catalog.axn2"), "saved library").unwrap();
        fs::write(root.join(LIBRARY_DOCUMENT), "saved catalogue").unwrap();
        for empty_exe in [false, true] {
            if empty_exe {
                fs::write(root.join("kinochest.exe"), []).unwrap();
            }
            assert!(probe().is_err() && update().is_err());
            assert!(!root.join(TRANSACTION).exists() && !root.join(MARK).exists());
            assert!(!root.join("Help").exists());
        }
        assert_eq!(
            fs::read(root.join("settings.axn2")).unwrap(),
            b"old preferences"
        );
        assert_eq!(
            fs::read(root.join("data/media_catalog.axn2")).unwrap(),
            b"saved library"
        );
        assert_eq!(
            fs::read(root.join(LIBRARY_DOCUMENT)).unwrap(),
            b"saved catalogue"
        );
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn update_requires_a_program_or_an_installation_marker() {
        let (base, parent, src) = fixture("update-prior");
        for existing in [MARK, "kinochest.exe"] {
            let root = parent.join(existing);
            fs::create_dir_all(&root).unwrap();
            if existing == MARK {
                fs::write(root.join(MARK), MARK_CONTENTS).unwrap();
            } else {
                fs::write(root.join(existing), "installed program").unwrap();
            }
            let ready = inspect::preflight(&root, Action::Update, &PAYLOAD).unwrap();
            assert!(ready.starts_with("Ready") && ready.contains("Repair"));
            let unchanged = transact_with_source(
                &root,
                &src,
                Action::Update,
                &PAYLOAD,
                usize::MAX,
                Some(&src.join("kinochest.exe")),
            )
            .unwrap();
            assert_eq!(unchanged, 0); // no original payload files could be reused
            audit(&root, &PAYLOAD).unwrap();
            for name in [
                "settings.axn2",
                "data",
                HINT,
                "KinoChest.owner",
                TRANSACTION,
            ] {
                assert!(!root.join(name).exists());
            }
        }
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn update_rechecks_keys_owner_and_settings_immediately_before_commit() {
        let (base, root, src) = fixture("update-guard");
        transact(&root, &src, Action::Install, &PAYLOAD, usize::MAX).unwrap();
        let exe = root.join("kinochest.exe");
        let probe = || inspect::preflight(&root, Action::Update, &PAYLOAD);
        let update = || transact(&root, &src, Action::Update, &PAYLOAD, usize::MAX);
        fs::write(&exe, "old").unwrap();
        fs::write(root.join("settings.axn2"), "saved").unwrap();
        assert!(probe().is_ok());
        let owner = root.join("KinoChest.owner");
        fs::write(&owner, "invalid").unwrap();
        assert!(update().is_err() && probe().is_err());
        fs::remove_file(owner).unwrap();
        let keys = root.join("data/keys.axn2");
        fs::create_dir(&keys).unwrap();
        assert!(update().is_err() && probe().is_err());
        fs::remove_dir(&keys).unwrap();
        fs::write(&keys, "keys").unwrap();
        assert!(probe().is_ok());
        let duplicate = base.join("linked");
        fs::hard_link(root.join("settings.axn2"), &duplicate).unwrap();
        assert!(update().is_err() && probe().is_err());
        assert_eq!(fs::read(&exe).unwrap(), b"old");
        assert_eq!(fs::read(&duplicate).unwrap(), b"saved");
        assert!(!root.join(TRANSACTION).exists());
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn update_keeps_personal_files_and_the_original_hint_through_rollback_and_retry() {
        let (base, root, src) = fixture("update-rollback");
        transact(&root, &src, Action::Install, &PAYLOAD, usize::MAX).unwrap();
        let expected = [
            ("KinoChest.owner", "S-1-5-21-11-22-33-1001"),
            (HINT, "original source"),
            ("settings.axn2", "my preferences"),
            ("data/keys.axn2", "my keys"),
            ("data/catalogue/series-0123456789abcdef.axn2", "my shows"),
            ("data/media_catalog.axn2", "my catalogue"),
            ("data/kinochest.lock", "pending journal"),
            ("data/posters/cover.png", "my poster"),
            (LIBRARY_DOCUMENT, "my library"),
            ("data/settings.axn2.pending", "pending settings"),
            ("Help/notes.txt", "my notes"),
        ];
        fs::create_dir(root.join("data/posters")).unwrap();
        fs::create_dir(root.join("data/catalogue")).unwrap();
        let saved = expected.map(|(name, value)| {
            let path = root.join(name);
            fs::write(&path, value).unwrap();
            let info = path.metadata().unwrap();
            (path, value, info)
        });
        let check = || {
            for (path, original, info) in &saved {
                let current = path.metadata().unwrap();
                assert_eq!(fs::read(path).unwrap(), original.as_bytes());
                assert_eq!(current.modified().unwrap(), info.modified().unwrap());
                assert_eq!(current.permissions(), info.permissions());
                #[cfg(unix)]
                {
                    use std::os::unix::fs::MetadataExt;
                    assert_eq!(current.ino(), info.ino());
                }
            }
            assert!(!root.join(TRANSACTION).exists());
        };
        let update = |fail| {
            transact_with_source(
                &root,
                &src,
                Action::Update,
                &PAYLOAD,
                fail,
                Some(&src.join("kinochest.exe")),
            )
        };
        let exe = root.join("kinochest.exe");
        fs::write(&exe, "previous").unwrap();
        fs::write(root.join(UN), "old uninstaller").unwrap();
        fs::remove_file(root.join("Help/topic.html")).unwrap();
        assert!(
            !inspect::preflight(&root, Action::Update, &PAYLOAD)
                .unwrap()
                .contains("Repair")
        );
        for fail in 0..=PAYLOAD.len() + 1 {
            assert!(update(fail).is_err());
            check();
            assert_eq!(fs::read(&exe).unwrap(), b"previous");
            assert_eq!(fs::read(root.join(UN)).unwrap(), b"old uninstaller");
            assert!(valid_marker(&root.join(MARK)).unwrap());
            assert!(!root.join("Help/topic.html").exists());
        }
        assert_eq!(update(usize::MAX).unwrap(), PAYLOAD.len() - 3);
        check();
        assert_eq!(update(usize::MAX).unwrap(), PAYLOAD.len());
        check();
        audit(&root, &PAYLOAD).unwrap();
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn preflight_never_creates_a_destination_and_retests_registered_repairs() {
        let (base, root, src) = fixture("preflight");
        let probe = |action| inspect::preflight(&root, action, &PAYLOAD);
        assert!(probe(Action::Install).unwrap().starts_with("Ready"));
        assert!(!root.exists());
        transact(&root, &src, Action::Install, &PAYLOAD, usize::MAX).unwrap();
        fs::write(root.join(MARK), b"invalid").unwrap();
        assert!(probe(Action::Install).is_err());
        assert!(probe(Action::Repair).is_ok());
        assert_eq!(fs::read(root.join(MARK)).unwrap(), b"invalid");
        fs::create_dir(root.join(TRANSACTION)).unwrap();
        assert!(
            probe(Action::Repair)
                .unwrap_err()
                .to_string()
                .contains("interrupted")
        );
        assert!(inspect::summary(&root, &PAYLOAD).is_err());
        assert!(root.join(TRANSACTION).exists());
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn a_probe_names_active_locks_and_leaves_second_copies_alone() {
        let (base, root, src) = fixture("probe-locks");
        let probe = || inspect::preflight(&root, Action::Repair, &PAYLOAD);
        transact(&root, &src, Action::Install, &PAYLOAD, usize::MAX).unwrap();
        let owner = root.join("KinoChest.owner");
        let copies = [
            ("keys.axn2", "beside"),
            ("data/keys.axn2", "in use"),
            ("media_catalog.axn2", "an export"),
            ("data/media_catalog.axn2", "another export"),
        ];
        for (name, content) in copies {
            fs::write(root.join(name), content).unwrap();
        }
        assert!(probe().is_ok());
        for action in [Action::Update, Action::Repair] {
            transact(&root, &src, action, &PAYLOAD, usize::MAX).unwrap();
        }
        fs::write(&owner, b"invalid").unwrap();
        assert!(probe().is_err());
        fs::remove_file(&owner).unwrap();
        for location in ["kinochest.lock", "data/kinochest.lock"] {
            let journal = root.join(location);
            fs::write(&journal, b"pending").unwrap();
            let guard = fs::File::open(&journal).unwrap();
            guard.lock().unwrap();
            let message = probe().unwrap_err().to_string();
            assert!(message.contains("Close KinoChest"));
            drop(guard);
            assert!(probe().is_ok());
            assert_eq!(fs::read(&journal).unwrap(), b"pending");
        }
        for (name, content) in copies {
            assert_eq!(fs::read_to_string(root.join(name)).unwrap(), content);
        }
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn full_audit_counts_simultaneous_changes_without_modifying_the_installation() {
        let (base, root, src) = fixture("report");
        let inspect = || inspect::summary(&root, &PAYLOAD).unwrap();
        transact(&root, &src, Action::Install, &PAYLOAD, usize::MAX).unwrap();
        let (ok, summary) = inspect();
        assert!(ok && summary.starts_with("7/7 SHA-256 matches"));
        fs::remove_file(root.join(MARK)).unwrap();
        fs::write(root.join(UN), b"").unwrap();
        fs::remove_file(root.join("Help/detail-2.png")).unwrap();
        fs::write(root.join("kinochest.exe"), b"corrupt").unwrap();
        let path = root.join("resources/reference");
        fs::remove_file(&path).unwrap();
        fs::create_dir(&path).unwrap();
        let (ok, summary) = inspect();
        assert!(!ok);
        for expected in [
            "3/7 SHA-256 matches",
            "1 missing, 2 changed, 1 unreadable",
            "Changed kinochest.exe",
            "Missing Help/detail-2.png",
            "Unreadable resources/reference",
            MARK,
            UN,
        ] {
            assert!(summary.contains(expected), "{expected} in {summary}");
        }
        assert!(!root.join(MARK).exists());
        assert_eq!(fs::read(root.join("kinochest.exe")).unwrap(), b"corrupt");
        assert!(path.is_dir());
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn both_verification_modes_detect_nonempty_uninstaller_changes_before_repair() {
        let (base, root, src) = fixture("uninstaller-report");
        let apply = |action| transact_with_source(&root, &src, action, &PAYLOAD, usize::MAX, None);
        apply(Action::Install).unwrap();
        fs::write(root.join("settings.axn2"), "preferences").unwrap();
        for altered in ["x", "xyz", "abc extra"] {
            fs::write(root.join(UN), altered).unwrap();
            let (clean, report) = inspect::summary(&root, &PAYLOAD).unwrap();
            assert!(!clean && report.contains("Changed Uninstall KinoChest.exe"));
            assert!(report.starts_with("6/7 SHA-256 matches"));
            assert!(audit(&root, &PAYLOAD).is_err());
            assert_eq!(fs::read(root.join(UN)).unwrap(), altered.as_bytes());
            assert_eq!(apply(Action::Repair).unwrap(), PAYLOAD.len() - 1);
            audit(&root, &PAYLOAD).unwrap();
            assert!(inspect::summary(&root, &PAYLOAD).unwrap().0);
            assert_eq!(fs::read(root.join(UN)).unwrap(), b"abc");
            assert_eq!(
                fs::read(root.join("settings.axn2")).unwrap(),
                b"preferences"
            );
        }
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn large_audits_keep_totals_and_fit_the_installer_message() {
        let (base, root, _) = fixture("bounded");
        let names: Vec<String> = (0..128).map(|i| format!("Help/missing-{i}.png")).collect();
        let payload: Vec<_> = names.iter().map(|s| (s.as_str(), ABC)).collect();
        let (ok, summary) = inspect::summary(&root, &payload).unwrap();
        assert!(!ok && summary.len() <= 900 && summary.contains("128 missing"));
        assert!(summary.contains("more.") && !root.exists());
        let safe = inspect::message(&"ä\r\n".repeat(500), 200);
        assert!(safe.len() <= 200 && !safe.contains(['\r', '\n']));
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn selective_repair_checks_incoming_files_and_replaces_only_mismatches() {
        let (base, root, src) = fixture("selective");
        let repair =
            || transact_with_source(&root, &src, Action::Repair, &PAYLOAD, usize::MAX, None);
        transact(&root, &src, Action::Install, &PAYLOAD, usize::MAX).unwrap();
        let untouched = root.join("Help/layout.css");
        let original = fs::metadata(&untouched).unwrap();
        assert_eq!(repair().unwrap(), PAYLOAD.len());
        fs::remove_file(root.join("Help/topic.html")).unwrap();
        fs::write(root.join("kinochest.exe"), b"old").unwrap();
        fs::write(src.join("Help/layout.css"), b"invalid").unwrap();
        assert!(repair().is_err());
        assert!(!root.join("Help/topic.html").exists());
        fs::write(src.join("Help/layout.css"), b"abc").unwrap();
        assert_eq!(repair().unwrap(), PAYLOAD.len() - 2);
        assert_eq!(
            original.modified().unwrap(),
            fs::metadata(&untouched).unwrap().modified().unwrap()
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            assert_eq!(original.ino(), fs::metadata(&untouched).unwrap().ino());
        }
        audit(&root, &PAYLOAD).unwrap();
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn failed_final_check_restores_previous_marker_and_selectively_repaired_files() {
        let (base, root, src) = fixture("marker");
        let fail = PAYLOAD.len() + 1;
        assert!(transact(&root, &src, Action::Install, &PAYLOAD, fail).is_err());
        assert!(fs::read_dir(&root).unwrap().next().is_none());
        transact(&root, &src, Action::Install, &PAYLOAD, usize::MAX).unwrap();
        fs::write(root.join("kinochest.exe"), b"previous").unwrap();
        fs::remove_file(root.join("Help/topic.html")).unwrap();
        fs::write(root.join(UN), b"existing uninstaller").unwrap();
        let err = transact(&root, &src, Action::Repair, &PAYLOAD, fail).unwrap_err();
        assert!(err.to_string().contains(MARK));
        assert!(valid_marker(&root.join(MARK)).unwrap());
        assert_eq!(fs::read(root.join(UN)).unwrap(), b"existing uninstaller");
        assert_eq!(fs::read(root.join("kinochest.exe")).unwrap(), b"previous");
        assert!(!root.join("Help/topic.html").exists());
        assert!(!root.join(TRANSACTION).exists());
        fs::remove_dir_all(base).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn active_marker_blocks_preflight_without_changing_the_file() {
        use std::os::windows::fs::OpenOptionsExt;
        let (base, root, src) = fixture("open-marker");
        transact(&root, &src, Action::Install, &PAYLOAD, usize::MAX).unwrap();
        let marker = root.join(MARK);
        let handle = fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(&marker)
            .unwrap();
        let preflight = || inspect::preflight(&root, Action::Repair, &PAYLOAD);
        assert!(
            preflight()
                .unwrap_err()
                .to_string()
                .contains("Close KinoChest")
        );
        drop(handle);
        assert!(preflight().is_ok());
        assert!(valid_marker(&marker).unwrap());
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn restoring_missing_help_topics_rolls_back_and_preserves_other_files() {
        let (base, root, src) = fixture("help-upgrade");
        let apply = |action, fail| transact(&root, &src, action, &PAYLOAD, fail);
        let home = root.join("KCW_Help.html");
        let help = root.join("Help");
        fs::create_dir_all(root.join("resources")).unwrap();
        for name in ["kinochest.exe", "KCW_Help.html", "resources/reference", UN] {
            fs::write(root.join(name), b"old").unwrap();
        }
        fs::write(root.join(MARK), MARK_CONTENTS).unwrap();
        assert!(audit(&root, &PAYLOAD).is_err());
        assert!(apply(Action::Repair, PAYLOAD.len()).is_err());
        assert!(!help.exists());
        assert_eq!(fs::read(&home).unwrap(), b"old");
        assert_eq!(fs::read(root.join("kinochest.exe")).unwrap(), b"old");
        assert!(valid_marker(&root.join(MARK)).unwrap());
        apply(Action::Repair, usize::MAX).unwrap();
        audit(&root, &PAYLOAD).unwrap();
        let custom = help.join("personal.html");
        fs::write(&custom, b"keep").unwrap();
        for path in [
            help.join("topic.html"),
            help.join("layout.css"),
            help.join("detail-2.png"),
        ] {
            fs::write(&path, "damaged").unwrap();
            assert!(audit(&root, &PAYLOAD).is_err());
            fs::remove_file(&path).unwrap();
            assert!(audit(&root, &PAYLOAD).is_err());
            apply(Action::Repair, usize::MAX).unwrap();
            audit(&root, &PAYLOAD).unwrap();
        }
        assert_eq!(fs::read(&custom).unwrap(), b"keep");
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn hard_linked_or_non_file_help_pages_are_never_replaced() {
        let (base, root, src) = fixture("help-file");
        let apply = |action| transact(&root, &src, action, &PAYLOAD, usize::MAX);
        apply(Action::Install).unwrap();
        let target = root.join("Help/topic.html");
        let personal = base.join("personal");
        fs::rename(&target, &personal).unwrap();
        fs::hard_link(&personal, &target).unwrap();
        for is_dir in [false, true] {
            if is_dir {
                fs::remove_file(&target).unwrap();
                fs::create_dir(&target).unwrap();
            }
            assert!(audit(&root, &PAYLOAD).is_err());
            assert!(apply(Action::Repair).is_err());
            assert_eq!(fs::read(&personal).unwrap(), b"abc");
            assert!(valid_marker(&root.join(MARK)).unwrap());
        }
        fs::remove_dir_all(base).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn linked_guide_directories_are_rejected_before_following_their_children() {
        let (base, root, src) = fixture("help-links");
        let apply = |action| transact(&root, &src, action, &PAYLOAD, usize::MAX);
        apply(Action::Install).unwrap();
        for dir in [src.join("Help"), root.join("Help")] {
            let other = base.join("external");
            fs::rename(&dir, &other).unwrap();
            std::os::unix::fs::symlink(&other, &dir).unwrap();
            assert!(apply(Action::Repair).is_err());
            if dir.starts_with(&root) {
                assert!(audit(&root, &PAYLOAD).is_err());
            }
            assert_eq!(fs::read(other.join("topic.html")).unwrap(), b"abc");
            fs::remove_file(&dir).unwrap();
            fs::rename(other, dir).unwrap();
        }
        apply(Action::Repair).unwrap();
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn active_library_locks_in_both_layouts_block_replacement() {
        let (base, root, src) = fixture("both-locks");
        let apply = |action| transact(&root, &src, action, &PAYLOAD, usize::MAX);
        apply(Action::Install).unwrap();
        let root_lock = root.join("kinochest.lock");
        let installed = root.join("data/kinochest.lock");
        let exe = root.join("kinochest.exe");
        assert!(!root_lock.exists() && !installed.exists());
        fs::write(&exe, b"previous").unwrap();
        fs::write(&installed, b"installed journal").unwrap();
        for path in [&installed, &root_lock, &installed] {
            if path == &root_lock {
                fs::write(path, b"library journal").unwrap();
            }
            let writer = fs::File::open(path).unwrap();
            writer.lock().unwrap();
            for action in [Action::Install, Action::Update, Action::Repair] {
                assert!(inspect::preflight(&root, action, &PAYLOAD).is_err());
                assert!(apply(action).is_err());
                assert_eq!(fs::read(&exe).unwrap(), b"previous");
                assert!(valid_marker(&root.join(MARK)).unwrap());
                assert!(!root.join(TRANSACTION).exists());
            }
        }
        apply(Action::Repair).unwrap();
        audit(&root, &PAYLOAD).unwrap();
        assert_eq!(fs::read(&root_lock).unwrap(), b"library journal");
        assert_eq!(fs::read(&installed).unwrap(), b"installed journal");
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn setup_refuses_linked_or_non_file_installed_journals() {
        let (base, root, src) = fixture("linked-lock");
        let apply = |action| transact(&root, &src, action, &PAYLOAD, usize::MAX);
        apply(Action::Install).unwrap();
        let lock = root.join("data/kinochest.lock");
        let journal = base.join("journal");
        fs::write(&journal, b"preserved").unwrap();
        fs::hard_link(&journal, &lock).unwrap();
        assert!(apply(Action::Repair).is_err());
        fs::remove_file(&lock).unwrap();
        fs::create_dir(&lock).unwrap();
        assert!(apply(Action::Repair).is_err());
        assert_eq!(fs::read(&journal).unwrap(), b"preserved");
        audit(&root, &PAYLOAD).unwrap();
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn verification_rejects_missing_or_broken_installation_records_until_repaired() {
        let (base, root, src) = fixture("verify-installation");
        let apply = |action| transact(&root, &src, action, &PAYLOAD, usize::MAX);
        apply(Action::Install).unwrap();
        for (name, damaged) in [(MARK, "KinoChest NSIS xx"), (UN, "")] {
            for missing in [false, true] {
                let file = root.join(name);
                if missing {
                    fs::remove_file(&file).unwrap();
                } else {
                    fs::write(&file, damaged).unwrap();
                }
                assert!(audit(&root, &PAYLOAD).is_err());
                if missing {
                    assert!(!file.exists());
                } else {
                    assert_eq!(fs::read(&file).unwrap(), damaged.as_bytes());
                }
                apply(Action::Repair).unwrap();
                audit(&root, &PAYLOAD).unwrap();
            }
        }
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn matching_payload_does_not_hide_an_unfinished_installation() {
        let (base, root, src) = fixture("verify-unfinished");
        transact(&root, &src, Action::Install, &PAYLOAD, usize::MAX).unwrap();
        let old = root.join(TRANSACTION).join("old");
        fs::create_dir_all(&old).unwrap();
        fs::write(old.join(HINT), b"original").unwrap();
        let error = audit(&root, &PAYLOAD).unwrap_err();
        assert!(error.to_string().contains(TRANSACTION));
        assert_eq!(fs::read(old.join(HINT)).unwrap(), b"original");
        fs::remove_dir_all(base).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn verification_rejects_linked_resources_even_when_the_contents_match() {
        let (base, root, src) = fixture("verify-links");
        transact(&root, &src, Action::Install, &PAYLOAD, usize::MAX).unwrap();
        let resources = root.join("resources");
        let other = base.join("other");
        fs::rename(&resources, &other).unwrap();
        std::os::unix::fs::symlink(&other, &resources).unwrap();
        assert!(audit(&root, &PAYLOAD).is_err());
        assert_eq!(fs::read(other.join("reference")).unwrap(), b"abc");
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn clean_install_is_retryable_after_staging_and_publication_failures() {
        let (base, root, src) = fixture("initial-retry");
        let install = |fail| transact(&root, &src, Action::Install, &PAYLOAD, fail);
        for (name, broken) in [(PAYLOAD[1].0, "damaged"), (UN, "")] {
            fs::write(src.join(name), broken).unwrap();
            assert!(install(usize::MAX).is_err());
            assert!(fs::read_dir(&root).unwrap().next().is_none());
            fs::write(src.join(name), "abc").unwrap();
        }
        for fail in 0..=PAYLOAD.len() {
            assert!(install(fail).is_err());
            assert!(fs::read_dir(&root).unwrap().next().is_none());
        }
        install(usize::MAX).unwrap();
        audit(&root, &PAYLOAD).unwrap();
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn a_retry_preserves_existing_empty_directories_and_the_assigned_owner() {
        let (base, root, src) = fixture("initial-owner");
        let install = |fail| transact(&root, &src, Action::Install, &PAYLOAD, fail);
        fs::create_dir_all(root.join("data")).unwrap();
        fs::create_dir_all(root.join("resources")).unwrap();
        fs::create_dir_all(root.join("Help")).unwrap();
        assert!(install(1).is_err());
        assert!(root.join("data").is_dir() && root.join("resources").is_dir());
        assert!(root.join("Help").is_dir());
        let owner = root.join("KinoChest.owner");
        let sid = "S-1-5-21-11-22-33-1001";
        fs::write(&owner, sid).unwrap();
        assert!(install(1).is_err());
        assert_eq!(fs::read_to_string(&owner).unwrap(), sid);
        install(usize::MAX).unwrap();
        assert_eq!(fs::read_to_string(&owner).unwrap(), sid);
        audit(&root, &PAYLOAD).unwrap();
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn setup_rejects_unrecognised_contents_and_incomplete_owner_records() {
        let (base, root, src) = fixture("initial-foreign");
        let install = || transact(&root, &src, Action::Install, &PAYLOAD, usize::MAX);
        fs::create_dir_all(root.join("data")).unwrap();
        fs::create_dir_all(root.join("resources")).unwrap();
        fs::create_dir_all(root.join("Help")).unwrap();
        check_unowned_library(&root, &PAYLOAD).unwrap();
        for name in [
            "private.txt",
            "personal.AXN2",
            "data/personal.bin",
            "data/keys.axn2",
            "resources/reference",
            "Help/personal.html",
            "KinoChest.owner",
        ] {
            let file = root.join(name);
            fs::write(&file, b"keep").unwrap();
            if !name.contains('/') || name.starts_with("data/") {
                assert!(check_unowned_library(&root, &PAYLOAD).is_err());
            }
            assert!(install().is_err());
            assert!(!root.join(MARK).exists());
            assert_eq!(fs::read(&file).unwrap(), b"keep");
            fs::remove_file(file).unwrap();
        }
        install().unwrap();
        audit(&root, &PAYLOAD).unwrap();
        check_unowned_library(&root, &PAYLOAD).unwrap();
        fs::write(root.join("settings.axn2"), b"saved").unwrap();
        assert!(check_unowned_library(&root, &PAYLOAD).is_err());
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn unfinished_first_install_preserves_the_previous_transaction() {
        let (base, root, src) = fixture("initial-transaction");
        let previous = root.join(".KinoChest-transaction/old");
        fs::create_dir_all(&previous).unwrap();
        fs::write(previous.join(HINT), "prior source").unwrap();
        let error = transact(&root, &src, Action::Install, &PAYLOAD, usize::MAX).unwrap_err();
        assert!(error.to_string().contains(".KinoChest-transaction"));
        assert_eq!(fs::read(previous.join(HINT)).unwrap(), b"prior source");
        assert!(!root.join(MARK).exists());
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn repair_and_rollback_keep_the_original_transfer_hint() {
        let (base, root, src) = fixture("hint-repair");
        let first = base.join("original/kinochest.exe");
        let second = base.join("other/kinochest.exe");
        for exe in [&first, &second] {
            fs::create_dir_all(exe.parent().unwrap()).unwrap();
            fs::write(exe, "old").unwrap();
        }
        let apply =
            |action, fail, hint| transact_with_source(&root, &src, action, &PAYLOAD, fail, hint);
        let original = first.parent().unwrap().to_str().unwrap();
        apply(Action::Install, usize::MAX, Some(first.as_path())).unwrap();
        apply(Action::Repair, usize::MAX, None).unwrap();
        assert_eq!(fs::read_to_string(root.join(HINT)).unwrap(), original);
        // Setup may be started beside a different executable before the
        // first launch. A successful repair must not redirect that launch.
        for action in [Action::Repair, Action::Install] {
            apply(action, usize::MAX, Some(second.as_path())).unwrap();
            assert_eq!(fs::read_to_string(root.join(HINT)).unwrap(), original);
        }
        for fail in [PAYLOAD.len(), PAYLOAD.len() + 1] {
            assert!(apply(Action::Repair, fail, Some(second.as_path())).is_err());
            assert_eq!(fs::read_to_string(root.join(HINT)).unwrap(), original);
            assert_eq!(fs::read(root.join(MARK)).unwrap(), b"KinoChest NSIS v1");
            audit(&root, &PAYLOAD).unwrap();
        }
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn reinstall_recognises_retained_personal_files_only_with_a_valid_owner() {
        let (base, root, src) = fixture("retained-account");
        let owner = root.join("KinoChest.owner");
        let sid = "S-1-5-21-11-22-33-1001";
        let neighbour = src.join("kinochest.exe");
        let install = |fail| {
            transact_with_source(
                &root,
                &src,
                Action::Install,
                &PAYLOAD,
                fail,
                Some(&neighbour),
            )
        };
        fs::create_dir_all(root.join("data")).unwrap();
        for name in [
            "data/keys.axn2",
            "data/media_catalog.axn2",
            "data/settings.axn2.pending",
            "data/kinochest.lock",
        ] {
            let path = root.join(name);
            fs::write(&path, b"retained contents").unwrap();
            assert!(install(usize::MAX).is_err());
            fs::write(&owner, b"invalid").unwrap();
            assert!(install(usize::MAX).is_err());
            fs::write(&owner, sid).unwrap();
            assert!(inspect::preflight(&root, Action::Install, &PAYLOAD).is_ok());
            assert!(install(1).is_err());
            assert!(!root.join(TRANSACTION).exists());
            install(usize::MAX).unwrap();
            assert!(!root.join(HINT).exists());
            audit(&root, &PAYLOAD).unwrap();
            leave_only_the_library(&root, &PAYLOAD);
            assert_eq!(fs::read(&path).unwrap(), b"retained contents");
            assert_eq!(fs::read_to_string(&owner).unwrap(), sid);
            fs::remove_file(&path).unwrap();
            fs::remove_file(&owner).unwrap();
        }
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn repair_and_reinstall_do_not_add_a_neighbouring_transfer_source() {
        let (base, root, src) = fixture("no-new-hint");
        let neighbour = src.join("kinochest.exe");
        let apply = |action, hint| {
            transact_with_source(&root, &src, action, &PAYLOAD, usize::MAX, hint).unwrap()
        };
        apply(Action::Install, None);
        apply(Action::Repair, Some(&neighbour));
        assert!(!root.join(HINT).exists());
        fs::write(root.join("settings.axn2"), "my settings").unwrap();
        fs::write(root.join("data/media_catalog.axn2"), "my library").unwrap();
        fs::create_dir(root.join("data/catalogue")).unwrap();
        fs::write(root.join(LIBRARY_DOCUMENT), "my catalogue").unwrap();
        leave_only_the_library(&root, &PAYLOAD);
        apply(Action::Install, Some(&neighbour));
        assert!(!root.join(HINT).exists());
        assert_eq!(
            fs::read(root.join("settings.axn2")).unwrap(),
            b"my settings"
        );
        assert_eq!(
            fs::read(root.join("data/media_catalog.axn2")).unwrap(),
            b"my library"
        );
        assert_eq!(
            fs::read(root.join(LIBRARY_DOCUMENT)).unwrap(),
            b"my catalogue"
        );
        audit(&root, &PAYLOAD).unwrap();
        fs::remove_dir_all(base).unwrap();
    }

    fn scenario(kind: &str) {
        let (base, r, s) = fixture(kind);
        let f = PAYLOAD;
        let go = || transact(&r, &s, Action::Install, &f, usize::MAX);
        go().unwrap();
        assert!(audit(&r, &f).is_ok());
        let personal = [
            "settings.axn2",
            "data/keys.axn2",
            "data/settings.axn2.pending",
            "data/media_catalog.axn2",
            LIBRARY_DOCUMENT,
            "custom.txt",
        ];
        fs::create_dir(r.join("data/catalogue")).unwrap();
        for n in personal {
            fs::write(r.join(n), n).unwrap();
        }
        let exe = r.join(f[0].0);
        fs::write(&exe, "old").unwrap();
        assert!(audit(&r, &f).is_err());
        match kind {
            "repair" => {
                fs::remove_file(r.join(f[1].0)).unwrap();
                go().unwrap();
                verify(&exe, f[0].1).unwrap();
            }
            "registered_repair" => {
                fs::remove_file(r.join(MARK)).unwrap();
                assert!(go().is_err());
                transact(&r, &s, Action::Repair, &f, usize::MAX).unwrap();
                assert!(audit(&r, &f).is_ok());
                assert_eq!(fs::read(r.join(MARK)).unwrap(), b"KinoChest NSIS v1");
            }
            "interrupted" => {
                let w = r.join(".KinoChest-transaction");
                fs::create_dir(&w).unwrap();
                fs::write(w.join("previous"), "keep").unwrap();
                assert!(go().is_err());
                assert_eq!(fs::read(w.join("previous")).unwrap(), b"keep");
            }
            "locked" => {
                let l = fs::File::create(r.join("kinochest.lock")).unwrap();
                l.lock().unwrap();
                assert!(go().is_err());
            }
            "rollback" => {
                for i in 0..=f.len() {
                    for action in [Action::Install, Action::Repair] {
                        assert!(transact(&r, &s, action, &f, i).is_err());
                        assert_eq!(fs::read(r.join(MARK)).unwrap(), b"KinoChest NSIS v1");
                        assert_eq!(fs::read(r.join(UN)).unwrap(), b"abc");
                        assert_eq!(fs::read(&exe).unwrap(), b"old");
                    }
                    assert_eq!(fs::read(&exe).unwrap(), b"old");
                    assert!(r.join(UN).exists());
                }
            }
            "damage" => {
                fs::write(s.join(f[1].0), "broken").unwrap();
                assert!(go().is_err());
            }
            "foreign" => {
                fs::remove_file(r.join(MARK)).unwrap();
                assert!(go().is_err());
            }
            #[cfg(unix)]
            "link" => {
                fs::rename(r.join("data"), base.join("real")).unwrap();
                std::os::unix::fs::symlink(base.join("real"), r.join("data")).unwrap();
                assert!(go().is_err());
            }
            _ => panic!(),
        }
        if kind != "repair" && kind != "registered_repair" {
            assert_eq!(fs::read(&exe).unwrap(), b"old");
        }
        for n in personal {
            assert_eq!(fs::read(r.join(n)).unwrap(), n.as_bytes());
        }
        fs::remove_dir_all(base).unwrap();
    }
    macro_rules! cases {($($n:ident),*)=>{$(#[test]fn $n(){scenario(stringify!($n));})*}}
    cases!(
        registered_repair,
        interrupted,
        repair,
        locked,
        rollback,
        damage,
        foreign
    );
    #[cfg(unix)]
    cases!(link);
}
