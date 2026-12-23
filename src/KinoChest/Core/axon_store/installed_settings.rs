//! The installed settings file has write access but its parent and its
//! directory entry remain protected. Never request delete access to it.
//! A durable redo record in data makes an interrupted in-place write safe
//! to finish on the next startup, before reading settings or transferring.
use super::{
    AppConfig, CONFIG_AXN2_FILE, File, Path, PathBuf, Read, Write, axon_parser_options,
    config_text, fs, io, new_sibling, owns_sibling, sync_parent, verify_revision,
};
use crate::Core::media_identity::{file_key, plain_parent, read_options, single_link};
use std::io::{Error, Seek};

const PENDING: &str = "settings.axn2.pending";
const MAGIC: &[u8; 8] = b"KCSET01\0";
const HEADER: usize = MAGIC.len() + 16 + 8 + 4;

pub(super) fn installed_root(path: &Path) -> io::Result<Option<&Path>> {
    if path.file_name() != Some(CONFIG_AXN2_FILE.as_ref()) {
        return Ok(None);
    }
    let Some(root) = path.parent() else {
        return Ok(None);
    };
    if root.join("KinoChest.install").try_exists()? {
        Ok(Some(root))
    } else {
        Ok(None)
    }
}

fn journal(root: &Path) -> io::Result<PathBuf> {
    let path = root.join("data").join(PENDING);
    if !plain_parent(root, &path) {
        return Err(Error::other("Expected a local KinoChest data folder."));
    }
    Ok(path)
}

pub(super) fn writable_base(path: &Path) -> io::Result<PathBuf> {
    match installed_root(path)? {
        Some(root) => Ok(journal(root)?.with_file_name(CONFIG_AXN2_FILE)),
        None => Ok(path.to_owned()),
    }
}

fn regular(path: &Path) -> io::Result<bool> {
    let meta = fs::symlink_metadata(path)?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return Ok(false);
        }
    }
    Ok(meta.is_file())
}

fn open_existing(path: &Path, writable: bool) -> io::Result<File> {
    if !regular(path)? {
        return Err(Error::other(
            "Expected a regular settings or recovery file.",
        ));
    }
    let mut options = read_options();
    options.write(writable);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // FILE_SHARE_READ lets the revision checks see the original content
        // but prevents concurrent writes or renames while it is being saved.
        options.share_mode(1).custom_flags(0x0020_0000); // FILE_FLAG_OPEN_REPARSE_POINT
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW);
    }
    let file = options.open(path)?;
    if !regular(path)? || !owns_sibling(path, &file) || !single_link(&file)? {
        return Err(Error::other(
            "The settings or recovery file is linked or was replaced.",
        ));
    }
    Ok(file)
}

fn read_bounded(file: &mut File, limit: usize) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    file.take(limit as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > limit {
        return Err(Error::other("The settings or recovery file is too large."));
    }
    Ok(bytes)
}

fn limit() -> usize {
    axon_parser_options().limits.max_input + 3 // optional UTF-8 BOM
}

fn checksum(id: [u64; 2], old: &[u8], next: &[u8]) -> u32 {
    let mut crc = flate2::Crc::new();
    for word in [id[0], id[1], old.len() as u64] {
        crc.update(&word.to_le_bytes());
    }
    crc.update(old);
    crc.update(next);
    crc.sum()
}

fn stage(
    root: &Path,
    id: [u64; 2],
    old: &[u8],
    next: &[u8],
    verify: impl FnOnce() -> io::Result<()>,
) -> io::Result<()> {
    if next.is_empty() || next.len() > limit() || old.len() > limit() {
        return Err(Error::other("Invalid installed settings size."));
    }
    let pending = journal(root)?;
    let (temporary, mut file) = new_sibling(&pending, "tmp")?;
    let result = (|| {
        file.write_all(MAGIC)?;
        for word in [id[0], id[1], old.len() as u64] {
            file.write_all(&word.to_le_bytes())?;
        }
        file.write_all(&checksum(id, old, next).to_le_bytes())?;
        file.write_all(old)?;
        file.write_all(next)?;
        file.sync_all()?;
        verify()?;
        if !owns_sibling(&temporary, &file) || !single_link(&file)? {
            return Err(Error::other("The staged settings file changed."));
        }
        match fs::symlink_metadata(&pending) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            Err(e) => return Err(e),
            Ok(_) => {
                return Err(Error::other(
                    "Restart KinoChest to finish the pending settings save.",
                ));
            }
        }
        fs::rename(&temporary, &pending)?;
        sync_parent(&pending)
    })();
    if result.is_err() && owns_sibling(&temporary, &file) {
        let _ = fs::remove_file(temporary);
    }
    result
}

fn finish(root: &Path, file: &mut File, next: &[u8]) -> io::Result<()> {
    let path = root.join(CONFIG_AXN2_FILE);
    if !owns_sibling(&path, file) || !single_link(file)? {
        return Err(Error::other("The installed settings file changed."));
    }
    file.rewind()?;
    file.set_len(0)?;
    file.sync_all()?;
    file.write_all(next)?;
    file.sync_all()?;
    verify_revision(&path, Some(next))?;
    let pending = journal(root)?;
    fs::remove_file(&pending)?;
    sync_parent(&pending)
}

pub(super) fn write(
    root: &Path,
    next: &[u8],
    verify: impl FnOnce() -> io::Result<()>,
) -> io::Result<()> {
    let path = root.join(CONFIG_AXN2_FILE);
    let mut file = open_existing(&path, true)?;
    let old = read_bounded(&mut file, limit())?;
    stage(root, file_key(&file)?, &old, next, || {
        verify()?;
        verify_revision(&path, Some(&old))
    })?;
    finish(root, &mut file, next)
}

/// Call under the library writer lock before migration or startup reads.
pub fn recover_installed_settings(root: &Path) -> io::Result<()> {
    let pending = journal(root)?;
    let mut log = match open_existing(&pending, false) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    let record = read_bounded(&mut log, HEADER + 2 * limit())?;
    let damaged =
        || Error::other("The settings recovery file is damaged. Keep both files for recovery.");
    if record.len() < HEADER || !record.starts_with(MAGIC) {
        return Err(damaged());
    }
    let number = |i: usize| u64::from_le_bytes(record[i..i + 8].try_into().unwrap());
    let id = [number(8), number(16)];
    let old_len = usize::try_from(number(24)).map_err(|_| damaged())?;
    let crc = u32::from_le_bytes(record[32..HEADER].try_into().unwrap());
    let (old, next) = record[HEADER..]
        .split_at_checked(old_len)
        .ok_or_else(damaged)?;
    if old.len() > limit()
        || next.is_empty()
        || next.len() > limit()
        || crc != checksum(id, old, next)
    {
        return Err(damaged());
    }
    let path = root.join(CONFIG_AXN2_FILE);
    let mut file = open_existing(&path, true)?;
    let current = read_bounded(&mut file, limit())?;
    // The fixed file is flushed after truncation, so a partial save is a
    // prefix of the intended bytes. Never overwrite an unrelated edit.
    if file_key(&file)? != id || (current != old && !next.starts_with(&current)) {
        return Err(Error::other(
            "Settings changed after an interrupted save. Keep settings.axn2 and data/settings.axn2.pending for review.",
        ));
    }
    if !owns_sibling(&pending, &log) {
        return Err(damaged());
    }
    drop(log);
    if current == next {
        file.sync_all()?;
        fs::remove_file(&pending)?;
        return sync_parent(&pending);
    }
    finish(root, &mut file, next)
}

/// Import over the installer-created empty slot only. A retry cannot
/// silently replace preferences that have already been committed.
pub fn replace_installed_settings(root: &Path, content: &[u8]) -> io::Result<()> {
    write(root, content, || {
        verify_revision(&root.join(CONFIG_AXN2_FILE), Some(&[]))
    })
}

pub fn initialise_installed_settings(root: &Path) -> io::Result<()> {
    let path = root.join(CONFIG_AXN2_FILE);
    if open_existing(&path, false)?.metadata()?.len() == 0 {
        let contents = config_text(&AppConfig::default()).map_err(Error::other)?;
        replace_installed_settings(root, contents.as_bytes())?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::{atomic_write, parse_config, write_backup};
    use super::*;
    use crate::Core::media_identity;

    fn setup(case: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!("kc-protected-{}-{case}", std::process::id()));
        fs::create_dir(&path).unwrap();
        fs::create_dir(path.join("data")).unwrap();
        fs::write(path.join("KinoChest.install"), b"KinoChest NSIS v1").unwrap();
        fs::write(path.join(CONFIG_AXN2_FILE), b"").unwrap();
        path
    }

    #[test]
    fn first_save_and_edits_keep_the_installed_object_and_put_backups_in_data() {
        let root = setup("write");
        let path = root.join(CONFIG_AXN2_FILE);
        let key = media_identity::object_key(&path).unwrap();
        initialise_installed_settings(&root).unwrap();
        let first = fs::read_to_string(&path).unwrap();
        parse_config(&first).unwrap();
        let next = format!("{first}\n# Another revision\n");
        atomic_write(&path, next.as_bytes(), || {
            verify_revision(&path, Some(first.as_bytes()))
        })
        .unwrap();
        assert_eq!(media_identity::object_key(&path).unwrap(), key);
        assert_eq!(fs::read_to_string(&path).unwrap(), next);
        let backup = write_backup(&path, "test", first.as_bytes()).unwrap();
        assert_eq!(backup.parent().unwrap(), root.join("data"));
        assert_eq!(fs::read_to_string(backup).unwrap(), first);
        assert_eq!(fs::read_dir(&root).unwrap().count(), 3);
        assert!(!journal(&root).unwrap().exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn import_cannot_overwrite_an_existing_revision() {
        let root = setup("transfer");
        let path = root.join(CONFIG_AXN2_FILE);
        let loaded = config_text(&AppConfig::default()).unwrap() + "\n# My settings\n";
        replace_installed_settings(&root, loaded.as_bytes()).unwrap();
        assert!(replace_installed_settings(&root, b"replacement").is_err());
        assert!(
            atomic_write(&path, b"replacement", || verify_revision(
                &path,
                Some(b"stale")
            ))
            .is_err()
        );
        initialise_installed_settings(&root).unwrap();
        assert_eq!(fs::read_to_string(path).unwrap(), loaded);
        assert_eq!(fs::read_dir(root.join("data")).unwrap().count(), 0);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn recovery_completes_each_interruption_point_and_checks_the_record() {
        let root = setup("recover");
        let path = root.join(CONFIG_AXN2_FILE);
        let pending = journal(&root).unwrap();
        let key = media_identity::object_key(&path).unwrap();
        for state in ["old", "", "ne", "new"] {
            fs::write(&path, state).unwrap();
            stage(&root, key, b"old", b"new", || Ok(())).unwrap();
            recover_installed_settings(&root).unwrap();
            assert_eq!(fs::read(&path).unwrap(), b"new");
            assert!(!pending.exists());
        }
        fs::write(&path, "hand edit").unwrap();
        stage(&root, key, b"old", b"new", || Ok(())).unwrap();
        assert!(recover_installed_settings(&root).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"hand edit");
        let mut record = fs::read(&pending).unwrap();
        *record.last_mut().unwrap() ^= 1;
        fs::write(&pending, record).unwrap();
        fs::write(&path, "old").unwrap();
        assert!(recover_installed_settings(&root).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"old");
        assert!(pending.exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn fixed_settings_reject_a_second_hard_link() {
        let root = setup("hardlink");
        let path = root.join(CONFIG_AXN2_FILE);
        fs::hard_link(&path, root.join("another")).unwrap();
        assert!(replace_installed_settings(&root, b"danger").is_err());
        assert_eq!(fs::read(&path).unwrap(), b"");
        fs::remove_dir_all(root).unwrap();
    }
}
