//! Per-operation limits, including the worker already doing the job.
//! Sample on a background thread, outside per-file loops.
use std::cell::Cell;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

pub(crate) const MAX_WORKERS: usize = 8;

// Count running jobs, never queued work or idle threads. A coordinator which
// asks for helpers is already part of its own limit. Nested operations on
// that same thread do not represent another competing job.
static ACTIVE: AtomicUsize = AtomicUsize::new(0);

thread_local! {
    static DEPTH: Cell<usize> = const { Cell::new(0) };
    static SAMPLED: Cell<Option<Instant>> = const { Cell::new(None) };
}

#[must_use]
pub(crate) struct Activity {
    // The thread which registered the job must release it, including on unwind.
    _local: std::marker::PhantomData<std::rc::Rc<()>>,
}

pub(crate) fn activity() -> Activity {
    let depth = DEPTH.get();
    DEPTH.set(depth + 1);
    if depth == 0 {
        ACTIVE.fetch_add(1, Ordering::Relaxed);
    }
    Activity {
        _local: std::marker::PhantomData,
    }
}

impl Drop for Activity {
    fn drop(&mut self) {
        let remaining = DEPTH.get() - 1;
        DEPTH.set(remaining);
        if remaining == 0 {
            ACTIVE.fetch_sub(1, Ordering::Relaxed);
        }
    }
}

fn fair_share(limit: usize, active: usize, own: usize) -> usize {
    limit.saturating_sub(active.saturating_sub(own)).max(1)
}

/// Total helper slots after allowing for the caller and unrelated work.
/// The reservation itself checks concurrent grants atomically.
pub(crate) fn helper_capacity() -> usize {
    // A long import or save can span many batches. Windows supplies both
    // readings without going to disk. On Linux keep /proc off the UI thread.
    let active = DEPTH.get() != 0;
    let limit = if active || cfg!(windows) {
        recent_limit()
    } else {
        last_limit()
    };
    fair_share(limit, ACTIVE.load(Ordering::Relaxed), usize::from(active)).min(MAX_WORKERS) - 1
}

/// A preflight hint for callers that can skip allocating a parallel batch.
pub(crate) fn local_limit() -> usize {
    1 + helper_capacity().saturating_sub(crate::Core::parallel::reserved_helpers())
}

/// Keep the sampling clock across successive batches on the same thread,
/// even when the previous reading allowed only the caller to work.
pub(crate) fn recent_limit() -> usize {
    if SAMPLED
        .get()
        .is_none_or(|at| at.elapsed() >= Duration::from_secs(2))
    {
        worker_limit()
    } else {
        last_limit()
    }
}

// Exclude a queue's own active jobs before deducting helpers. Even helpers
// borrowed by those jobs use additional slots. Each queue enforces its own
// minimum so a slow disk or provider cannot block every other action.
fn available(limit: usize, active: usize, own: usize, helpers: usize) -> usize {
    fair_share(limit, active, own)
        .saturating_sub(helpers)
        .max(1)
}

pub(crate) fn queue_limit(limit: usize, own: usize) -> usize {
    available(
        limit,
        ACTIVE.load(Ordering::Relaxed),
        own,
        crate::Core::parallel::reserved_helpers(),
    )
}

/// When every permitted worker could be blocked, leave one thread asleep
/// to check for spare capacity. Only create it for real queued work, within
/// the existing ceiling. It has no activity guard until it takes a job.
pub(crate) fn queue_threads(demand: usize, limit: usize, ceiling: usize) -> usize {
    demand.min(limit.saturating_add(1)).min(ceiling)
}

fn budget(cpus: usize, available_mib: Option<u64>) -> usize {
    // Leave a processor for the interface and other applications where possible.
    // Allow headroom for image decoding and resizing, even when several workers
    // need their largest buffers together. This is a ceiling, not a reservation.
    let cpu_limit = if cpus > 2 { cpus - 1 } else { cpus };
    let memory_limit = available_mib.map_or(4, |mib| (mib / 256).min(MAX_WORKERS as u64) as usize);
    cpu_limit.min(memory_limit).max(1)
}

pub(crate) fn worker_limit() -> usize {
    let cpus = std::thread::available_parallelism().map_or(1, usize::from);
    let limit = budget(cpus, available_mib());
    SAMPLED.set(Some(Instant::now()));
    LAST_LIMIT.store(limit, Ordering::Relaxed);
    limit
}

// Drive characteristics remain the ceiling over a long operation. The
// current processor and memory limit is applied again at every lease.
pub(crate) fn io_limit(path: &Path) -> usize {
    worker_limit();
    drive_limit(path)
}

#[cfg(windows)]
fn available_mib() -> Option<u64> {
    #[repr(C)]
    #[derive(Default)]
    struct MemoryStatusEx {
        length: u32,
        load: u32,
        total_physical: u64,
        available_physical: u64,
        // Total/free page file, total/free address space and extended address space.
        remaining: [u64; 5],
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GlobalMemoryStatusEx(status: *mut MemoryStatusEx) -> i32;
    }
    let mut status = MemoryStatusEx {
        length: size_of::<MemoryStatusEx>() as u32,
        ..Default::default()
    };
    // SAFETY: the output is a writable MEMORYSTATUSEX with dwLength initialised.
    (unsafe { GlobalMemoryStatusEx(&mut status) } != 0)
        .then_some(status.available_physical / (1024 * 1024))
}

#[cfg(target_os = "linux")]
fn available_mib() -> Option<u64> {
    memory_from(&std::fs::read_to_string("/proc/meminfo").ok()?)
}

#[cfg(target_os = "linux")]
fn memory_from(info: &str) -> Option<u64> {
    let mut row = info
        .lines()
        .find_map(|s| s.strip_prefix("MemAvailable:"))?
        .split_whitespace();
    let kib = row.next()?.parse::<u64>().ok()?;
    (row.next()? == "kB").then_some(kib / 1024)
}

#[cfg(not(any(windows, target_os = "linux")))]
fn available_mib() -> Option<u64> {
    None
}

#[cfg(any(windows, test))]
fn windows_limit(kind: u32) -> usize {
    match kind {
        3 | 6 => MAX_WORKERS, // Fixed or RAM disk.
        5 => 1,               // Optical.
        _ => 2,               // Remote, removable or unknown.
    }
}

/// The kind of drive `path` is on, in the numbers of GetDriveTypeW: 2 for a removable drive, 3
/// for a fixed one, 4 for the network, 5 for a CD or DVD, 6 for a RAM disk, 0 when it cannot be
/// told. The server of a network path is not asked.
#[cfg(windows)]
pub(crate) fn drive_type(path: &Path) -> u32 {
    use std::path::{Component, Prefix};
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetDriveTypeW(root: *const u16) -> u32;
    }
    let Some(Component::Prefix(prefix)) = path.components().next() else {
        return 0;
    };
    match prefix.kind() {
        Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => {
            let root = [u16::from(letter), 58, 92, 0];
            // SAFETY: root is a NUL-terminated UTF-16 drive root, including the backslash.
            unsafe { GetDriveTypeW(root.as_ptr()) }
        }
        Prefix::UNC(..) | Prefix::VerbatimUNC(..) => 4,
        _ => 0,
    }
}

#[cfg(windows)]
fn drive_limit(path: &Path) -> usize {
    windows_limit(drive_type(path))
}

#[cfg(target_os = "linux")]
fn drive_limit(path: &Path) -> usize {
    // Consult the kernel's mount list without opening the share. A nested
    // local mount below a share (or vice versa) takes precedence.
    std::fs::read_to_string("/proc/self/mounts")
        .map_or(MAX_WORKERS, |table| mount_limit(path, &table))
}

#[cfg(target_os = "linux")]
fn mount_limit(path: &Path, table: &str) -> usize {
    let mut depth = 0;
    let mut limit = MAX_WORKERS;
    for row in table.lines() {
        let mut fields = row.split_ascii_whitespace().skip(1);
        let (Some(mount), Some(kind)) = (fields.next(), fields.next()) else {
            continue;
        };
        let mount = mount
            .replace("\\040", " ")
            .replace("\\011", "\t")
            .replace("\\012", "\n")
            .replace("\\134", "\\");
        if mount.len() >= depth && path.starts_with(&mount) {
            depth = mount.len();
            limit = match kind {
                "cifs" | "smb3" | "nfs" | "nfs4" | "9p" | "fuse.sshfs" => 2,
                "iso9660" | "udf" => 1,
                _ => MAX_WORKERS,
            };
        }
    }
    limit
}

#[cfg(not(any(windows, target_os = "linux")))]
fn drive_limit(_: &Path) -> usize {
    MAX_WORKERS
}

// Background jobs refresh this hint. A synchronous view projection never waits
// for a filesystem probe or a network drive. Until the first sample, work inline.
static LAST_LIMIT: AtomicUsize = AtomicUsize::new(1);

pub(crate) fn last_limit() -> usize {
    LAST_LIMIT.load(Ordering::Relaxed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn consecutive_io_batches_refresh_a_stale_sample_on_the_same_thread() {
        let old = Instant::now() - Duration::from_secs(5);
        SAMPLED.set(Some(old));
        assert!((1..=MAX_WORKERS).contains(&recent_limit()));
        let sampled = SAMPLED.get().unwrap();
        assert!(sampled > old);
        recent_limit();
        assert_eq!(SAMPLED.get(), Some(sampled));
    }

    #[test]
    fn overlapping_queues_do_not_charge_their_own_workers_twice() {
        assert_eq!(fair_share(8, 4, 1), 5);
        assert_eq!(fair_share(8, 4, 0), 4);
        assert_eq!(fair_share(8, 4, 4), 8);
        assert_eq!(fair_share(2, 20, 1), 1);
        assert_eq!(fair_share(1, 0, 2), 1);
        assert_eq!(fair_share(4, 0, 1), 4);
    }

    #[test]
    fn queues_count_helpers_even_if_their_own_caller_borrowed_them() {
        // One scan with seven helpers, then the same scan releasing them.
        assert_eq!(available(8, 1, 0, 7), 1);
        assert_eq!(available(8, 1, 0, 0), 7);
        // Two jobs from this queue, one unrelated job and three helpers.
        assert_eq!(available(8, 3, 2, 3), 4);
        assert_eq!(available(8, 2, 2, 3), 5);
        assert_eq!(available(2, 3, 2, 7), 1);
        assert_eq!(available(8, 0, 0, 0), 8);
    }

    #[test]
    fn only_a_backlog_needs_a_waiting_thread_and_settings_stay_serial() {
        for demand in 0..=24 {
            assert_eq!(queue_threads(demand, 2, 8), demand.min(3));
            assert_eq!(queue_threads(demand, 8, 8), demand.min(8));
            assert_eq!(queue_threads(demand, 1, 1), demand.min(1));
        }
    }

    #[test]
    fn nested_job_accounting_survives_unwind_and_early_release() {
        assert_eq!(DEPTH.get(), 0);
        let outer = activity();
        let inner = activity();
        drop(outer);
        assert_eq!(DEPTH.get(), 1);
        let result = std::panic::catch_unwind(|| {
            let _work = activity();
            panic!("cancel test job");
        });
        assert!(result.is_err());
        assert_eq!(DEPTH.get(), 1);
        drop(inner);
        assert_eq!(DEPTH.get(), 0);
    }

    #[test]
    fn work_caps_follow_processor_availability_and_memory_pressure() {
        for (cpus, limit) in [(0, 1), (1, 1), (2, 2), (3, 2), (6, 5), (128, 8)] {
            assert_eq!(budget(cpus, Some(u64::MAX)), limit);
        }
        for (mib, limit) in [(0, 1), (511, 1), (512, 2), (1024, 4), (2048, 8)] {
            assert_eq!(budget(32, Some(mib)), limit);
        }
        assert_eq!(budget(32, None), 4);
        assert_eq!(budget(1, None), 1);
        assert!((1..=MAX_WORKERS).contains(&worker_limit()));
        assert!((1..=MAX_WORKERS).contains(&io_limit(Path::new("."))));
    }

    #[test]
    fn windows_storage_caps_include_mapped_drives_and_optical_discs() {
        for (kind, expected) in [(0, 2), (1, 2), (2, 2), (3, 8), (4, 2), (5, 1), (6, 8)] {
            assert_eq!(windows_limit(kind), expected);
        }
        #[cfg(windows)]
        for name in [r"\\server\share\Movies", r"\\?\UNC\server\share\Movies"] {
            assert_eq!(drive_limit(Path::new(name)), 2);
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn memory_probe_uses_available_pages_and_accepts_only_known_units() {
        assert_eq!(
            memory_from("MemFree: 0 kB\nMemAvailable:   524288 kB"),
            Some(512)
        );
        assert_eq!(memory_from("MemAvailable: 1000 MB"), None);
        assert_eq!(memory_from("MemAvailable: n/a kB"), None);
        assert_eq!(memory_from("MemFree: 10 kB"), None);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn mount_cap_respects_component_boundaries_escapes_and_nested_mounts() {
        let table = "disk /Media/TV ext4 rw\nshare /Media nfs4 rw\nx /My\\040Videos cifs rw\ny /DVD udf ro\ndisk / ext4 rw";
        for (path, cap) in [
            ("/Media", 2),
            ("/Media/TV/a", 8),
            ("/Media/TV2", 2),
            ("/Media2", 8),
            ("/My Videos", 2),
            ("/DVD", 1),
        ] {
            assert_eq!(mount_limit(Path::new(path), table), cap);
        }
    }
}
