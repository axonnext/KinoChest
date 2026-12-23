//! Folders where a drive is usually mounted. One that is not there is awaited, never taken for
//! deleted files.
use super::*;

/// The folders `/etc/fstab` mounts a drive at that have none mounted now (Linux): the drive was
/// unplugged, or has not been mounted. Such a folder stays, empty, so a scan would find every
/// video the drive holds gone. Elsewhere there are none: a drive that is not there takes its
/// folders with it.
#[cfg(target_os = "linux")]
pub fn unmounted_mount_points() -> Vec<PathBuf> {
    use std::os::unix::fs::MetadataExt;
    let (Ok(fstab), Ok(mounts)) = (
        fs::read_to_string("/etc/fstab"),
        fs::read_to_string("/proc/self/mounts"),
    ) else {
        return Vec::new();
    };
    not_mounted(&fstab, &mounts, |point| {
        // A drive mounted at a folder gives it a device of its own: one on its parent's device
        // has nothing mounted, whatever the tables say.
        let point = fs::canonicalize(point).ok()?;
        let parent = fs::metadata(point.parent()?).ok()?;
        (fs::metadata(&point).ok()?.dev() == parent.dev()).then_some(point)
    })
}

/// The folders `/etc/fstab` mounts a drive at that have none mounted now: none, but on Linux.
#[cfg(not(target_os = "linux"))]
pub fn unmounted_mount_points() -> Vec<PathBuf> {
    Vec::new()
}

/// The mount points `fstab` lists that `mounts` (the mounts in place) does not, each as
/// `unmounted` gives it back: resolved, or `None` when something is mounted there after all, or
/// the folder is not there.
#[cfg(any(target_os = "linux", test))]
pub(super) fn not_mounted(
    fstab: &str,
    mounts: &str,
    unmounted: impl Fn(&Path) -> Option<PathBuf>,
) -> Vec<PathBuf> {
    let mounted: HashSet<PathBuf> = mount_points(mounts).collect();
    mount_points(fstab)
        .filter(|point| !mounted.contains(point))
        .filter_map(|point| unmounted(&point))
        .filter(|point| !mounted.contains(point))
        .collect()
}

/// Where a mount table's lines (`/etc/fstab`'s, `/proc/self/mounts`') mount a filesystem: each
/// line's second field, when it is a folder. Comments, and swap, are passed over.
#[cfg(any(target_os = "linux", test))]
fn mount_points(table: &str) -> impl Iterator<Item = PathBuf> + '_ {
    table.lines().filter_map(|line| {
        let line = line.trim_start();
        if line.starts_with('#') {
            return None;
        }
        let point = line.split_whitespace().nth(1)?;
        point
            .starts_with('/')
            .then(|| PathBuf::from(unescape_octal(point)))
    })
}

/// A mount table's field as it reads with its `\ooo` escapes (three octal digits for a byte: a
/// space is written `\040`) written out.
#[cfg(any(target_os = "linux", test))]
pub(super) fn unescape_octal(field: &str) -> String {
    let bytes = field.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let escaped = if bytes[i] == b'\\' {
            bytes.get(i + 1..i + 4).and_then(octal_byte)
        } else {
            None
        };
        match escaped {
            Some(byte) => {
                out.push(byte);
                i += 4;
            }
            None => {
                out.push(bytes[i]);
                i += 1;
            }
        }
    }
    String::from_utf8(out).unwrap_or_else(|_| field.to_string())
}

/// The byte three octal digits write, if they do.
#[cfg(any(target_os = "linux", test))]
fn octal_byte(digits: &[u8]) -> Option<u8> {
    let mut value: u32 = 0;
    for digit in digits {
        if !(b'0'..=b'7').contains(digit) {
            return None;
        }
        value = value * 8 + u32::from(digit - b'0');
    }
    u8::try_from(value).ok()
}

/// Whether `folder` is one of the `unmounted` folders ([`unmounted_mount_points`]), or lies in
/// one: it is there, but not the drive that holds its videos.
pub fn awaits_drive(folder: &Path, unmounted: &[PathBuf]) -> bool {
    !unmounted.is_empty()
        && fs::canonicalize(folder)
            .is_ok_and(|folder| unmounted.iter().any(|point| folder.starts_with(point)))
}

/// The `unmounted` folders ([`unmounted_mount_points`]) inside the library at `folder`, as
/// paths beginning with `folder`, the way its walk meets them.
pub(super) fn unmounted_inside(folder: &Path, unmounted: &[PathBuf]) -> Vec<PathBuf> {
    if unmounted.is_empty() {
        return Vec::new();
    }
    let Ok(canonical) = fs::canonicalize(folder) else {
        return Vec::new();
    };
    unmounted
        .iter()
        .filter_map(|point| point.strip_prefix(&canonical).ok())
        .filter(|inside| !inside.as_os_str().is_empty())
        .map(|inside| folder.join(inside))
        .collect()
}
