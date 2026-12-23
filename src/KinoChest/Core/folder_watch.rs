//! Watching the open library's folder for files and folders that leave it while KinoChest runs:
//! deleted (to the Recycle Bin or the Trash, or outright), moved out, or renamed, by hand or by
//! another program. The watch knows nothing of the catalog: it reports what left, a moment after
//! the last change of a burst (deleting a season is one report, not one per episode), and the
//! window looks for catalogued videos among it ([`Left::affects_catalogue`]) and rescans the library,
//! which takes out the videos whose files are gone, and their posters.
//! Initial registration, incoming files and in-place writes have separate notifications. These let the
//! window check existing paths without discovering new videos or requesting a scan.
//!
//! A watch that cannot be set up, or that stops working (the drive went to sleep or was
//! disconnected, the network dropped, the folder itself went away), is set up again every
//! [`RETRY`] until it works; what left while nothing watched is then unknown, so it reports that
//! anything may have ([`Left::Anything`]). A folder whose drive is not mounted where
//! `/etc/fstab` mounts it (Linux) counts as gone. A folder inside the library that cannot be
//! watched (one the user may not read) is left unwatched, as a scan leaves it unread; the rest is
//! still watched.

use crate::Core::{
    parser::{VideoExtension, video_extension},
    scanner::{awaits_drive, unmounted_mount_points},
};
use notify::event::ModifyKind;
use notify::{Config, Event, EventKind, EventKindMask, RecommendedWatcher, RecursiveMode, Watcher};
use std::borrow::Cow;
use std::collections::{BTreeSet, HashSet};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, Weak};
use std::thread;
use std::time::{Duration, Instant};

/// A burst of changes is reported once this long has passed without another.
const SETTLE: Duration = Duration::from_millis(1500);
/// How often a watch that cannot be set up, or that stopped working, is tried again.
const RETRY: Duration = Duration::from_secs(30);
/// Beyond this many distinct paths a single rescan is cheaper than
/// retaining the complete burst in memory and handing it to the UI.
const MAX_BATCH: usize = 4096;

/// Notifications from the open library's folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Left {
    /// The first registration is live. Recheck changes since the library was opened.
    Ready,
    /// Files or folders appeared, or a video's contents changed at the same path.
    /// An empty list means that the arrival paths were unknown or exceeded the limit.
    Arrivals(Vec<PathBuf>),
    /// These files and folders (full paths, beginning with the library's folder as it was given).
    Paths(Vec<PathBuf>),
    /// Anything may have: the system lost count of the changes (too many at once), or the folder
    /// went unwatched for a while.
    Anything,
}

impl Left {
    /// A rename can bring a hidden sample or trailer back into view. Its old
    /// key may be the only recorded path in the whole change notification.
    pub fn affects_catalogue<'a>(
        &self,
        folder: &Path,
        visible: impl Iterator<Item = &'a String>,
        hidden: impl Iterator<Item = &'a String>,
    ) -> bool {
        let mut keys = visible.chain(hidden);
        match self {
            Self::Ready | Self::Arrivals(_) => false,
            Self::Paths(paths) => any_catalogued(folder, paths, keys),
            Self::Anything => keys.next().is_some(),
        }
    }
}

/// A watch on a library's folder and everything in it. It stops when dropped.
pub struct FolderWatch {
    inbox: Sender<Message>,
    stopped: Arc<AtomicBool>,
}

enum Message {
    Event(notify::Result<Event>),
    Pending(Arc<Mutex<Pending>>),
    Stop,
}

// Stop wakes a sleeping receiver. The flag also reaches a worker between
// filesystem calls, without waiting for it to drain an earlier batch.
struct Listener {
    rx: Receiver<Message>,
    stopped: Arc<AtomicBool>,
}

impl Listener {
    fn channel() -> (Sender<Message>, Self) {
        let (tx, rx) = mpsc::channel();
        (
            tx,
            Self {
                rx,
                stopped: Arc::default(),
            },
        )
    }

    fn stopped(&self) -> bool {
        self.stopped.load(Ordering::Relaxed)
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Change {
    Arrivals(Vec<PathBuf>),
    Departures(Vec<PathBuf>),
    Rescan,
    Lost(Option<String>),
}

impl Change {
    // Check for root loss and native overflow before discarding any names.
    // Do no filesystem work on the notification callback.
    fn from_event(folder: &Path, event: notify::Result<Event>) -> Option<Self> {
        let event = match event {
            Err(err) if only_inside(&err, folder) => return None,
            Err(err) => return Some(Self::Lost(Some(reason(&err)))),
            Ok(event) => event,
        };
        // Unmounting a subtree removes native watches even with the root online.
        if matches!(event.kind, EventKind::Remove(_))
            && matches!(event.info(), Some("unmount" | "mount"))
        {
            return Some(Self::Lost(None));
        }
        if let Some(paths) = affected_paths(&event)
            && paths.iter().any(|path| {
                path == folder
                    || (cfg!(windows)
                        && folded(&path.to_string_lossy()) == folded(&folder.to_string_lossy()))
            })
        {
            return Some(Self::Lost(None));
        }
        if event.need_rescan() {
            Some(Self::Rescan)
        } else if arrival_or_write(&event) {
            Some(Self::Arrivals(event.paths))
        } else if affected_paths(&event).is_some() {
            Some(Self::Departures(event.paths))
        } else {
            None
        }
    }
}

// During recursive registration or a slow drive probe the native callback
// can outrun the watch thread. Queue just one wake-up per pending batch.
// Each direction has its own allowance so a stream of writes cannot
// widen an unrelated removal. Stop and backend shutdown stay independent.
#[derive(Default)]
struct Pending {
    // Hold one marker per direction in order of first receipt. Only the
    // watch thread turns the distinct paths into notification vectors.
    changes: Vec<Change>,
    arrivals: WatchPaths,
    departures: WatchPaths,
}

impl Pending {
    fn push(&mut self, mut change: Change) -> bool {
        let keep = match (&mut change, self.changes.last()) {
            (_, Some(Change::Lost(_))) => false,
            (Change::Lost(_), _) => true,
            (_, Some(Change::Rescan)) => false,
            (Change::Rescan, _) => true,
            (Change::Arrivals(paths), _) => Self::admit(&mut self.arrivals, paths),
            (Change::Departures(paths), _) => Self::admit(&mut self.departures, paths),
        };
        if !keep {
            return false;
        }
        self.changes.push(change);
        self.changes.len() == 1
    }

    fn admit(scope: &mut WatchPaths, paths: &mut Vec<PathBuf>) -> bool {
        let first = !scope.all && scope.paths.is_empty();
        // Bound work on the native callback even for one oversized event.
        if paths.len() > MAX_BATCH {
            *paths = Vec::new();
        }
        scope.extend(std::mem::take(paths).into_iter());
        first
    }

    fn into_changes(mut self) -> Vec<Change> {
        for change in &mut self.changes {
            let (names, scope) = match change {
                Change::Arrivals(names) => (names, &mut self.arrivals),
                Change::Departures(names) => (names, &mut self.departures),
                _ => continue,
            };
            *names = std::mem::take(scope).into_scope().unwrap_or_default();
        }
        self.changes
    }
}

/// The control channel stays open even if the native event loop exits. Its
/// callback dropping is the last chance to report that loss. Retiring a
/// registration first silences callbacks from an old watch during shutdown.
struct WatchEvents {
    events: Sender<Message>,
    registration: Weak<()>,
    folder: PathBuf,
    pending: Arc<Mutex<Pending>>,
}

impl WatchEvents {
    fn new(events: &Sender<Message>, registration: &Arc<()>, folder: &Path) -> Self {
        Self {
            events: events.clone(),
            registration: Arc::downgrade(registration),
            folder: folder.to_owned(),
            pending: Arc::default(),
        }
    }
}

impl notify::EventHandler for WatchEvents {
    fn handle_event(&mut self, event: notify::Result<Event>) {
        if let Some(change) = Change::from_event(&self.folder, event)
            && self.registration.upgrade().is_some()
            && self.pending.lock().unwrap().push(change)
        {
            let _ = self.events.send(Message::Pending(self.pending.clone()));
        }
    }
}

impl Drop for WatchEvents {
    fn drop(&mut self) {
        if self.registration.upgrade().is_some() {
            let error = notify::Error::generic("the file notification service stopped");
            let _ = self.events.send(Message::Event(Err(error)));
        }
    }
}

impl Drop for FolderWatch {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::Relaxed);
        let _ = self.inbox.send(Message::Stop);
    }
}

impl FolderWatch {
    /// Watches `folder` and every folder in it, from a thread of its own (setting a watch up
    /// reads the whole folder tree, which a slow or sleeping drive can hold up a long time),
    /// until dropped. `report` receives registration and change notifications. `cannot_watch` is called
    /// there too, with the reason, when the folder is there but cannot be watched, or its watch
    /// fails as soon as it is set up; once, and again only after a watch has worked a while.
    pub fn start(
        folder: PathBuf,
        report: impl Fn(Left) + Send + 'static,
        cannot_watch: impl Fn(String) + Send + 'static,
    ) -> FolderWatch {
        Self::start_timed(folder, SETTLE, RETRY, report, cannot_watch)
    }

    fn start_timed(
        folder: PathBuf,
        settle: Duration,
        retry: Duration,
        report: impl Fn(Left) + Send + 'static,
        cannot_watch: impl Fn(String) + Send + 'static,
    ) -> FolderWatch {
        let (inbox, messages) = Listener::channel();
        let stopped = Arc::clone(&messages.stopped);
        let events = inbox.clone();
        // Keep the error callback on this thread until the worker exists.
        let (send_callback, callback) = mpsc::channel();
        let worker = thread::Builder::new()
            .name("library-watch".into())
            .spawn(move || {
                let Ok(cannot_watch) = callback.recv() else {
                    return;
                };
                keep_watching(
                    &folder,
                    settle,
                    retry,
                    &events,
                    &messages,
                    &report,
                    &cannot_watch,
                );
            });
        match worker {
            Ok(_) => {
                let _ = send_callback.send(cannot_watch);
            }
            Err(error) => cannot_watch(error.to_string()),
        }
        FolderWatch { inbox, stopped }
    }
}

fn watch_config() -> Config {
    // The scanner accepts a linked root but skips linked subfolders.
    // On inotify an alias can otherwise take the real folder's place
    // as the single reporting path for a shared directory descriptor.
    Config::default()
        .with_follow_symlinks(false)
        .with_event_kinds(
            EventKindMask::CREATE
                | EventKindMask::REMOVE
                | EventKindMask::MODIFY_NAME
                | EventKindMask::MODIFY_DATA,
        )
}

/// The watch's thread: sets the watch up, follows it, and sets it up again when it stops
/// working, until told to stop.
fn keep_watching(
    folder: &Path,
    settle: Duration,
    retry: Duration,
    events: &Sender<Message>,
    messages: &Listener,
    report: &impl Fn(Left),
    cannot_watch: &impl Fn(String),
) {
    // The initial path check and native registration run independently. A final
    // check after registration closes the gap even with startup scanning off.
    let mut first_registration = true;
    let mut lost_track = false;
    let mut said_cannot = false;
    let mut check_after_recovery = false;
    while !messages.stopped() {
        if !is_there(folder) {
            // An unplugged drive, a share that is away: the scans say so. Once it is back,
            // anything may have left.
            lost_track = true;
        } else if !messages.stopped() {
            // Some shares leave a watch attached to the old directory without
            // reporting a removal when the mount at this path is replaced.
            let watched_root = crate::Core::media_identity::root_id(folder);
            if messages.stopped() {
                return;
            }
            let registration = Arc::new(());
            let watcher = RecommendedWatcher::new(
                WatchEvents::new(events, &registration, folder),
                watch_config(),
            )
            .and_then(|mut watcher| {
                watcher.watch(folder, RecursiveMode::Recursive)?;
                Ok(watcher)
            });
            if messages.stopped() {
                drop(registration);
                return;
            }
            match watcher {
                Ok(watcher) => {
                    let check_after = if std::mem::take(&mut lost_track) {
                        report(Left::Anything);
                        None
                    } else {
                        if first_registration {
                            report(Left::Ready);
                        }
                        check_after_recovery.then_some(retry)
                    };
                    first_registration = false;
                    check_after_recovery = false;
                    let since = Instant::now();
                    let followed = follow(
                        folder,
                        watched_root.as_deref(),
                        settle,
                        retry,
                        check_after,
                        messages,
                        report,
                    );
                    drop(registration);
                    drop(watcher);
                    if messages.stopped() {
                        return;
                    }
                    if followed == Followed::Rebuild {
                        // Discard old notifications, reattach now and
                        // check once the replacement covers the whole tree.
                        if messages.rx.try_iter().any(|m| matches!(m, Message::Stop)) {
                            return;
                        }
                        lost_track = true;
                        continue;
                    }
                    let Followed::Lost(error) = followed else {
                        return;
                    };
                    let worked_a_while = since.elapsed() >= retry;
                    if worked_a_while {
                        said_cannot = false;
                    }
                    match error {
                        // It failed as soon as it was set up, the folder still there: it cannot
                        // really be watched. Wait for the replacement watch to stay up
                        // before checking for removals missed during the outage.
                        Some(reason) if !worked_a_while && is_there(folder) => {
                            check_after_recovery = true;
                            if !said_cannot && !messages.stopped() {
                                said_cannot = true;
                                cannot_watch(reason);
                            }
                        }
                        // The folder went (deleted, or gone with its drive), or a watch that
                        // worked a while stopped: what changes until the next one works is not
                        // seen.
                        _ => lost_track = true,
                    }
                }
                Err(err) => {
                    // A folder that is there and cannot be watched is said only here.
                    if !said_cannot && is_there(folder) && !messages.stopped() {
                        said_cannot = true;
                        cannot_watch(reason(&err));
                    }
                    lost_track = true;
                }
            }
        }
        // Wait before trying again, unless told to stop. Events of the watch just dropped are
        // let go: what left while it was being lost is covered by `Left::Anything`.
        loop {
            match messages.rx.recv_timeout(retry) {
                Ok(Message::Stop) | Err(RecvTimeoutError::Disconnected) => return,
                Ok(Message::Event(_) | Message::Pending(_)) => continue,
                Err(RecvTimeoutError::Timeout) => break,
            }
        }
    }
}

/// Whether the folder is there to watch: not when it went with its drive, nor when its drive
/// is not mounted where `/etc/fstab` mounts it (Linux), which leaves the empty folder the drive
/// mounts on, where a watch would see nothing of the drive once it is back.
fn is_there(folder: &Path) -> bool {
    folder.is_dir() && !awaits_drive(folder, &unmounted_mount_points())
}

/// A recursive watch set up while a nested drive is offline attaches to
/// the empty mount point. It cannot see the files on the returning drive.
fn offline_children(folder: &Path, mut missing: Vec<PathBuf>) -> BTreeSet<PathBuf> {
    if missing.is_empty() {
        return BTreeSet::new();
    }
    let Ok(root) = folder.canonicalize() else {
        return BTreeSet::new();
    };
    missing.retain(|path| path != &root && path.starts_with(&root));
    missing.into_iter().collect()
}

#[derive(Debug, PartialEq, Eq)]
enum Followed {
    /// The watch was dropped.
    Stopped,
    /// The folder is available, but the existing registration cannot be trusted.
    Rebuild,
    /// The watch stopped working: the system reported an error about the folder (the reason),
    /// or the folder itself went away.
    Lost(Option<String>),
}

/// Bound both a single burst and the paths reported over a long scan.
/// Once the paths are unknown, later batches cannot narrow the check.
#[derive(Default)]
pub(crate) struct WatchPaths {
    paths: BTreeSet<PathBuf>,
    all: bool,
}

impl WatchPaths {
    /// A replacement check must also cover the cancelled worker's paths.
    /// Keep the same bound and full-check marker as a single watch burst.
    pub(crate) fn combine(active: &[PathBuf], arrivals: &[PathBuf]) -> Vec<PathBuf> {
        let mut pending = Self::default();
        pending.extend(active.iter().cloned());
        pending.extend(arrivals.iter().cloned());
        pending.into_scope().unwrap_or_default()
    }

    pub(crate) fn record(&mut self, event: &Left) {
        match event {
            Left::Paths(paths) | Left::Arrivals(paths) => self.extend(paths.iter().cloned()),
            Left::Ready | Left::Anything => self.extend(std::iter::empty()),
        }
    }

    fn extend(&mut self, paths: impl ExactSizeIterator<Item = PathBuf>) {
        if self.all {
            return;
        }
        self.all = paths.len() == 0;
        for path in paths {
            self.paths.insert(path);
            if self.paths.len() > MAX_BATCH {
                self.all = true;
                break;
            }
        }
        if self.all {
            self.paths.clear();
        }
    }

    /// None skips the check. An empty list checks all known files.
    pub(crate) fn into_scope(self) -> Option<Vec<PathBuf>> {
        (self.all || !self.paths.is_empty()).then(|| self.paths.into_iter().collect())
    }
}

/// Keep arrivals independent so a stream of creations neither postpones a deletion
/// nor turns an overflow of new names into a full library rescan.
struct Arrivals {
    first: Instant,
    deadline: Instant,
    paths: WatchPaths,
}

impl Arrivals {
    fn new(now: Instant) -> Self {
        Self {
            first: now,
            deadline: now,
            paths: WatchPaths::default(),
        }
    }

    fn extend(&mut self, now: Instant, settle: Duration, paths: Vec<PathBuf>) {
        self.deadline = (now + settle).min(self.first + settle * 4);
        self.paths.extend(paths.into_iter());
    }

    fn report(self) -> Left {
        Left::Arrivals(self.paths.into_scope().unwrap_or_default())
    }
}

/// Follows a working watch: gathers what leaves the folder, and reports it once `settle` has
/// passed without another change.
fn follow(
    folder: &Path,
    watched_root: Option<&str>,
    settle: Duration,
    retry: Duration,
    check_after: Option<Duration>,
    messages: &Listener,
    report: &impl Fn(Left),
) -> Followed {
    let mut left: BTreeSet<PathBuf> = BTreeSet::new();
    let mut arrivals: Option<Arrivals> = None;
    let started = Instant::now();
    let mut recovering = check_after.is_some();
    let mut anything = recovering;
    let mut rebuild = false;
    let mut deadline = check_after.map(|wait| started + wait);
    let mut first_event: Option<Instant> = None;
    if messages.stopped() {
        return Followed::Stopped;
    }
    let offline = offline_children(folder, unmounted_mount_points());
    let mut next_probe = started + retry;
    let mut buffered = Vec::new().into_iter();
    loop {
        if messages.stopped() {
            return Followed::Stopped;
        }
        if Instant::now() >= next_probe {
            let missing = unmounted_mount_points();
            if messages.stopped() {
                return Followed::Stopped;
            }
            if !folder.is_dir()
                || awaits_drive(folder, &missing)
                || offline_children(folder, missing) != offline
            {
                return Followed::Lost(None);
            }
            // A share may start sending notifications before it can supply
            // an identity. A later probe cannot tell whether that first
            // registration still points at this folder. Reattach once, then
            // compare identities normally. Shares that never supply an ID
            // continue to rely on their native notifications.
            if messages.stopped() {
                return Followed::Stopped;
            }
            let current = crate::Core::media_identity::root_id(folder);
            if messages.stopped() {
                return Followed::Stopped;
            }
            if current.as_deref() != watched_root {
                return if watched_root.is_none() {
                    Followed::Rebuild
                } else {
                    Followed::Lost(None)
                };
            }
            next_probe = Instant::now() + retry;
        }
        let now = Instant::now();
        if deadline.is_some_and(|until| now >= until) {
            if rebuild {
                return Followed::Rebuild;
            }
            report(if std::mem::take(&mut anything) {
                left.clear();
                Left::Anything
            } else {
                Left::Paths(std::mem::take(&mut left).into_iter().collect())
            });
            deadline = None;
            recovering = false;
            first_event = None;
            continue;
        }
        if let Some(batch) = arrivals.take_if(|batch| now >= batch.deadline) {
            report(batch.report());
            continue;
        }
        let mut until = deadline.map_or(next_probe, |due| due.min(next_probe));
        if let Some(batch) = &arrivals {
            until = until.min(batch.deadline);
        }
        let change = if let Some(change) = buffered.next() {
            change
        } else {
            match messages
                .rx
                .recv_timeout(until.saturating_duration_since(now))
            {
                Ok(Message::Stop) | Err(RecvTimeoutError::Disconnected) => {
                    return Followed::Stopped;
                }
                Err(RecvTimeoutError::Timeout) => continue,
                Ok(Message::Pending(queue)) => {
                    // Swap before processing. The callback never waits for a probe,
                    // a path comparison, the settling delay or a UI notification.
                    let pending = std::mem::take(&mut *queue.lock().unwrap());
                    buffered = pending.into_changes().into_iter();
                    continue;
                }
                Ok(Message::Event(event)) => {
                    let Some(change) = Change::from_event(folder, event) else {
                        continue;
                    };
                    change
                }
            }
        };
        let paths = match change {
            Change::Lost(error) => return Followed::Lost(error),
            Change::Arrivals(paths) => {
                if !anything {
                    let now = Instant::now();
                    arrivals
                        .get_or_insert_with(|| Arrivals::new(now))
                        .extend(now, settle, paths);
                }
                continue;
            }
            Change::Rescan => {
                // inotify watches each directory individually. Lost create
                // or move events leave holes that a catalogue scan alone
                // cannot repair. Windows retains its recursive handle.
                rebuild = cfg!(any(target_os = "linux", target_os = "android"));
                Vec::new()
            }
            Change::Departures(paths) => paths,
        };
        // The recovery report covers every change during this window.
        // An early event cannot establish that the new watch is stable.
        if !recovering {
            let now = Instant::now();
            let first = *first_event.get_or_insert(now);
            deadline = Some((now + settle).min(first + settle * 4));
        }
        anything |= paths.is_empty();
        if !anything {
            for path in paths {
                left.insert(path);
                if left.len() > MAX_BATCH {
                    anything = true;
                    break;
                }
            }
        }
        if anything {
            arrivals = None;
            left.clear();
        }
    }
}

/// Whether an error is only about folders inside `folder` (one the user may not read, which
/// cannot be watched): those stay unwatched, and the watch goes on. An error about the folder
/// itself, or about nothing named, means the watch stopped.
fn only_inside(err: &notify::Error, folder: &Path) -> bool {
    // Exhaustion stops recursive registration beyond this one folder.
    // Treating it as an unreadable child leaves entire subtrees unwatched.
    !matches!(
        err.kind,
        notify::ErrorKind::MaxFilesWatch
            | notify::ErrorKind::WatchStartFailed
            | notify::ErrorKind::WatchNotFound
    ) && !err.paths.is_empty()
        && err
            .paths
            .iter()
            .all(|path| path != folder && path.starts_with(folder))
}

/// A copy can truncate and rewrite a video without ever removing its name.
/// Windows reports generic modifications, while inotify reports data changes.
/// Both use the quieter arrival batch so writes never request discovery.
fn arrival_or_write(event: &Event) -> bool {
    match event.kind {
        EventKind::Create(_) => true,
        EventKind::Modify(ModifyKind::Data(_) | ModifyKind::Any) => event
            .paths
            .iter()
            .any(|path| video_extension(path) != VideoExtension::No),
        _ => false,
    }
}

/// Renaming over a video can remove its previous contents without a separate
/// deletion event. Check both ends, including a lone destination when the
/// source is outside this library. The UI filters out uncatalogued paths.
/// An empty slice means that the affected paths are unknown.
fn affected_paths(event: &Event) -> Option<&[PathBuf]> {
    match event.kind {
        EventKind::Remove(_) | EventKind::Modify(ModifyKind::Name(_)) => Some(&event.paths),
        _ => None,
    }
}

/// Why a watch could not be set up, in words for a message.
fn reason(err: &notify::Error) -> String {
    match &err.kind {
        notify::ErrorKind::MaxFilesWatch => {
            "the system's limit on watched folders was reached".to_string()
        }
        notify::ErrorKind::Io(io) => io.to_string(),
        notify::ErrorKind::PathNotFound => "the folder was not found".to_string(),
        notify::ErrorKind::Generic(text) => text.clone(),
        _ => err.to_string(),
    }
}

/// Whether a catalogued video is among what left `folder`: a key (a file's path below the
/// library's folder, its parts joined with `/`) that is a path that left, or lies under one.
/// The folder itself leaving is not counted (an unplugged drive takes nothing out: the next scan
/// finds the folder missing and changes nothing). Letter case is ignored on Windows, whose file
/// names ignore it.
pub fn any_catalogued<'a>(
    folder: &Path,
    left: &[PathBuf],
    keys: impl IntoIterator<Item = &'a String>,
) -> bool {
    if left.is_empty() {
        return false;
    }
    let includes = path_filter(folder, left);
    crate::Core::parallel::any(keys.into_iter(), 256, |key| includes(key))
}

/// Match exact keys or their parent folders with the native filename rules.
pub(crate) fn path_filter(folder: &Path, left: &[PathBuf]) -> impl Fn(&str) -> bool + use<> {
    let mut inside = HashSet::<String>::with_capacity(left.len());
    crate::Core::parallel::select(
        left.iter(),
        128,
        |path| key_inside(folder, path),
        |path| {
            inside.insert(path);
        },
    );
    // Most events concern one file or folder. A component-boundary check
    // avoids hashing every ancestor of every catalogue entry for that case.
    let single = (inside.len() == 1).then(|| inside.drain().next().unwrap());
    move |key| {
        if let Some(path) = &single {
            if cfg!(windows) && key.is_ascii() {
                return key
                    .get(..path.len())
                    .is_some_and(|prefix| prefix.eq_ignore_ascii_case(path))
                    && matches!(key.as_bytes().get(path.len()), None | Some(b'/'));
            }
            return folded(key)
                .strip_prefix(path.as_str())
                .is_some_and(|tail| tail.is_empty() || tail.starts_with('/'));
        }
        if inside.is_empty() {
            return false;
        }
        let key = folded(key);
        inside.contains(key.as_ref())
            || key
                .match_indices('/')
                .any(|(end, _)| inside.contains(&key[..end]))
    }
}

/// `path` as a key below `folder` (its parts joined with `/`, letter case folded on Windows);
/// `None` for `folder` itself and for a path outside it.
fn key_inside(folder: &Path, path: &Path) -> Option<String> {
    let mut parts = path.components();
    for part in folder.components() {
        let observed = parts.next()?.as_os_str();
        if part.as_os_str() != observed
            && folded(&part.as_os_str().to_string_lossy()) != folded(&observed.to_string_lossy())
        {
            return None;
        }
    }
    let mut key = String::new();
    for part in parts {
        let Component::Normal(name) = part else {
            return None;
        };
        if !key.is_empty() {
            key.push('/');
        }
        key.push_str(&folded(name.to_str()?));
    }
    (!key.is_empty()).then_some(key)
}

/// A name as file names compare: letter case ignored on Windows.
fn folded(name: &str) -> Cow<'_, str> {
    if cfg!(windows) && (!name.is_ascii() || name.bytes().any(|b| b.is_ascii_uppercase())) {
        Cow::Owned(name.to_lowercase())
    } else {
        Cow::Borrowed(name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Core::media_identity;
    use notify::event::RenameMode;
    use std::fs;
    use std::sync::mpsc::channel;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn scratch_dir(name: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "kinochest-watch-{name}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn keys(list: &[&str]) -> Vec<String> {
        list.iter().map(|key| key.to_string()).collect()
    }

    #[test]
    fn catalogued_videos_are_found_at_and_under_what_left() {
        let folder = PathBuf::from("/media/Videos");
        let catalog = keys(&[
            "Arrival (2016)/Arrival.2016.mkv",
            "Breaking Bad/Season 01/S01E01.mkv",
            "Breaking Bad/Season 01/S01E02.mkv",
            "Up.2009.mkv",
        ]);
        let check = |left: &[&str]| {
            let left: Vec<PathBuf> = left.iter().map(PathBuf::from).collect();
            any_catalogued(&folder, &left, &catalog)
        };
        // A file, its folder, and a folder two levels up.
        assert!(check(&["/media/Videos/Up.2009.mkv"]));
        assert!(check(&["/media/Videos/Arrival (2016)"]));
        assert!(check(&["/media/Videos/Breaking Bad"]));
        // What is not catalogued, or only begins like a catalogued name.
        assert!(!check(&["/media/Videos/Arrival (2016)/Arrival.2016.srt"]));
        assert!(!check(&["/media/Videos/Up.2009.mkv.part"]));
        assert!(!check(&["/media/Videos/Breaking"]));
        assert!(!check(&["/media/Videos/Breaking Bad/Season 0"]));
        // The library's folder itself, and paths outside it.
        assert!(!check(&["/media/Videos"]));
        assert!(!check(&["/media/Other/Up.2009.mkv"]));
        assert!(!check(&["/media"]));
        assert!(!check(&[]));
    }

    #[test]
    fn individual_changes_and_large_bursts_use_the_same_filename_boundaries() {
        crate::Core::resources::worker_limit();
        let folder = Path::new("/media/Library");
        let season = folder.join("Shows/Été/Season 1");
        let large: Vec<_> = (0..MAX_BATCH - 2)
            .map(|n| folder.join(format!("Other/{n:05}")))
            .chain([season.clone(), folder.join("Movies/Film.mkv")])
            .collect();
        let burst = path_filter(folder, &large);
        let one = path_filter(folder, std::slice::from_ref(&season));
        let duplicate = path_filter(folder, &[season.clone(), season]);
        for (key, expected) in [
            ("Shows/Été/Season 1", true),
            ("Shows/Été/Season 1/Next.mkv", true),
            ("Shows/Été/Season 10/Next.mkv", false),
            ("Shows/Été/Season 1.mkv", false),
            ("Shows/Été", false),
            ("shows/été/season 1/Next.mkv", cfg!(windows)),
        ] {
            assert_eq!(one(key), expected);
            assert_eq!(duplicate(key), expected);
            assert_eq!(burst(key), expected);
        }
        let film = path_filter(folder, &[folder.join("Movies/Film.mkv")]);
        for (key, expected) in [
            ("movies/film.mkv", cfg!(windows)),
            ("Movies/Film.mkv", true),
            ("Movies/Film.mkv.part", false),
            ("Movies/Film.mk", false),
        ] {
            assert_eq!(film(key), expected);
            assert_eq!(burst(key), expected);
        }
        let ignored = path_filter(folder, &[folder.into(), folder.join("../Library/Shows")]);
        assert!(!ignored("Shows/Été/Season 1/Next.mkv"));
    }

    #[test]
    fn watch_lookup_stays_lazy_for_early_hits_and_finds_late_missing_files() {
        crate::Core::resources::worker_limit();
        let folder = Path::new("/media/Library");
        let event = [folder.join("Show/Season 2"), folder.join("Film.mkv")];
        let hit = "Show/Season 2/Next.mkv".to_owned();
        let early = std::iter::once(&hit).chain(std::iter::from_fn(|| {
            panic!("an early match should finish the lookup");
        }));
        assert!(any_catalogued(folder, &event, early));
        let miss = "Show/Season 22/Next.mkv".to_owned();
        let misses = std::iter::repeat_n(&miss, 2 * crate::Core::parallel::ROW_BATCH + 111);
        assert!(!any_catalogued(folder, &event, misses.clone()));
        assert!(any_catalogued(folder, &event, misses.chain([&hit])));
    }

    #[test]
    fn letter_case_counts_only_where_file_names_keep_it() {
        let folder = PathBuf::from("/media/Videos");
        let catalog = keys(&["Up.2009.mkv"]);
        let left = vec![PathBuf::from("/media/videos/UP.2009.MKV")];
        assert_eq!(any_catalogued(&folder, &left, &catalog), cfg!(windows));
    }

    #[test]
    fn hidden_extras_trigger_a_watch_rescan_on_rename_or_reconnect() {
        let root = Path::new("/library");
        let visible = keys(&["Films/Other.mkv"]);
        let hidden = keys(&["Films/Movie-sample.mkv", "Show/Extras/Trailer.mkv"]);
        let check = |event: Left| event.affects_catalogue(root, visible.iter(), hidden.iter());
        let paths =
            |names: &[&str]| Left::Paths(names.iter().map(|name| root.join(name)).collect());

        assert!(check(paths(&["Films/Movie-sample.mkv", "Films/Movie.mkv"])));
        assert!(check(paths(&["Films/Movie-sample.mkv"])));
        assert!(check(paths(&["Show/Extras"])));
        assert!(check(paths(&["Films/Other.mkv"])));
        assert!(!check(paths(&["Films/New.mkv", "Show/Extras2"])));
        assert!(!check(Left::Paths(vec![root.to_path_buf()])));
        assert!(Left::Anything.affects_catalogue(root, std::iter::empty(), hidden.iter()));
        assert!(Left::Anything.affects_catalogue(root, visible.iter(), std::iter::empty()));
        assert!(!Left::Anything.affects_catalogue(root, std::iter::empty(), std::iter::empty()));
    }

    #[test]
    fn removals_and_both_sides_of_a_rename_can_displace_videos() {
        use notify::event::{CreateKind, RemoveKind};
        let path = PathBuf::from("/media/Videos/Up.2009.mkv");
        let new = PathBuf::from("/media/Videos/Up (2009).mkv");
        let event = |kind| Event::new(kind).add_path(path.clone());
        let just_it = Some(std::slice::from_ref(&path));
        assert_eq!(
            affected_paths(&event(EventKind::Remove(RemoveKind::File))),
            just_it
        );
        assert_eq!(
            affected_paths(&event(EventKind::Modify(ModifyKind::Name(
                RenameMode::From
            )))),
            just_it
        );
        let both = Event::new(EventKind::Modify(ModifyKind::Name(RenameMode::Both)))
            .add_path(path.clone())
            .add_path(new);
        assert_eq!(affected_paths(&both), Some(both.paths.as_slice()));
        assert_eq!(
            affected_paths(&event(EventKind::Modify(ModifyKind::Name(RenameMode::To)))),
            just_it
        );
        assert!(affected_paths(&event(EventKind::Create(CreateKind::File))).is_none());
        assert!(affected_paths(&event(EventKind::Modify(ModifyKind::Any))).is_none());
    }

    #[test]
    fn only_video_writes_join_the_arrival_batch() {
        use notify::event::DataChange;
        for kind in [ModifyKind::Any, ModifyKind::Data(DataChange::Content)] {
            let write =
                |name: &str| Event::new(EventKind::Modify(kind)).add_path(PathBuf::from(name));
            assert!(arrival_or_write(&write("Episode.MKV")));
            assert!(!arrival_or_write(&write("Episode.mkv.part")));
            assert!(!arrival_or_write(&write("Season 01")));
            assert!(!arrival_or_write(&write("Subtitles.srt")));
        }
    }

    #[test]
    fn replacement_checks_retain_full_scope_and_bound_the_union_of_paths() {
        let known: Vec<_> = (0..MAX_BATCH)
            .map(|n| PathBuf::from(n.to_string()))
            .collect();
        assert_eq!(WatchPaths::combine(&known, &known).len(), MAX_BATCH);
        assert!(WatchPaths::combine(&known, &[PathBuf::from("another")]).is_empty());
        assert!(WatchPaths::combine(&[], &known).is_empty());
        assert!(WatchPaths::combine(&known, &[]).is_empty());
    }

    #[test]
    fn scan_checks_keep_all_watch_batches_until_merge_and_bound_their_size() {
        let root = Path::new("/library");
        let season = root.join("Show/Season 01");
        let movie = root.join("Movie.mkv");
        let write = Left::Arrivals(vec![movie.clone()]);
        assert_eq!(WatchPaths::default().into_scope(), None);
        let mut changes = WatchPaths::default();
        changes.record(&write);
        changes.record(&Left::Paths(vec![season.clone(), movie.clone()]));
        assert_eq!(changes.into_scope(), Some(vec![movie, season]));

        for event in [
            Left::Ready,
            Left::Anything,
            Left::Arrivals(vec![]),
            Left::Arrivals((0..MAX_BATCH).map(|n| root.join(n.to_string())).collect()),
        ] {
            let mut changes = WatchPaths::default();
            changes.record(&write);
            changes.record(&event);
            changes.record(&write);
            assert_eq!(changes.into_scope(), Some(vec![]));
        }
    }

    #[test]
    fn an_arrival_burst_never_turns_into_a_departure() {
        let now = Instant::now();
        let settle = Duration::from_secs(1);
        let mut batch = Arrivals::new(now);
        let item = PathBuf::from("Film.mkv");
        batch.extend(now, settle, vec![item.clone(), item.clone()]);
        batch.extend(now + settle * 3 + settle / 2, settle, vec![item.clone()]);
        assert_eq!(batch.deadline, now + settle * 4);
        assert_eq!(batch.report(), Left::Arrivals(vec![item]));
        for paths in [
            Vec::new(),
            (0..=MAX_BATCH)
                .map(|n| PathBuf::from(format!("File-{n}")))
                .collect(),
        ] {
            let mut batch = Arrivals::new(now);
            batch.extend(now, settle, paths);
            batch.extend(now, settle, vec![PathBuf::from("Last.mkv")]);
            let report = batch.report();
            assert_eq!(report, Left::Arrivals(Vec::new()));
            assert!(!report.affects_catalogue(
                Path::new("/library"),
                keys(&["Film.mkv"]).iter(),
                std::iter::empty()
            ));
        }
    }

    #[test]
    fn a_stalled_watch_bounds_pending_paths_and_wakes_again_after_each_handoff() {
        use notify::{
            EventHandler,
            event::{CreateKind, RemoveKind},
        };
        let folder = Path::new("/library");
        let (inbox, messages) = Listener::channel();
        let registration = Arc::new(());
        let mut callback = WatchEvents::new(&inbox, &registration, folder);
        let drain = || {
            let Message::Pending(queue) = messages.rx.try_recv().unwrap() else {
                panic!("expected a single pending batch");
            };
            assert!(messages.rx.try_recv().is_err());
            std::mem::take(&mut *queue.lock().unwrap()).into_changes()
        };

        // No consumer runs during this burst. Duplicates and pathless
        // events must be bounded even if they stream in indefinitely.
        let create = || Event::new(EventKind::Create(CreateKind::File));
        let remove = || Event::new(EventKind::Remove(RemoveKind::File));
        let old = folder.join("Old.mkv");
        for i in 0..2 * MAX_BATCH {
            let file = folder.join(format!("{i}.mkv"));
            callback.handle_event(Ok(create().add_path(file.clone())));
            callback.handle_event(Ok(create().add_path(file)));
        }
        callback.handle_event(Ok(remove().add_path(old.clone())));
        assert_eq!(
            drain(),
            [
                Change::Arrivals(Vec::new()),
                Change::Departures(vec![old.clone()])
            ]
        );

        for _ in 0..2 * MAX_BATCH {
            callback.handle_event(Ok(create()));
            callback.handle_event(Ok(remove()));
        }
        assert_eq!(
            drain(),
            [Change::Arrivals(Vec::new()), Change::Departures(Vec::new())]
        );
        callback.handle_event(Ok(create().add_path(old.clone())));
        assert_eq!(drain(), [Change::Arrivals(vec![old])]);
    }

    #[test]
    fn interleaved_repeats_do_not_trigger_full_library_checks() {
        let mut pending = Pending::default();
        let first = PathBuf::from("Show/First.mkv");
        let second = PathBuf::from("Show/Second.mkv");
        for i in 0..2 * MAX_BATCH {
            let name = if i % 2 == 0 { &first } else { &second };
            assert_eq!(pending.push(Change::Departures(vec![name.clone()])), i == 0);
            assert!(!pending.push(Change::Arrivals(vec![name.clone(), first.clone()])));
        }
        let names = vec![first, second];
        assert_eq!(
            pending.into_changes(),
            [Change::Departures(names.clone()), Change::Arrivals(names)]
        );
    }

    #[test]
    fn only_a_new_name_can_overflow_a_full_pending_direction() {
        let names: Vec<_> = (0..MAX_BATCH)
            .map(|index| PathBuf::from(format!("Show/{index:05}.mkv")))
            .collect();
        let mut pending = Pending::default();
        assert!(pending.push(Change::Arrivals(names.clone())));
        assert!(!pending.push(Change::Departures(names.clone())));
        assert!(!pending.push(Change::Arrivals(vec![
            names[0].clone(),
            names[MAX_BATCH - 1].clone()
        ])));
        assert!(!pending.push(Change::Departures(vec![
            names[0].clone(),
            "Show/New.mkv".into()
        ])));
        assert_eq!(
            pending.into_changes(),
            [Change::Arrivals(names), Change::Departures(Vec::new())]
        );
    }

    #[test]
    fn dropping_a_watch_while_reporting_skips_the_rest_of_the_handoff() {
        let (inbox, messages) = Listener::channel();
        let mut pending = Pending::default();
        pending.push(Change::Arrivals(vec!["New.mkv".into()]));
        pending.push(Change::Departures(vec!["Old.mkv".into()]));
        inbox
            .send(Message::Pending(Arc::new(Mutex::new(pending))))
            .unwrap();
        let watch = std::cell::RefCell::new(Some(FolderWatch {
            inbox,
            stopped: Arc::clone(&messages.stopped),
        }));
        let outcome = follow(
            Path::new("/library"),
            None,
            Duration::ZERO,
            RETRY,
            None,
            &messages,
            &|notification| {
                assert_eq!(notification, Left::Arrivals(vec!["New.mkv".into()]));
                drop(watch.borrow_mut().take().unwrap());
            },
        );
        assert_eq!(outcome, Followed::Stopped);
        assert!(watch.borrow().is_none());
        assert!(matches!(messages.rx.try_recv(), Ok(Message::Stop)));
    }

    #[test]
    fn an_oversized_arrival_keeps_an_unrelated_removal_precise() {
        use notify::{
            EventHandler,
            event::{CreateKind, RemoveKind},
        };
        let folder = Path::new("/library");
        let (inbox, messages) = Listener::channel();
        let registration = Arc::new(());
        let mut callback = WatchEvents::new(&inbox, &registration, folder);
        let mut create = Event::new(EventKind::Create(CreateKind::Folder));
        create.paths = (0..=MAX_BATCH)
            .map(|i| folder.join(i.to_string()))
            .collect();
        callback.handle_event(Ok(create));
        let old = folder.join("Old.mkv");
        callback.handle_event(Ok(
            Event::new(EventKind::Remove(RemoveKind::File)).add_path(old.clone())
        ));
        inbox.send(Message::Stop).unwrap();
        let (send, received) = channel();
        let outcome = follow(
            folder,
            None,
            Duration::ZERO,
            RETRY,
            None,
            &messages,
            &|report| send.send(report).unwrap(),
        );
        assert_eq!(outcome, Followed::Stopped);
        assert_eq!(
            received.try_iter().collect::<Vec<_>>(),
            [Left::Arrivals(Vec::new()), Left::Paths(vec![old])]
        );
    }

    #[test]
    fn losing_a_saturated_registration_still_leaves_stop_available() {
        use notify::{
            EventHandler,
            event::{Flag, RemoveKind},
        };
        let folder = Path::new("/library");
        let (inbox, messages) = Listener::channel();
        let registration = Arc::new(());
        let mut callback = WatchEvents::new(&inbox, &registration, folder);
        let remove = || Event::new(EventKind::Remove(RemoveKind::File));
        callback.handle_event(Ok(remove()));
        callback.handle_event(Ok(Event::new(EventKind::Other).set_flag(Flag::Rescan)));
        callback.handle_event(Ok(remove().add_path(folder.to_owned())));
        inbox.send(Message::Stop).unwrap();
        let outcome = follow(folder, None, SETTLE, RETRY, None, &messages, &|_| {
            panic!("report only after re-registering")
        });
        assert_eq!(outcome, Followed::Lost(None));
        assert!(matches!(messages.rx.try_recv(), Ok(Message::Stop)));
    }

    #[test]
    fn a_restored_season_and_an_unrelated_deletion_are_batched_separately() {
        use notify::{
            EventHandler,
            event::{CreateKind, RemoveKind},
        };
        let folder = Path::new("/library");
        let season = folder.join("Show/Season 01");
        let movie = folder.join("Missing.mkv");
        let (inbox, messages) = Listener::channel();
        let registration = Arc::new(());
        let mut callback = WatchEvents::new(&inbox, &registration, folder);
        let restored =
            || Event::new(EventKind::Create(CreateKind::Folder)).add_path(season.clone());
        callback.handle_event(Ok(restored()));
        callback.handle_event(Ok(
            Event::new(EventKind::Remove(RemoveKind::File)).add_path(movie.clone())
        ));
        callback.handle_event(Ok(restored()));
        let (send, reports) = channel();
        let worker = thread::spawn(move || {
            follow(
                folder,
                None,
                Duration::from_millis(50),
                RETRY,
                None,
                &messages,
                &|report| send.send(report).unwrap(),
            )
        });
        let mut burst = vec![];
        for _ in 0..2 {
            burst.push(next_report(&reports, Duration::from_secs(5)).unwrap());
        }
        inbox.send(Message::Stop).unwrap();
        assert_eq!(worker.join().unwrap(), Followed::Stopped);
        let known = keys(&["Show/Season 01/S01E01.mkv", "Missing.mkv"]);
        assert!(burst.contains(&Left::Paths(vec![movie])));
        assert!(burst.contains(&Left::Arrivals(vec![season])));
        assert_eq!(
            burst
                .iter()
                .filter(|item| item.affects_catalogue(folder, known.iter(), std::iter::empty()))
                .count(),
            1
        );
        assert!(reports.try_recv().is_err());
        drop(registration);
    }

    #[test]
    fn a_rename_over_an_existing_video_triggers_the_catalogue_filter() {
        let folder = Path::new("/library");
        let dest = folder.join("Films/Old.mkv");
        let source = folder.join("Downloads/incoming.tmp");
        let rename = |mode| Event::new(EventKind::Modify(ModifyKind::Name(mode)));
        for event in [
            rename(RenameMode::To).add_path(dest.clone()),
            rename(RenameMode::Both).add_path(source).add_path(dest),
            rename(RenameMode::To),
        ] {
            let unknown = event.paths.is_empty();
            let (inbox, messages) = Listener::channel();
            let (reports, received) = channel();
            inbox.send(Message::Event(Ok(event))).unwrap();
            inbox.send(Message::Stop).unwrap();
            let outcome = follow(
                folder,
                None,
                Duration::ZERO,
                RETRY,
                None,
                &messages,
                &|report| reports.send(report).unwrap(),
            );
            assert_eq!(outcome, Followed::Stopped);
            match received.try_recv().unwrap() {
                Left::Ready | Left::Arrivals(_) => panic!("rename treated as a creation"),
                Left::Anything => assert!(unknown),
                Left::Paths(paths) => {
                    assert!(!unknown);
                    assert!(any_catalogued(folder, &paths, &keys(&["Films/Old.mkv"])));
                    assert!(!any_catalogued(folder, &paths, &keys(&["Films/Other.mkv"])));
                }
            }
        }
    }

    // Windows and Linux select native watchers. Exercise the WalkDir-backed
    // polling implementation directly, with a complete poll between edits.
    fn poll_events(
        watcher: &notify::PollWatcher,
        received: &Receiver<notify::Result<Event>>,
    ) -> Vec<Event> {
        watcher.poll_blocking().unwrap();
        received.try_iter().map(Result::unwrap).collect()
    }

    #[test]
    fn polling_preserves_removal_types_and_catalogue_paths_below_the_root() {
        use notify::event::{CreateKind, RemoveKind};

        let root = scratch_dir("poll-removal");
        let season = root.join("Show/Season 01");
        let video = season.join("S01E01.mkv");
        fs::create_dir_all(&season).unwrap();
        let (tx, rx) = channel();
        let mut watcher =
            notify::PollWatcher::new(tx, watch_config().with_manual_polling()).unwrap();
        watcher.watch(&root, RecursiveMode::Recursive).unwrap();
        fs::write(&video, b"video").unwrap();
        let created = poll_events(&watcher, &rx);
        assert_eq!(created.len(), 1);
        assert_eq!(created[0].kind, EventKind::Create(CreateKind::File));
        assert_eq!(created[0].paths, std::slice::from_ref(&video));
        assert!(affected_paths(&created[0]).is_none());
        assert!(poll_events(&watcher, &rx).is_empty());

        fs::remove_file(&video).unwrap();
        let events = poll_events(&watcher, &rx);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].kind, EventKind::Remove(RemoveKind::File));
        assert_eq!(events[0].paths, [video]);
        let paths = affected_paths(&events[0]).unwrap();
        assert!(any_catalogued(
            &root,
            paths,
            &keys(&["Show/Season 01/S01E01.mkv"])
        ));
        fs::remove_dir(&season).unwrap();
        let events = poll_events(&watcher, &rx);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].kind, EventKind::Remove(RemoveKind::Folder));
        assert_eq!(events[0].paths, [season]);
        drop(watcher);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn polling_a_single_file_detects_same_length_content_changes() {
        use notify::event::DataChange;

        let root = scratch_dir("poll-file");
        let video = root.join("Video.mkv");
        fs::write(&video, b"old").unwrap();
        let (tx, rx) = channel();
        let config = Config::default()
            .with_manual_polling()
            .with_compare_contents(true)
            .with_event_kinds(EventKindMask::MODIFY_DATA);
        let mut watcher = notify::PollWatcher::new(tx, config).unwrap();
        watcher.watch(&video, RecursiveMode::NonRecursive).unwrap();
        fs::write(&video, b"new").unwrap();
        let events = poll_events(&watcher, &rx);
        assert_eq!(events.len(), 1);
        assert_eq!(
            events[0].kind,
            EventKind::Modify(ModifyKind::Data(DataChange::Any))
        );
        assert_eq!(events[0].paths, [video]);
        assert!(poll_events(&watcher, &rx).is_empty());
        drop(watcher);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn polling_a_disappearing_root_names_the_folder_that_is_missing() {
        let root = scratch_dir("poll-root");
        let (tx, rx) = channel();
        let mut watcher =
            notify::PollWatcher::new(tx, watch_config().with_manual_polling()).unwrap();
        watcher.watch(&root, RecursiveMode::Recursive).unwrap();
        fs::remove_dir(&root).unwrap();
        watcher.poll_blocking().unwrap();
        let error = rx
            .try_iter()
            .find_map(Result::err)
            .expect("missing root error");
        assert!(!only_inside(&error, &root));
        assert_eq!(error.paths, [root]);
        let notify::ErrorKind::Io(source) = error.kind else {
            panic!("expected an I/O error for the missing root");
        };
        assert_eq!(source.kind(), std::io::ErrorKind::NotFound);
    }

    #[cfg(unix)]
    #[test]
    fn polling_follows_the_selected_root_and_skips_nested_and_dangling_links() {
        use notify::event::{CreateKind, RemoveKind};
        use std::os::unix::fs::symlink;

        let root = scratch_dir("poll-links");
        let library = root.join("Library");
        let selected = root.join("Selected");
        let external = root.join("External");
        fs::create_dir(&library).unwrap();
        fs::create_dir(&external).unwrap();
        symlink(&library, &selected).unwrap();
        symlink(&external, library.join("Alias")).unwrap();
        let (tx, rx) = channel();
        let config = watch_config()
            .with_manual_polling()
            .with_event_kinds(EventKindMask::CREATE | EventKindMask::REMOVE);
        let mut watcher = notify::PollWatcher::new(tx, config).unwrap();
        watcher.watch(&selected, RecursiveMode::Recursive).unwrap();
        fs::write(external.join("Outside.mkv"), b"outside").unwrap();
        fs::write(library.join("Inside.mkv"), b"inside").unwrap();
        let events = poll_events(&watcher, &rx);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].kind, EventKind::Create(CreateKind::File));
        assert_eq!(events[0].paths, [selected.join("Inside.mkv")]);

        let link = selected.join("Missing");
        symlink("absent", &link).unwrap();
        let events = poll_events(&watcher, &rx);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].kind, EventKind::Create(CreateKind::Other));
        assert_eq!(events[0].paths, std::slice::from_ref(&link));
        fs::remove_file(&link).unwrap();
        let events = poll_events(&watcher, &rx);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].kind, EventKind::Remove(RemoveKind::Other));
        assert_eq!(events[0].paths, [link]);
        drop(watcher);
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_linked_library_watches_real_subfolders_and_skips_nested_links() {
        use std::os::unix::fs::symlink;

        let root = scratch_dir("linked");
        let library = root.join("Library");
        let outside = root.join("Elsewhere");
        let selected = root.join("Selected");
        fs::create_dir_all(library.join("Films")).unwrap();
        fs::create_dir(&outside).unwrap();
        symlink(&library, &selected).unwrap();
        symlink("Films", library.join("Alias")).unwrap();
        symlink(&outside, library.join("External")).unwrap();
        fs::write(library.join("Films/One.mkv"), b"video").unwrap();
        fs::write(outside.join("Other.mkv"), b"video").unwrap();

        let (events, received) = channel::<notify::Result<Event>>();
        let mut watcher = RecommendedWatcher::new(events, watch_config()).unwrap();
        watcher.watch(&selected, RecursiveMode::Recursive).unwrap();
        // inotify reports these in order. Only the real library path
        // belongs in the catalogue, even if the root itself is a link.
        fs::remove_file(outside.join("Other.mkv")).unwrap();
        fs::remove_file(library.join("Films/One.mkv")).unwrap();
        let event = received
            .recv_timeout(Duration::from_secs(5))
            .unwrap()
            .unwrap();
        assert_eq!(event.paths, vec![selected.join("Films/One.mkv")]);
        drop(watcher);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_notification_overflow_rebuilds_per_directory_watches_before_reporting() {
        let (inbox, messages) = Listener::channel();
        let registration = Arc::new(());
        let mut callback = WatchEvents::new(&inbox, &registration, Path::new("/library"));
        // A pathless write should never enter the queue. A backend's
        // otherwise unclassified overflow marker must always get through.
        use notify::EventHandler;
        callback.handle_event(Ok(Event::new(EventKind::Modify(ModifyKind::Any))));
        assert!(messages.rx.try_recv().is_err());
        callback.handle_event(Ok(
            Event::new(EventKind::Other).set_flag(notify::event::Flag::Rescan)
        ));
        inbox.send(Message::Stop).unwrap();
        let (reports, received) = channel();
        let outcome = follow(
            Path::new("/library"),
            None,
            Duration::ZERO,
            RETRY,
            None,
            &messages,
            &|report| reports.send(report).unwrap(),
        );
        if cfg!(any(target_os = "linux", target_os = "android")) {
            assert_eq!(outcome, Followed::Rebuild);
            assert!(received.try_recv().is_err());
        } else {
            assert_eq!(outcome, Followed::Stopped);
            assert_eq!(received.try_recv().unwrap(), Left::Anything);
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_burst_of_overflows_rearms_once_and_keeps_watching_nested_files() {
        let root = scratch_dir("overflow");
        let file = root.join("Show/Season/One.mkv");
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, b"video").unwrap();
        let (send, reports) = channel();
        let watch = FolderWatch::start_timed(
            root.clone(),
            Duration::from_millis(100),
            RETRY,
            move |report| send.send(report).unwrap(),
            |reason| panic!("watch failed: {reason}"),
        );
        assert_eq!(
            next_report(&reports, Duration::from_secs(5)),
            Some(Left::Ready)
        );
        for _ in 0..2 {
            let overflow = Event::new(EventKind::Other).set_flag(notify::event::Flag::Rescan);
            watch.inbox.send(Message::Event(Ok(overflow))).unwrap();
        }
        let timeout = Duration::from_secs(5);
        assert_eq!(next_report(&reports, timeout), Some(Left::Anything));
        fs::remove_file(&file).unwrap();
        assert_eq!(
            next_report(&reports, timeout),
            Some(Left::Paths(vec![file]))
        );
        drop(watch);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn unexpected_backend_shutdown_is_detected_even_with_the_control_channel_open() {
        let (inbox, messages) = Listener::channel();
        let registration = Arc::new(());
        let source = || WatchEvents::new(&inbox, &registration, Path::new("/library"));
        let old = source();
        drop(source());
        inbox.send(Message::Stop).unwrap();
        let outcome = follow(
            Path::new("/library"),
            None,
            SETTLE,
            RETRY,
            None,
            &messages,
            &|_| panic!("the watch has not recovered"),
        );
        assert!(matches!(outcome, Followed::Lost(Some(_))));
        assert!(matches!(messages.rx.try_recv(), Ok(Message::Stop)));
        drop(registration);
        drop(old);
        assert!(messages.rx.try_recv().is_err());
    }

    #[test]
    fn a_nested_unmount_or_exhausted_watch_limit_requires_reregistration() {
        let folder = Path::new("/library");
        let child = folder.join("Volume");
        let unmount = Event::new(EventKind::Remove(notify::event::RemoveKind::Other))
            .add_path(child.clone())
            .set_info("unmount");
        let limit = notify::Error::new(notify::ErrorKind::MaxFilesWatch).add_path(child);
        for event in [Ok(unmount), Err(limit)] {
            let (inbox, messages) = Listener::channel();
            inbox.send(Message::Event(event)).unwrap();
            inbox.send(Message::Stop).unwrap();
            let outcome = follow(folder, None, SETTLE, RETRY, None, &messages, &|_| {
                panic!("the watch has not recovered")
            });
            assert!(matches!(outcome, Followed::Lost(_)));
        }
    }

    #[test]
    fn only_nested_mounts_change_the_recursive_watch_when_a_drive_returns() {
        let folder = scratch_dir("child-mount");
        let root = folder.canonicalize().unwrap();
        let outside = root.with_file_name("other");
        let volume = root.join("Volume");
        let unavailable = offline_children(&folder, vec![outside.clone(), volume.clone()]);
        assert_eq!(unavailable, BTreeSet::from([volume]));
        let returned = offline_children(&folder, vec![outside]);
        assert!(returned.is_empty());
        assert_ne!(unavailable, returned);
        fs::remove_dir_all(folder).unwrap();
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn recovering_a_drive_identity_rearms_a_watch_started_without_one() {
        let root = scratch_dir("identity-recovered");
        let folder = root.join("Library");
        fs::create_dir(&folder).unwrap();
        // The share supplied no ID at registration. Replace its directory
        // without sending an event, then let the first probe see an ID.
        fs::rename(&folder, root.join("Previous")).unwrap();
        fs::create_dir(&folder).unwrap();
        assert!(media_identity::root_id(&folder).is_some());
        let (inbox, messages) = Listener::channel();
        let (send, outcome) = channel();
        let worker = thread::spawn(move || {
            let result = follow(
                &folder,
                None,
                SETTLE,
                Duration::from_millis(20),
                None,
                &messages,
                &|_| panic!("rescan only after reattaching the watch"),
            );
            let _ = send.send(result);
        });
        let result = outcome.recv_timeout(Duration::from_secs(2));
        drop(inbox);
        worker.join().unwrap();
        fs::remove_dir_all(root).unwrap();
        assert_eq!(result.unwrap(), Followed::Rebuild);
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn a_silent_watch_detects_a_missing_or_replaced_root() {
        let root = scratch_dir("silent");
        let folder = root.join("Library");
        fs::create_dir(&folder).unwrap();
        let identity = media_identity::root_id(&folder).unwrap();
        fs::rename(&folder, root.join("Previous")).unwrap();
        for replaced in [false, true] {
            if replaced {
                fs::create_dir(&folder).unwrap();
            }
            // No file system notification is sent. The old handle could still
            // be live even while the original pathname names another directory.
            let (inbox, messages) = Listener::channel();
            let (send, outcome) = channel();
            let watched = folder.clone();
            let old = identity.clone();
            let worker = thread::spawn(move || {
                let result = follow(
                    &watched,
                    Some(&old),
                    Duration::from_millis(50),
                    Duration::from_millis(20),
                    None,
                    &messages,
                    &|_| panic!("wait for a working watch before rescanning"),
                );
                let _ = send.send(result);
            });
            let result = outcome.recv_timeout(Duration::from_secs(3));
            drop(inbox);
            worker.join().unwrap();
            assert_eq!(result.unwrap(), Followed::Lost(None));
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_watched_folder_that_goes_and_comes_back_is_rescanned_once() {
        let root = scratch_dir("comes-back");
        let folder = root.join("Videos");
        fs::create_dir_all(&folder).unwrap();
        let (sender, reports) = channel();
        let watch = FolderWatch::start_timed(
            folder.clone(),
            Duration::from_millis(200),
            Duration::from_millis(300),
            move |left| {
                let _ = sender.send(left);
            },
            |reason| panic!("the folder cannot be watched: {reason}"),
        );
        assert_eq!(
            next_report(&reports, Duration::from_secs(5)),
            Some(Left::Ready)
        );
        // The folder goes (its drive unplugged, say): nothing is reported while it is away.
        fs::rename(&folder, root.join("Away")).unwrap();
        assert_eq!(next_report(&reports, Duration::from_millis(900)), None);
        // It comes back: anything may have left meanwhile, once.
        fs::rename(root.join("Away"), &folder).unwrap();
        assert_eq!(
            next_report(&reports, Duration::from_secs(10)),
            Some(Left::Anything)
        );
        assert_eq!(next_report(&reports, Duration::from_millis(900)), None);
        drop(watch);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_folder_inside_that_cannot_be_watched_does_not_stop_the_watch() {
        let folder = PathBuf::from("/media/Videos");
        let about = |path: Option<&str>| {
            let err = notify::Error::generic("permission denied");
            match path {
                Some(path) => err.add_path(PathBuf::from(path)),
                None => err,
            }
        };
        // `lost+found` at a drive's root, which only the system may read.
        assert!(only_inside(
            &about(Some("/media/Videos/lost+found")),
            &folder
        ));
        // The folder itself, a folder outside it, or nothing named: the watch stopped.
        assert!(!only_inside(&about(Some("/media/Videos")), &folder));
        assert!(!only_inside(&about(Some("/media/Other")), &folder));
        assert!(!only_inside(&about(None), &folder));
    }

    #[test]
    fn events_during_recovery_wait_for_a_stable_watch() {
        let root = scratch_dir("recovering");
        let (inbox, messages) = Listener::channel();
        let removal = Event::new(EventKind::Remove(notify::event::RemoveKind::File))
            .add_path(root.join("Old.mkv"));
        inbox.send(Message::Event(Ok(removal))).unwrap();
        let error = notify::Error::generic("watch lost").add_path(root.clone());
        inbox.send(Message::Event(Err(error))).unwrap();
        let retry = Duration::from_secs(30);
        // Even with a zero settling time, this watch failed before recovery.
        let outcome = follow(
            &root,
            None,
            Duration::ZERO,
            retry,
            Some(retry),
            &messages,
            &|_| panic!("reported changes before the watch recovered"),
        );
        assert!(matches!(outcome, Followed::Lost(Some(_))));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_watch_that_fails_as_soon_as_it_is_set_up_is_said_once_and_not_rescanned() {
        let root = scratch_dir("fails");
        let folder = root.join("Videos");
        fs::create_dir_all(folder.join("Up (2009)")).unwrap();
        fs::write(folder.join("Up (2009)/Up.2009.mkv"), b"video").unwrap();
        let (sender, reports) = channel();
        let (said, sayings) = channel();
        let watch = FolderWatch::start_timed(
            folder.clone(),
            Duration::from_millis(200),
            Duration::from_secs(2),
            move |left| {
                let _ = sender.send(left);
            },
            move |reason| {
                let _ = said.send(reason);
            },
        );
        assert_eq!(
            next_report(&reports, Duration::from_secs(5)),
            Some(Left::Ready)
        );
        // What the system says when it stops watching, sent as the watch would send it.
        let fails = |path: &Path| {
            let error = notify::Error::generic("the share stopped answering");
            let _ = watch
                .inbox
                .send(Message::Event(Err(error.add_path(path.to_path_buf()))));
        };

        // A folder inside cannot be watched: the rest still is.
        fails(&folder.join("Up (2009)"));
        fs::remove_file(folder.join("Up (2009)/Up.2009.mkv")).unwrap();
        assert_eq!(
            next_report(&reports, Duration::from_secs(10)),
            Some(Left::Paths(vec![folder.join("Up (2009)/Up.2009.mkv")]))
        );
        assert!(sayings.try_recv().is_err());

        // The folder's own watch fails at once: said, and set up again with no rescan.
        fails(&folder);
        let reason = sayings.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(reason.contains("the share stopped answering"), "{reason}");
        assert_eq!(next_report(&reports, Duration::from_millis(2600)), None);
        // Again: not said twice.
        fails(&folder);
        assert!(sayings.recv_timeout(Duration::from_millis(2600)).is_err());
        assert_eq!(next_report(&reports, Duration::from_millis(600)), None);

        drop(watch);
        let _ = fs::remove_dir_all(&root);
    }

    /// Waits for the watch's next report, for at most `within`.
    fn next_report(reports: &Receiver<Left>, within: Duration) -> Option<Left> {
        reports.recv_timeout(within).ok()
    }

    #[test]
    fn overwriting_a_video_in_place_rechecks_its_identity_without_discovery() {
        use std::sync::atomic::AtomicBool;
        let root = scratch_dir("overwrite");
        let key = "Episode.S01E02.mkv";
        let video = root.join(key);
        let notes = root.join("notes.txt");
        fs::write(&video, b"original").unwrap();
        fs::write(&notes, b"notes").unwrap();
        let old = crate::Core::scanner::compute_fingerprint(&video).unwrap();
        let identity = media_identity::root_id(&root).unwrap();
        let (sender, reports) = channel();
        let watch = FolderWatch::start_timed(
            root.clone(),
            Duration::from_millis(150),
            RETRY,
            move |report| {
                let _ = sender.send(report);
            },
            |reason| panic!("the folder cannot be watched: {reason}"),
        );
        assert_eq!(
            next_report(&reports, Duration::from_secs(5)),
            Some(Left::Ready)
        );
        fs::write(&notes, b"updated notes").unwrap();
        fs::write(&video, b"different episode").unwrap();
        let report = next_report(&reports, Duration::from_secs(5)).unwrap();
        assert_eq!(report, Left::Arrivals(vec![video]));
        assert!(!report.affects_catalogue(&root, keys(&[key]).iter(), std::iter::empty()));
        let changes = crate::Core::scanner::check_video_paths(
            &root,
            &identity,
            vec![(key.to_string(), old, false)],
            &AtomicBool::new(false),
        );
        assert_eq!(changes, [(key.to_string(), old, true)]);
        drop(watch);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_deleted_file_and_a_folder_moved_out_are_reported_once_a_burst_settles() {
        let root = scratch_dir("burst");
        let folder = root.join("Videos");
        fs::create_dir_all(folder.join("Show/Season 01")).unwrap();
        for name in ["E01.mkv", "E02.mkv", "E03.mkv"] {
            fs::write(folder.join("Show/Season 01").join(name), b"video").unwrap();
        }
        fs::write(folder.join("Up.2009.mkv"), b"video").unwrap();
        let (sender, reports) = channel();
        let watch = FolderWatch::start_timed(
            folder.clone(),
            Duration::from_millis(300),
            Duration::from_secs(60),
            move |left| {
                let _ = sender.send(left);
            },
            |reason| panic!("the folder cannot be watched: {reason}"),
        );
        assert_eq!(
            next_report(&reports, Duration::from_secs(5)),
            Some(Left::Ready)
        );

        fs::remove_file(folder.join("Up.2009.mkv")).unwrap();
        fs::remove_file(folder.join("Show/Season 01/E01.mkv")).unwrap();
        let Some(Left::Paths(paths)) = next_report(&reports, Duration::from_secs(10)) else {
            panic!("no report of the deleted files");
        };
        assert!(paths.contains(&folder.join("Up.2009.mkv")), "{paths:?}");
        assert!(
            paths.contains(&folder.join("Show/Season 01/E01.mkv")),
            "{paths:?}"
        );
        assert_eq!(
            next_report(&reports, Duration::from_millis(600)),
            None,
            "one report for the burst"
        );

        // A folder moved out of the library (as into the Trash).
        fs::rename(folder.join("Show"), root.join("Show")).unwrap();
        let Some(Left::Paths(paths)) = next_report(&reports, Duration::from_secs(10)) else {
            panic!("no report of the folder moved out");
        };
        assert_eq!(paths, vec![folder.join("Show")]);

        // Incoming files cannot request a scan.
        fs::write(folder.join("New.2024.mkv"), b"video").unwrap();
        let incoming = next_report(&reports, Duration::from_secs(5)).unwrap();
        assert_eq!(incoming, Left::Arrivals(vec![folder.join("New.2024.mkv")]));
        let known = keys(&["New.2024.mkv"]);
        assert!(!incoming.affects_catalogue(&folder, known.iter(), std::iter::empty()));

        // inotify only reports the destination for an incoming rename.
        // The existing file it replaces receives no separate deletion.
        #[cfg(target_os = "linux")]
        {
            let source = root.join("download.tmp");
            fs::write(&source, b"replacement video").unwrap();
            fs::rename(source, folder.join("New.2024.mkv")).unwrap();
            let Some(Left::Paths(paths)) = next_report(&reports, Duration::from_secs(10)) else {
                panic!("no report for the replaced video");
            };
            assert!(any_catalogued(&folder, &paths, &keys(&["New.2024.mkv"])));
        }

        drop(watch);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_folder_that_comes_back_is_watched_again_and_anything_may_have_left() {
        let root = scratch_dir("again");
        let folder = root.join("Videos");
        let (sender, reports) = channel();
        let (said, cannot) = channel();
        let watch = FolderWatch::start_timed(
            folder.clone(),
            Duration::from_millis(200),
            Duration::from_millis(300),
            move |left| {
                let _ = sender.send(left);
            },
            move |reason| {
                let _ = said.send(reason);
            },
        );
        // Not there yet: nothing is said (a scan says the folder is missing).
        thread::sleep(Duration::from_millis(700));
        assert!(cannot.try_recv().is_err());
        fs::create_dir_all(&folder).unwrap();
        assert_eq!(
            next_report(&reports, Duration::from_secs(10)),
            Some(Left::Anything)
        );
        fs::write(folder.join("Up.2009.mkv"), b"video").unwrap();
        assert_eq!(
            next_report(&reports, Duration::from_secs(5)),
            Some(Left::Arrivals(vec![folder.join("Up.2009.mkv")]))
        );
        fs::remove_file(folder.join("Up.2009.mkv")).unwrap();
        assert_eq!(
            next_report(&reports, Duration::from_secs(10)),
            Some(Left::Paths(vec![folder.join("Up.2009.mkv")]))
        );
        drop(watch);
        let _ = fs::remove_dir_all(&root);
    }
}
