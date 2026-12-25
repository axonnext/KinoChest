//! Background catalogue reads and writes, settings and poster cleanup.
//!
//! All lanes share one open catalogue: a folder holding one readable AXON Next document per
//! library. The UI queues immutable updates and continues handling input while a worker writes
//! the library's document. Opening a library still checks its folder, which may be on a
//! sleeping drive.
//!
//! Each library has an ordered queue (a lane). A small pool of workers takes one job
//! per lane at a time, rotating among ready libraries after each job. A library opened
//! again is read only after its pending saves. The worker limit adapts to CPU and memory
//! availability, with room for a second library when one drive stops responding.
//!
//! Settings have their own worker so they can still be saved with every library worker
//! waiting for a drive. Workers start on demand and exit when there is no more work.
//!
//! Each load reads one library's document as a whole. Each save replaces that document as a
//! whole, and never touches another library's.
//!
//! After Delete, or a scan that found videos' files gone, the posters of the videos taken out are
//! deleted in their library's lane after the save is written and the catalogue
//! shows that no video in any library still wants them.
//!
//! Queued jobs coalesce:
//! - a newer save can replace the last queued save of the same library if
//!   it covers the earlier edits. Settings saves coalesce by file;
//! - only the newest load matters (the UI ignores older ones), so queuing a load drops every load
//!   that has not started yet, in any lane.
//!
//! [`DiskWorker::shutdown`] lets every queued save finish, so an edit made just before closing is
//! not lost, and the deleting of posters that follows one, and drops queued loads. It waits at
//! most [`EXIT_WAIT`]: a lane stuck on a drive that does not respond must not keep the process
//! alive. A save cut short leaves the library's previous document intact.
//!
//! The UI never asks to load the library that is open (selecting it again rescans it instead),
//! so a save queued after a load is never a save of the library being loaded.

use crate::Core::{
    axon_store::{
        ConfigCheck, SavedSettings, SettingsPatch, catalog_folder_key, check_app_config,
        save_app_config,
    },
    catalogue::{CatalogUpdate, Catalogue, LoadedCatalog},
    media_identity,
    models::{self, AppConfig, PosterKind},
    parallel,
    posters::forget_unwanted,
    resources,
};
use std::collections::{HashMap, VecDeque};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

/// How long [`DiskWorker::shutdown`] waits for queued writes once the window has closed.
pub const EXIT_WAIT: Duration = Duration::from_secs(20);

/// Work for the disk worker. Every job carries its own data, so the UI can keep editing.
/// (No `Debug`: a settings job carries the OMDb API key.)
pub enum Job {
    /// Check that the folder exists, then load its records from the catalogue.
    LoadCatalog {
        file: PathBuf,
        folder: PathBuf,
        load_id: u64,
    },
    /// Commit the current set of unsaved changes to this library.
    SaveCatalog {
        file: PathBuf,
        folder: PathBuf,
        catalog: CatalogUpdate,
        seq: u64,
    },
    /// Write the app's changes to its settings (`patch`) over what the settings file holds,
    /// keeping every setting the app did not change as the file has it. `number` is the save's,
    /// for `SettingsChanges::written`; `announce` asks for a "saved" status message.
    SaveConfig {
        path: PathBuf,
        patch: SettingsPatch,
        number: u64,
        announce: bool,
    },
    /// See whether someone else changed the settings file (settings copied in from another copy
    /// of KinoChest, or edited while the app runs).
    CheckConfig { path: PathBuf },
    /// Delete from `posters` (the posters folder) the posters in `urls` (each one's kind and URL)
    /// that no video in the catalogue wants any more: those of videos taken out of
    /// the library at `folder` by Delete, or by a scan that found their files gone. It runs in
    /// that library's lane, so after the save that took them out.
    ForgetPosters {
        file: PathBuf,
        folder: PathBuf,
        posters: PathBuf,
        urls: Vec<(PosterKind, String)>,
    },
}

impl Job {
    /// The lane the job runs in: its library's folder, or the settings file's folder.
    fn lane(&self) -> PathBuf {
        let parent_of = |path: &Path| {
            path.parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or(path)
                .to_path_buf()
        };
        match self {
            Job::LoadCatalog { folder, .. }
            | Job::SaveCatalog { folder, .. }
            | Job::ForgetPosters { folder, .. } => catalog_folder_key(folder),
            Job::SaveConfig { path, .. } | Job::CheckConfig { path } => parent_of(path),
        }
    }

    /// Jobs that still run after the window has closed: saves, and the posters of videos just
    /// taken out.
    fn runs_at_exit(&self) -> bool {
        matches!(
            self,
            Job::SaveCatalog { .. } | Job::SaveConfig { .. } | Job::ForgetPosters { .. }
        )
    }
}

/// Why a library could not be opened.
#[derive(Debug)]
pub enum LoadFailure {
    /// The folder does not exist. Other access errors retain the operating system's reason.
    FolderMissing,
    Catalog(String),
}

/// Settings someone else wrote to the settings file, with a notice when only part of the file
/// could be read. (`Debug` leaves them out: they hold the keys.)
pub struct ChangedSettings {
    pub config: AppConfig,
    pub notice: Option<String>,
}

impl std::fmt::Debug for ChangedSettings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ChangedSettings(..)")
    }
}

/// The result of a job, handed to the outcome callback on a disk worker.
#[derive(Debug)]
pub enum Outcome {
    CatalogLoaded {
        folder: PathBuf,
        load_id: u64,
        result: Result<LoadedCatalog, LoadFailure>,
        /// Missing or changed watched videos and episodes of started series, verified before display.
        absent_on_open: Vec<(String, models::FileFingerprint)>,
    },
    CatalogSaved {
        folder: PathBuf,
        seq: u64,
        /// The result of the save.
        result: Result<(), String>,
    },
    ConfigSaved {
        number: u64,
        announce: bool,
        /// The settings now in the file, or why they could not be written.
        result: Result<SavedSettings, String>,
    },
    /// Someone else changed the settings file: these settings are the ones to use now.
    ConfigChanged(ChangedSettings),
    /// Someone else changed the settings file into something that cannot be read (why).
    ConfigUnreadable(String),
    /// A check found the settings file as the app left it.
    ConfigUnchanged,
    /// The posters of deleted videos that no video wanted any more were deleted.
    PostersForgotten,
}

/// A partial edit depends on its original video rows. Keep any queued
/// snapshot that creates those rows, and edits the new job does not cover.
fn covers_pending_save(next: &CatalogUpdate, pending: &CatalogUpdate) -> bool {
    // A retry or a small edit can share an immutable base. If the pending
    // save is valid, its keys and every field checked by check_record stay
    // valid when only metadata changes. Never walk an entire shared scan
    // under the queue lock for this case. The writer still checks all rows.
    if next.complete == pending.complete
        && next.library_root == pending.library_root
        && next.root_identity == pending.root_identity
        && Arc::ptr_eq(&next.entries, &pending.entries)
    {
        return next.same_snapshot(pending) || (next.complete && next.check_amendments().is_ok());
    }
    if next.complete {
        // A scan has to reconcile *every* row and its poster references.
        // One unrelated conflict can roll back that transaction, so commit
        // the user's queued edits first even when the scan includes them.
        return pending.complete && next.checked_key().is_ok();
    }
    if pending.complete
        || next.root_identity != pending.root_identity
        || next.amendments.is_some()
        || pending.entries.len() != next.entries.len()
    {
        return false;
    }
    // Both edit maps have the same key order. Compare them together rather
    // than seeking each key in the second tree while holding the queue lock.
    // An extra or replaced video could invalidate the entire transaction.
    let changed = parallel::any(
        pending.entries.iter().zip(next.entries.iter()),
        128,
        |((key, old), (other, row))| {
            key != other || crate::Core::catalogue::check_edit(Some(old), row).is_err()
        },
    );
    // Equal keys, paths, filenames and fingerprints preserve every input
    // to checked_key for a valid pending patch with the same root spelling.
    // Avoid building a second set of folded paths. The writer still checks
    // the complete patch against the library on disk before committing.
    !changed && (next.library_root == pending.library_root || next.checked_key().is_ok())
}

/// Adds `job` to one lane's queue, applying the same-file coalescing rules.
/// The caller releases any displaced snapshot outside the shared lock.
fn enqueue(jobs: &mut VecDeque<Job>, mut job: Job) -> Option<CatalogUpdate> {
    let replace = match &job {
        // The queue belongs to one normalised lane. Keep the latest job's
        // original spelling for the actual save and acknowledgement.
        Job::SaveCatalog {
            file,
            folder,
            catalog,
            ..
        } => jobs
            .iter()
            .rposition(|j| {
                // A misdirected snapshot must never displace a valid pending save.
                matches!(j, Job::SaveCatalog { file: f, folder: l, catalog: pending, .. }
                    if f == file && catalog_folder_key(l) == catalog_folder_key(folder)
                        && catalog_folder_key(Path::new(&pending.library_root))
                            == catalog_folder_key(Path::new(&catalog.library_root)))
            })
            // Never move a new edit ahead of an intervening save.
            .filter(|&i| {
                matches!(&jobs[i], Job::SaveCatalog { catalog: pending, .. }
                    if covers_pending_save(catalog, pending))
            }),
        Job::SaveConfig { path, .. } => jobs
            .iter()
            .position(|j| matches!(j, Job::SaveConfig { path: p, .. } if p == path)),
        Job::LoadCatalog { .. } => {
            jobs.retain(|j| !matches!(j, Job::LoadCatalog { .. }));
            None
        }
        // One check waiting is enough.
        Job::CheckConfig { path } => {
            if jobs
                .iter()
                .any(|j| matches!(j, Job::CheckConfig { path: p } if p == path))
            {
                return None;
            }
            None
        }
        Job::ForgetPosters { .. } => None,
    };
    match replace {
        Some(index) => {
            // A silent settings save must not swallow an announced one that it replaces.
            if let (Job::SaveConfig { announce, .. }, Job::SaveConfig { announce: true, .. }) =
                (&mut job, &jobs[index])
            {
                *announce = true;
            }
            if let Job::SaveCatalog { catalog, .. } = std::mem::replace(&mut jobs[index], job) {
                return Some(catalog);
            }
        }
        None => jobs.push_back(job),
    }
    None
}

/// A watched episode can come after its unwatched neighbours in path order.
/// Resolve all started shows before choosing files. Keep file-system access
/// in the scanner, which applies its own drive limits and identity checks.
fn paths_on_open(
    catalog: &models::AxonDirectoryCatalog,
) -> Vec<(String, models::FileFingerprint, bool)> {
    let mut started = std::collections::HashSet::new();
    let mut watched = 0;
    parallel::project(
        catalog.entries.values().filter(|row| row.is_watched()),
        128,
        |row| catalog.series_links.key(row),
        |group| {
            watched += 1;
            started.extend(group);
        },
    );
    if watched == 0 {
        return Vec::new();
    }

    let mut paths = Vec::with_capacity(watched);
    parallel::select(
        catalog.entries.iter().filter(|(_, row)| {
            row.is_watched() || (!started.is_empty() && row.episode_numbers().is_some())
        }),
        128,
        |(key, row)| {
            (row.is_watched()
                || catalog
                    .series_links
                    .key(row)
                    .is_some_and(|group| started.contains(&group)))
            .then(|| (key.clone(), *row.fingerprint(), false))
        },
        |path| paths.push(path),
    );
    paths
}

/// Before version 1.1.0, KinoChest also saved file numbers on FAT32 and exFAT drives, where they
/// do not last (see [`media_identity`]). Nothing there is ever compared with them again, so they
/// come out of the library and its document together: every later save compares the two. If the
/// document cannot be written, or the library was last seen on another drive, the next scan
/// takes care of them.
fn without_passing_numbers(
    catalogue: &Catalogue,
    folder: &Path,
    mut loaded: LoadedCatalog,
) -> LoadedCatalog {
    if !loaded.on_disk || !media_identity::numbers_change(folder) {
        return loaded;
    }
    let catalog = &mut loaded.catalog;
    let Some(identity) = media_identity::root_id(folder)
        .filter(|now| media_identity::same_root(&catalog.root_identity, now))
    else {
        return loaded;
    };
    let saved: Vec<_> = catalog
        .entries
        .values()
        .map(|row| *row.fingerprint())
        .collect();
    if models::drop_file_numbers(catalog.entries.values_mut()) == 0
        && catalog.root_identity == identity
    {
        return loaded;
    }
    let old_identity = std::mem::replace(&mut catalog.root_identity, identity);
    let update = CatalogUpdate {
        library_root: catalog.library_root.clone(),
        root_identity: catalog.root_identity.clone(),
        entries: Arc::new(std::mem::take(&mut catalog.entries)),
        amendments: None,
        complete: true,
    };
    let written = catalogue.save(&update).is_ok();
    catalog.entries = Arc::try_unwrap(update.entries).unwrap_or_else(|shared| (*shared).clone());
    if !written {
        catalog.root_identity = old_identity;
        for (row, fingerprint) in catalog.entries.values_mut().zip(saved) {
            row.set_fingerprint(fingerprint);
        }
    }
    loaded
}

/// A queued catalogue operation belongs to the catalogue opened at startup.
/// Reject a mismatched job before it can read, write or remove any poster.
fn run_job(catalogue: &Catalogue, job: Job) -> Outcome {
    if let Job::LoadCatalog { file, .. }
    | Job::SaveCatalog { file, .. }
    | Job::ForgetPosters { file, .. } = &job
        && file.as_path() != catalogue.path()
    {
        return failure_outcome(&job, "The job belongs to a different catalogue folder.");
    }
    match job {
        Job::LoadCatalog {
            folder, load_id, ..
        } => {
            // Path::is_dir() turns an access error (including a failed network
            // request) into "folder not found". Preserve the actual reason.
            let result = match std::fs::metadata(&folder) {
                Ok(meta) if meta.is_dir() => catalogue
                    .load(&folder)
                    .map(|loaded| without_passing_numbers(catalogue, &folder, loaded))
                    .map_err(LoadFailure::Catalog),
                Ok(_) => Err(LoadFailure::Catalog(
                    "The library path is no longer a folder.".into(),
                )),
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                    Err(LoadFailure::FolderMissing)
                }
                Err(err) => Err(LoadFailure::Catalog(format!(
                    "Could not access the library folder ({err})."
                ))),
            };
            let absent_on_open = result
                .as_ref()
                .map(|loaded| {
                    let catalog = &loaded.catalog;
                    crate::Core::scanner::check_video_paths_after_scan(
                        &folder,
                        &catalog.root_identity,
                        paths_on_open(catalog),
                        &std::sync::atomic::AtomicBool::new(false),
                        &Default::default(),
                    )
                    .into_iter()
                    .filter(|(_, _, hide)| *hide)
                    .map(|(key, stamp, _)| (key, stamp))
                    .collect()
                })
                .unwrap_or_default();
            Outcome::CatalogLoaded {
                folder,
                load_id,
                result,
                absent_on_open,
            }
        }
        Job::SaveCatalog {
            folder,
            catalog,
            seq,
            ..
        } => {
            // The lane and the acknowledgement refer to the requested folder.
            // The writer indexes by the snapshot's root. They must agree.
            let result = if catalog_folder_key(&folder)
                == catalog_folder_key(Path::new(&catalog.library_root))
            {
                catalogue.save(&catalog).map(|_| ())
            } else {
                Err("The catalogue snapshot belongs to a different library.".into())
            };
            Outcome::CatalogSaved {
                folder,
                seq,
                result,
            }
        }
        Job::SaveConfig {
            path,
            patch,
            number,
            announce,
        } => Outcome::ConfigSaved {
            number,
            announce,
            result: save_app_config(&patch, &path),
        },
        Job::CheckConfig { path } => match check_app_config(&path) {
            ConfigCheck::Unchanged => Outcome::ConfigUnchanged,
            ConfigCheck::Changed(config, notice) => {
                Outcome::ConfigChanged(ChangedSettings { config, notice })
            }
            ConfigCheck::Unreadable(reason) => Outcome::ConfigUnreadable(reason),
        },
        Job::ForgetPosters { posters, urls, .. } => {
            // An unreadable library document leaves the cache intact. The
            // cache checks both parents and the file again for each removal.
            if !urls.is_empty()
                && posters == crate::Core::posters::catalogue_posters_dir(catalogue.path())
                && let Some(wanted) = catalogue.referenced_posters(&urls)
            {
                forget_unwanted(&posters, &urls, &wanted);
            }
            Outcome::PostersForgotten
        }
    }
}

/// The outcome reported for a job that could not run.
fn failure_outcome(job: &Job, message: &str) -> Outcome {
    let message = message.to_string();
    match job {
        Job::LoadCatalog {
            folder, load_id, ..
        } => Outcome::CatalogLoaded {
            folder: folder.clone(),
            load_id: *load_id,
            result: Err(LoadFailure::Catalog(message)),
            absent_on_open: Vec::new(),
        },
        Job::SaveCatalog { folder, seq, .. } => Outcome::CatalogSaved {
            folder: folder.clone(),
            seq: *seq,
            result: Err(message),
        },
        Job::SaveConfig {
            number, announce, ..
        } => Outcome::ConfigSaved {
            number: *number,
            announce: *announce,
            result: Err(message),
        },
        Job::CheckConfig { .. } => Outcome::ConfigUnchanged,
        Job::ForgetPosters { .. } => Outcome::PostersForgotten,
    }
}

/// Runs a job. Tests substitute their own to imitate slow or unresponsive drives.
type Runner = dyn Fn(Job) -> Outcome + Send + Sync;

#[derive(Default)]
struct Lane {
    jobs: VecDeque<Job>,
    // Once popped, a save is no longer in jobs. It can still commit even
    // when a newer snapshot for this library is already waiting.
    saving: Option<CatalogUpdate>,
}

#[derive(Clone, Copy)]
enum Pool {
    Libraries,
    Settings,
}

struct Queue {
    // A lane is either listed once in ready or held exclusively by one worker.
    lanes: HashMap<PathBuf, Lane>,
    ready: VecDeque<PathBuf>,
    // Includes threads reserved under the lock but not yet started.
    workers: usize,
    limit: usize,
}

impl Queue {
    fn new(limit: usize) -> Self {
        Self {
            lanes: HashMap::new(),
            ready: VecDeque::new(),
            workers: 0,
            limit,
        }
    }

    fn submit(&mut self, key: PathBuf, job: Job) -> Option<CatalogUpdate> {
        let lane = self.lanes.entry(key).or_insert_with_key(|key| {
            self.ready.push_back(key.clone());
            Lane::default()
        });
        enqueue(&mut lane.jobs, job)
    }

    fn busy(&self) -> usize {
        self.lanes.len() - self.ready.len()
    }

    fn reserve(&mut self, ceiling: usize) -> usize {
        let target = resources::queue_threads(self.lanes.len(), self.limit, ceiling);
        let count = target.saturating_sub(self.workers);
        self.workers += count;
        count
    }

    fn take(&mut self) -> Option<(PathBuf, Job)> {
        // Reserved and sleeping workers are not doing I/O. A lower budget
        // retires surplus workers between jobs, never during a save.
        if self.busy() >= self.limit {
            return None;
        }
        let key = self.ready.pop_front()?;
        let lane = self.lanes.get_mut(&key).unwrap();
        let job = lane.jobs.pop_front().unwrap();
        if let Job::SaveCatalog { catalog, .. } = &job {
            lane.saving = Some(catalog.clone());
        }
        Some((key, job))
    }

    fn finish(&mut self, key: PathBuf) -> Option<CatalogUpdate> {
        let lane = self.lanes.get_mut(&key).unwrap();
        let saved = lane.saving.take();
        if lane.jobs.is_empty() {
            self.lanes.remove(&key);
        } else {
            self.ready.push_back(key);
        }
        saved
    }

    fn retain(&mut self, keep: fn(&Job) -> bool) {
        for lane in self.lanes.values_mut() {
            lane.jobs.retain(keep);
        }
        // Running lanes stay visible to poster cleanup, even with no queued jobs.
        self.ready.retain(|key| {
            if self.lanes[key].jobs.is_empty() {
                self.lanes.remove(key);
                return false;
            }
            true
        });
    }
}

struct State {
    libraries: Queue,
    settings: Queue,
    sampled: Option<Instant>,
    /// Each library's newest cumulative edit batch shares its rows with
    /// the UI retry queue. A failed write can outlive its worker lane.
    uncommitted: HashMap<PathBuf, (u64, CatalogUpdate)>,
    closed: bool,
}

impl State {
    fn needs_sample(&self) -> bool {
        self.sampled
            .is_none_or(|t| t.elapsed() >= Duration::from_secs(1))
    }

    fn queue(&mut self, pool: Pool) -> &mut Queue {
        match pool {
            Pool::Libraries => &mut self.libraries,
            Pool::Settings => &mut self.settings,
        }
    }

    /// Only the hardware sample can be cached. Recalculate competing work
    /// on every submission and claim, including while a scan holds helpers.
    fn refresh(&mut self, pool: Pool) {
        if matches!(pool, Pool::Libraries) {
            self.libraries.limit = if self.needs_sample() {
                2
            } else {
                resources::queue_limit(resources::last_limit(), self.libraries.busy()).max(2)
            };
        }
    }

    fn reserve(&mut self, pool: Pool) -> usize {
        match pool {
            Pool::Libraries => self.libraries.reserve(resources::MAX_WORKERS),
            Pool::Settings => self.settings.reserve(1),
        }
    }

    fn workers(&self) -> usize {
        self.libraries.workers + self.settings.workers
    }

    fn wait_for_capacity(&self, pool: Pool) -> bool {
        // This also applies during shutdown. A retained write may be able
        // to start as soon as a scan returns its helpers.
        matches!(pool, Pool::Libraries)
            && !self.libraries.ready.is_empty()
            && self.libraries.workers == self.libraries.busy() + 1
    }

    fn begin_shutdown(&mut self) -> usize {
        self.closed = true;
        self.libraries.retain(Job::runs_at_exit);
        self.settings.retain(Job::runs_at_exit);
        // Retry a missing worker if an earlier thread could not start.
        self.refresh(Pool::Libraries);
        self.reserve(Pool::Libraries)
    }
}

struct Shared {
    state: Mutex<State>,
    /// Signalled when workers finish (shutdown waits on it).
    idle: Condvar,
    on_outcome: Box<dyn Fn(Outcome) + Send + Sync>,
    runner: Box<Runner>,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        // Jobs run outside the lock and panics inside them are caught, so the lock is not
        // expected to be poisoned; recover anyway rather than take the UI thread down.
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// Different edits can share a full scan. Read the version with the fewest
/// amendments once. For each other version, only its amendments and any base
/// rows it restores can add a new reference. Ignore orphaned amendment keys
/// in failed saves, just as CatalogUpdate::rows does.
fn pending_poster_rows(
    pending: &[CatalogUpdate],
) -> impl Iterator<Item = &models::AxonCatalogRecord> {
    let mut scans = HashMap::new();
    for batch in pending {
        scans
            .entry(Arc::as_ptr(&batch.entries))
            .or_insert_with(Vec::new)
            .push(batch);
    }
    scans.into_values().flat_map(|mut versions| {
        versions
            .sort_unstable_by_key(|batch| batch.amendments.as_ref().map_or(0, |rows| rows.len()));
        let mut versions = versions.into_iter();
        let first = versions.next().expect("one or more versions per scan");
        let initial = first.rows().map(|(_, row)| row);
        let differences = versions
            .filter(move |other| !first.same_snapshot(other))
            .flat_map(move |other| {
                let amendments = other.amendments.as_deref();
                let replacements = amendments
                    .into_iter()
                    .flatten()
                    .filter_map(move |(key, row)| first.entries.contains_key(key).then_some(row));
                let restored = first
                    .amendments
                    .as_deref()
                    .into_iter()
                    .flatten()
                    .filter_map(move |(key, _)| {
                        if amendments.is_some_and(|rows| rows.contains_key(key)) {
                            None
                        } else {
                            first.entries.get(key)
                        }
                    });
                replacements.chain(restored)
            });
        initial.chain(differences)
    })
}

/// The catalogue sees saved references across all libraries. Also check pending
/// and failed saves, including a new library that has no document yet.
/// Take only shared snapshots under the queue lock and scan them off the UI
/// thread. Scratch space covers the pending jobs, the removal list and one
/// bounded worker batch, independent of the number of catalogue entries.
fn protect_unsaved_posters(shared: &Shared, urls: &mut Vec<(PosterKind, String)>) {
    if urls.is_empty() {
        return;
    }
    let pending = {
        let state = shared.lock();
        let mut pending = Vec::new();
        for (key, lane) in &state.libraries.lanes {
            let latest = state.uncommitted.get(key);
            let queued = lane.jobs.iter().filter_map(|job| match job {
                Job::SaveCatalog { catalog, .. } => Some(catalog),
                _ => None,
            });
            for batch in lane.saving.iter().chain(queued) {
                // The same scan can have several different edits in flight.
                // Share both maps and resolve each snapshot outside the lock.
                if latest.is_none_or(|(_, last)| !last.same_snapshot(batch)) {
                    pending.push(batch.clone());
                }
            }
        }
        // The latest failed save can outlive its lane.
        pending.extend(state.uncommitted.values().map(|(_, batch)| batch.clone()));
        pending
    };
    if pending.is_empty() {
        return;
    }
    // Index borrowed addresses once. Whitespace variants of the same
    // candidate share one flag, but movie and television copies do not.
    let mut candidates = HashMap::new();
    let positions: Vec<_> = urls
        .iter()
        .map(|(kind, url)| {
            let next = candidates.len();
            *candidates.entry((*kind, url.trim())).or_insert(next)
        })
        .collect();
    let mut remaining = candidates.len();
    let mut keep = vec![false; remaining];
    let checked = parallel::try_project(
        pending_poster_rows(&pending),
        256,
        |row| {
            candidates
                .get(&(row.poster_kind(), row.poster_url().trim()))
                .copied()
        },
        |index| {
            if let Some(index) = index
                && !keep[index]
            {
                keep[index] = true;
                remaining -= 1;
                if remaining == 0 {
                    return Err(());
                }
            }
            Ok(())
        },
    );
    if checked.is_err() {
        urls.clear();
    } else {
        let mut positions = positions.into_iter();
        urls.retain(|_| !keep[positions.next().unwrap()]);
    }
}

fn spawn_workers(shared: &Arc<Shared>, pool: Pool, count: usize) {
    for _ in 0..count {
        let worker = Arc::clone(shared);
        if let Err(err) = thread::Builder::new()
            .name("disk-worker".to_string())
            .spawn(move || serve(&worker, pool))
        {
            let failed = {
                let mut state = shared.lock();
                let queue = state.queue(pool);
                queue.workers -= 1;
                shared.idle.notify_all();
                if queue.workers != 0 {
                    // An existing worker can still drain every queued lane.
                    continue;
                }
                queue.ready.clear();
                std::mem::take(&mut queue.lanes)
            };
            let message = format!("could not start a background thread: {err}");
            for lane in failed.into_values() {
                for job in lane.jobs {
                    let outcome = failure_outcome(&job, &message);
                    let _ = catch_unwind(AssertUnwindSafe(|| (shared.on_outcome)(outcome)));
                }
            }
        }
    }
}

fn serve(shared: &Arc<Shared>, pool: Pool) {
    const PANIC_MESSAGE: &str = "internal error (please report this)";
    let mut finished = None;
    loop {
        let (key, job, activity, extra) = {
            let mut state = shared.lock();
            if let Some((key, activity)) = finished.take() {
                let saved = state.queue(pool).finish(key);
                drop(activity);
                if let Some(saved) = saved {
                    // The last owner of a scan can free thousands of records.
                    // Other drives and settings can make progress meanwhile.
                    drop(state);
                    drop(saved);
                    state = shared.lock();
                }
            }
            loop {
                if matches!(pool, Pool::Libraries)
                    && !state.libraries.ready.is_empty()
                    && state.needs_sample()
                {
                    // No hardware or operating system queries on the UI
                    // thread or under the queue lock.
                    drop(state);
                    resources::worker_limit();
                    state = shared.lock();
                    state.sampled = Some(Instant::now());
                }
                state.refresh(pool);
                if let Some((key, job)) = state.queue(pool).take() {
                    let activity = resources::activity();
                    let extra = state.reserve(pool);
                    break (key, job, activity, extra);
                }

                if state.wait_for_capacity(pool) {
                    // All active drives may be blocked. One waiting worker
                    // rechecks the budget without occupying a library lane.
                    state = shared
                        .idle
                        .wait_timeout(state, Duration::from_secs(1))
                        .unwrap_or_else(|err| err.into_inner())
                        .0;
                    continue;
                }
                state.queue(pool).workers -= 1;
                shared.idle.notify_all();
                return;
            }
        };
        spawn_workers(shared, pool, extra);
        let if_panicked = failure_outcome(&job, PANIC_MESSAGE);
        let outcome = catch_unwind(AssertUnwindSafe(|| {
            let mut job = job;
            if let Job::ForgetPosters { urls, .. } = &mut job {
                protect_unsaved_posters(shared, urls);
            }
            (shared.runner)(job)
        }))
        .unwrap_or(if_panicked);
        if let Outcome::CatalogSaved {
            seq,
            result: Ok(()),
            ..
        } = &outcome
        {
            let mut state = shared.lock();
            if state
                .uncommitted
                .get(&key)
                .is_some_and(|(latest, _)| latest == seq)
            {
                state.uncommitted.remove(&key);
            }
        }
        // A panic while reporting must not end the thread either: the lane would stay marked
        // busy and its later jobs would never run.
        let _ = catch_unwind(AssertUnwindSafe(|| (shared.on_outcome)(outcome)));
        finished = Some((key, activity));
    }
}

/// Handle to the disk worker. Owned by the UI thread.
pub struct DiskWorker {
    shared: Arc<Shared>,
    shut_down: bool,
}

impl DiskWorker {
    /// Starts the worker. `on_outcome` runs before another job can take the same lane.
    pub fn start<F>(catalogue: Arc<Catalogue>, on_outcome: F) -> Self
    where
        F: Fn(Outcome) + Send + Sync + 'static,
    {
        Self::with_runner(on_outcome, move |job| run_job(&catalogue, job))
    }

    fn with_runner<F, R>(on_outcome: F, runner: R) -> Self
    where
        F: Fn(Outcome) + Send + Sync + 'static,
        R: Fn(Job) -> Outcome + Send + Sync + 'static,
    {
        Self {
            shared: Arc::new(Shared {
                state: Mutex::new(State {
                    libraries: Queue::new(2),
                    settings: Queue::new(1),
                    sampled: None,
                    uncommitted: HashMap::new(),
                    closed: false,
                }),
                idle: Condvar::new(),
                on_outcome: Box::new(on_outcome),
                runner: Box::new(runner),
            }),
            shut_down: false,
        }
    }

    /// Queue a job and reserve only the workers that have independent lanes to run.
    pub fn submit(&self, job: Job) {
        let key = job.lane();
        let pool = match job {
            Job::SaveConfig { .. } | Job::CheckConfig { .. } => Pool::Settings,
            _ => Pool::Libraries,
        };
        let (count, previous, displaced) = {
            let mut state = self.shared.lock();
            if state.closed {
                return;
            }
            let previous = if let Job::SaveCatalog { seq, catalog, .. } = &job {
                state
                    .uncommitted
                    .insert(key.clone(), (*seq, catalog.clone()))
            } else {
                None
            };
            if matches!(job, Job::LoadCatalog { .. }) {
                state
                    .libraries
                    .retain(|j| !matches!(j, Job::LoadCatalog { .. }));
            }
            let displaced = state.queue(pool).submit(key, job);
            state.refresh(pool);
            (state.reserve(pool), previous, displaced)
        };
        spawn_workers(&self.shared, pool, count);
        drop((previous, displaced));
    }

    /// Drops every load that has not started yet (the library it was for is no longer wanted).
    pub fn discard_queued_loads(&self) {
        self.shared
            .lock()
            .libraries
            .retain(|j| !matches!(j, Job::LoadCatalog { .. }));
    }

    /// Lets queued saves finish (for up to [`EXIT_WAIT`]) and accepts no more jobs.
    /// Returns false if a lane was still working when the wait ended.
    pub fn shutdown(mut self) -> bool {
        self.close(EXIT_WAIT)
    }

    #[cfg(test)]
    fn shutdown_within(mut self, wait: Duration) -> bool {
        self.close(wait)
    }

    #[cfg(test)]
    fn busy_lanes(&self) -> usize {
        self.shared.lock().workers()
    }

    fn close(&mut self, wait: Duration) -> bool {
        if self.shut_down {
            return true;
        }
        self.shut_down = true;
        let deadline = Instant::now() + wait;
        let extra = self.shared.lock().begin_shutdown();
        self.shared.idle.notify_all();
        spawn_workers(&self.shared, Pool::Libraries, extra);
        let mut state = self.shared.lock();
        while state.workers() > 0 {
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            state = self
                .shared
                .idle
                .wait_timeout(state, deadline - now)
                .map(|(guard, _)| guard)
                .unwrap_or_else(|poisoned| poisoned.into_inner().0);
        }
        true
    }
}

impl Drop for DiskWorker {
    fn drop(&mut self) {
        // Normally [`DiskWorker::shutdown`] has already run; this covers an early exit.
        self.close(EXIT_WAIT);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Core::{
        axon_store::{self, Setting, SettingsChanges},
        catalogue::CATALOGUE_FOLDER,
        models::{AxonCatalogRecord, AxonDirectoryCatalog, ExtendedDetails, FileFingerprint},
        omdb, posters,
    };
    use std::sync::mpsc;

    fn scratch_dir(name: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "kinochest-disk-{name}-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn catalog_with(n: usize) -> AxonDirectoryCatalog {
        let mut catalog = AxonDirectoryCatalog::default();
        for i in 0..n {
            catalog.entries.insert(
                format!("Film.{i}.mkv"),
                AxonCatalogRecord::Movie {
                    title: format!("Film {i}"),
                    year: "2001".into(),
                    imdb_id: String::new(),
                    imdb_url: String::new(),
                    raw_filename: format!("Film.{i}.mkv"),
                    file_path: format!("/x/Film.{i}.mkv"),
                    watched: false,
                    fingerprint: FileFingerprint::default(),
                    details: ExtendedDetails::default(),
                    manual_match: false,
                    last_lookup_unix_secs: 0,
                    shelf_genre: String::new(),
                    tmdb_id: String::new(),
                    omdb_pending: false,
                    imdb_rated_unix_secs: 0,
                    collection: String::new(),
                    collection_tmdb_id: String::new(),
                    collection_checked_unix_secs: 0,
                    scores_checked_unix_secs: 0,
                    added_unix_secs: 0,
                },
            );
        }
        catalog
    }

    /// The catalogue folder for jobs that touch no disk.
    const FILE: &str = "/app/data/catalogue";

    fn save(folder: &str, n: usize, seq: u64) -> Job {
        save_in(
            Path::new(FILE).parent().unwrap(),
            Path::new(folder),
            catalog_with(n),
            seq,
        )
    }

    fn load(folder: &str, load_id: u64) -> Job {
        Job::LoadCatalog {
            file: PathBuf::from(FILE),
            folder: PathBuf::from(folder),
            load_id,
        }
    }

    /// A save of `catalog` as the library at `folder`, into the catalogue in `dir`.
    fn save_in(dir: &Path, folder: &Path, mut catalog: AxonDirectoryCatalog, seq: u64) -> Job {
        catalog.library_root = folder.display().to_string();
        for (key, record) in &mut catalog.entries {
            record.set_file_path(models::library_path(folder, key).display().to_string());
        }
        Job::SaveCatalog {
            file: dir.join(CATALOGUE_FOLDER),
            folder: folder.to_path_buf(),
            catalog: CatalogUpdate::full(catalog),
            seq,
        }
    }

    /// A load of the library at `folder` from the catalogue in `dir`.
    fn load_in(dir: &Path, folder: &Path, load_id: u64) -> Job {
        Job::LoadCatalog {
            file: dir.join(CATALOGUE_FOLDER),
            folder: folder.to_path_buf(),
            load_id,
        }
    }

    /// A save of the OMDb API Key `key`, set in the app.
    fn config_save(key: &str, announce: bool) -> Job {
        let mut changes = SettingsChanges::default();
        changes.changed(Setting::OmdbApiKey);
        let in_use = AppConfig {
            omdb_api_key: key.to_string(),
            ..AppConfig::default()
        };
        let (number, patch) = changes.save(&in_use);
        Job::SaveConfig {
            path: PathBuf::from("/cfg/settings.axn2"),
            patch,
            number,
            announce,
        }
    }

    /// A save of the default settings, with no change made in the app, to `path`.
    fn defaults_save(path: PathBuf) -> Job {
        let (number, patch) = SettingsChanges::default().save(&AppConfig::default());
        Job::SaveConfig {
            path,
            patch,
            number,
            announce: false,
        }
    }

    fn describe(jobs: &VecDeque<Job>) -> Vec<String> {
        jobs.iter().map(describe_job).collect()
    }

    fn describe_job(job: &Job) -> String {
        match job {
            Job::LoadCatalog {
                folder, load_id, ..
            } => format!("load {} #{load_id}", folder.display()),
            Job::SaveCatalog { folder, seq, .. } => format!("save {} #{seq}", folder.display()),
            Job::SaveConfig {
                patch, announce, ..
            } => format!(
                "config {} {announce}",
                patch.apply(&AppConfig::default()).omdb_api_key
            ),
            Job::CheckConfig { .. } => "check config".to_string(),
            Job::ForgetPosters { folder, urls, .. } => {
                let posters: Vec<String> = urls
                    .iter()
                    .map(|(kind, url)| format!("{}/{url}", kind.folder()))
                    .collect();
                format!("forget {} {}", folder.display(), posters.join(" "))
            }
        }
    }

    fn describe_outcome(outcome: &Outcome) -> String {
        match outcome {
            Outcome::CatalogLoaded {
                folder, load_id, ..
            } => format!("loaded {} #{load_id}", folder.display()),
            Outcome::CatalogSaved { folder, seq, .. } => {
                format!("saved {} #{seq}", folder.display())
            }
            Outcome::ConfigSaved { .. } => "config saved".to_string(),
            Outcome::ConfigChanged(_) => "config changed".to_string(),
            Outcome::ConfigUnreadable(_) => "config unreadable".to_string(),
            Outcome::ConfigUnchanged => "config unchanged".to_string(),
            Outcome::PostersForgotten => "posters forgotten".to_string(),
        }
    }

    fn open_catalogue(dir: &Path) -> Arc<Catalogue> {
        Arc::new(Catalogue::open(&dir.join(CATALOGUE_FOLDER)).unwrap())
    }

    /// Real workers use one shared handle for the full test, just as in the app.
    fn worker(dir: &Path) -> (DiskWorker, mpsc::Receiver<Outcome>, Arc<Catalogue>) {
        let catalogue = open_catalogue(dir);
        let (tx, rx) = mpsc::channel();
        let worker = DiskWorker::start(Arc::clone(&catalogue), move |outcome| {
            let _ = tx.send(outcome);
        });
        (worker, rx, catalogue)
    }

    /// A gate that holds jobs in the lane `/stuck`, imitating a drive that stopped responding.
    #[derive(Default)]
    struct Gate {
        open: Mutex<bool>,
        changed: Condvar,
    }

    impl Gate {
        fn wait(&self) {
            let mut open = self.open.lock().unwrap();
            while !*open {
                open = self.changed.wait(open).unwrap();
            }
        }

        fn open(&self) {
            *self.open.lock().unwrap() = true;
            self.changed.notify_all();
        }
    }

    /// A worker that touches no disk: jobs in `/stuck` wait for the gate, everything else
    /// reports at once.
    fn gated_worker(gate: Arc<Gate>) -> (DiskWorker, mpsc::Receiver<Outcome>) {
        let (tx, rx) = mpsc::channel();
        let worker = DiskWorker::with_runner(
            move |outcome| {
                let _ = tx.send(outcome);
            },
            move |job: Job| {
                if job.lane() == Path::new("/stuck") {
                    gate.wait();
                }
                failure_outcome(&job, "not run")
            },
        );
        (worker, rx)
    }

    fn next(rx: &mpsc::Receiver<Outcome>) -> String {
        describe_outcome(
            &rx.recv_timeout(Duration::from_secs(30))
                .expect("an outcome"),
        )
    }

    fn wait_until_idle(disk: &DiskWorker) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while disk.busy_lanes() > 0 {
            assert!(Instant::now() < deadline, "lanes never went idle");
            thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn jobs_run_in_their_librarys_lane_or_their_settings_folders() {
        // A library's jobs keep to its lane, though its catalog is in the app's folder.
        assert_eq!(save("/lib", 1, 1).lane(), PathBuf::from("/lib"));
        assert_eq!(load("/lib", 1).lane(), PathBuf::from("/lib"));
        assert_eq!(config_save("k", false).lane(), PathBuf::from("/cfg"));
        let bare = defaults_save("settings.axn2".into());
        assert_eq!(bare.lane(), PathBuf::from("settings.axn2"));
    }

    #[test]
    fn queued_saves_of_the_same_library_coalesce_in_place() {
        let mut jobs = VecDeque::new();
        enqueue(&mut jobs, save("/a", 1, 1));
        enqueue(&mut jobs, save("/b", 1, 2));
        enqueue(&mut jobs, load("/a", 1));
        enqueue(&mut jobs, save("/a", 2, 3));
        assert_eq!(describe(&jobs), ["save /a #3", "save /b #2", "load /a #1"]);
        match &jobs[0] {
            Job::SaveCatalog { catalog, .. } => assert_eq!(catalog.entries.len(), 2),
            _ => unreachable!(),
        }
    }

    #[test]
    fn a_misdirected_snapshot_cannot_replace_a_queued_save_or_another_library() {
        let dir = scratch_dir("snapshot-mismatch");
        let catalogue = open_catalogue(&dir);
        let first = dir.join("first");
        let second = dir.join("second");
        let mut jobs = VecDeque::new();
        enqueue(&mut jobs, save_in(&dir, &first, catalog_with(1), 1));
        let mut wrong = save_in(&dir, &first, catalog_with(2), 2);
        if let Job::SaveCatalog { catalog, .. } = &mut wrong {
            catalog.library_root = second.to_str().unwrap().to_owned();
        }
        enqueue(&mut jobs, wrong);
        assert_eq!(jobs.len(), 2);
        let saved = run_job(&catalogue, jobs.pop_front().unwrap());
        assert!(matches!(
            saved,
            Outcome::CatalogSaved {
                seq: 1,
                result: Ok(_),
                ..
            }
        ));
        let refused = run_job(&catalogue, jobs.pop_front().unwrap());
        assert!(matches!(
            refused,
            Outcome::CatalogSaved {
                seq: 2,
                result: Err(_),
                ..
            }
        ));
        assert_eq!(catalogue.load(&first).unwrap().catalog.entries.len(), 1);
        assert!(!catalogue.load(&second).unwrap().on_disk);
        drop(catalogue);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_save_of_some_videos_after_the_document_is_gone_says_so_for_the_window() {
        let dir = scratch_dir("document-gone");
        let catalogue = open_catalogue(&dir);
        let folder = dir.join("Films");
        let full = || save_in(&dir, &folder, catalog_with(2), 1);
        let Job::SaveCatalog {
            catalog: mut some, ..
        } = full()
        else {
            unreachable!()
        };
        some.complete = false;
        let key = some.entries.keys().next().unwrap().clone();
        Arc::make_mut(&mut some.entries).retain(|file, _| *file == key);
        Arc::make_mut(&mut some.entries)
            .get_mut(&key)
            .unwrap()
            .set_watched(true);
        assert!(matches!(
            run_job(&catalogue, full()),
            Outcome::CatalogSaved { result: Ok(()), .. }
        ));
        let document = catalogue.library_file(&folder).unwrap();
        std::fs::remove_file(&document).unwrap();
        let partial = Job::SaveCatalog {
            file: dir.join(CATALOGUE_FOLDER),
            folder: folder.clone(),
            catalog: some,
            seq: 2,
        };
        match run_job(&catalogue, partial) {
            Outcome::CatalogSaved {
                seq: 2,
                result: Err(err),
                ..
            } => assert_eq!(err, crate::Core::catalogue::NO_DOCUMENT),
            _ => panic!("the save of some videos should have failed"),
        }
        assert!(!document.exists());
        // The window answers with the whole library, which writes the document again.
        assert!(matches!(
            run_job(&catalogue, full()),
            Outcome::CatalogSaved { result: Ok(()), .. }
        ));
        assert_eq!(catalogue.load(&folder).unwrap().catalog.entries.len(), 2);
        drop(catalogue);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_different_catalogue_folder_cannot_access_the_open_catalogue_or_delete_posters() {
        let dir = scratch_dir("wrong-catalogue");
        let catalogue = open_catalogue(&dir);
        let other = dir.join("other");
        let save = save_in(&other, &dir, catalog_with(1), 1);
        assert!(matches!(
            run_job(&catalogue, save),
            Outcome::CatalogSaved { result: Err(_), .. }
        ));
        assert!(!catalogue.load(&dir).unwrap().on_disk);
        let load = load_in(&other, &dir, 2);
        assert!(matches!(
            run_job(&catalogue, load),
            Outcome::CatalogLoaded {
                result: Err(LoadFailure::Catalog(_)),
                ..
            }
        ));
        let posters = dir.join("posters");
        let url = "https://image.tmdb.org/t/p/w342/cached.jpg";
        let cached = posters::cache_path(&posters, PosterKind::Movie, url);
        std::fs::create_dir_all(cached.parent().unwrap()).unwrap();
        std::fs::write(&cached, b"poster").unwrap();
        run_job(
            &catalogue,
            Job::ForgetPosters {
                file: other.join(CATALOGUE_FOLDER),
                folder: dir.clone(),
                posters,
                urls: vec![(PosterKind::Movie, url.into())],
            },
        );
        assert!(cached.is_file());
        drop(catalogue);
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn watched_edit(dir: &Path, film: usize, seq: u64) -> Job {
        let mut changes = catalog_with(film + 1);
        let target = format!("Film.{film}.mkv");
        changes.entries.retain(|key, _| key == &target);
        for record in changes.entries.values_mut() {
            record.set_watched(true);
        }
        let mut job = save_in(dir, dir, changes, seq);
        if let Job::SaveCatalog { catalog, .. } = &mut job {
            catalog.complete = false;
        }
        job
    }

    fn amend_first_movie(
        base: &CatalogUpdate,
        edit: impl FnOnce(&mut AxonCatalogRecord),
    ) -> CatalogUpdate {
        let mut batch = base.clone();
        let key = "Film.0.mkv";
        let mut row = base.entries[key].clone();
        edit(&mut row);
        batch.amendments = Some(Arc::new([(key.into(), row)].into()));
        batch
    }

    #[test]
    fn queue_checks_each_changed_identity_before_reusing_a_large_scan() {
        let Job::SaveCatalog { catalog, .. } = save("/films", 4099, 1) else {
            unreachable!()
        };
        let watched = amend_first_movie(&catalog, |row| row.set_watched(true));
        assert!(covers_pending_save(&watched, &catalog));
        let mut next = watched.clone();
        let last = catalog.entries.last_key_value().unwrap();
        let mut row = last.1.clone();
        row.set_poster_url("https://example.invalid/cover.jpg".into());
        Arc::make_mut(next.amendments.as_mut().unwrap()).insert(last.0.clone(), row.clone());
        assert!(covers_pending_save(&next, &watched));
        assert!(next.checked_key().is_ok());
        let mut stamp = *row.fingerprint();
        stamp.object = Some([1, 2]);
        row.set_fingerprint(stamp);
        Arc::make_mut(next.amendments.as_mut().unwrap()).insert(last.0.clone(), row);
        assert!(!covers_pending_save(&next, &watched));
        assert!(next.checked_key().is_err());
        let mut wrong_root = watched.clone();
        wrong_root.library_root = "/other".into();
        assert!(!covers_pending_save(&wrong_root, &watched));
    }

    #[test]
    fn equally_sized_edit_batches_must_match_through_the_last_key() {
        resources::worker_limit();
        let Job::SaveCatalog { mut catalog, .. } = save("/films", parallel::ROW_BATCH + 129, 1)
        else {
            unreachable!()
        };
        catalog.complete = false;
        let mut next = catalog.clone();
        let key = catalog.entries.last_key_value().unwrap().0;
        let row = Arc::make_mut(&mut next.entries).get_mut(key).unwrap();
        row.set_watched(true);
        assert!(covers_pending_save(&next, &catalog));
        assert!(next.checked_key().is_ok());

        next.amendments = Some(Arc::default());
        assert!(!covers_pending_save(&next, &catalog));
        next.amendments = None;
        next.root_identity.push('x');
        assert!(!covers_pending_save(&next, &catalog));
        next.root_identity = catalog.root_identity.clone();

        let mut stamp = *next.entries[key].fingerprint();
        stamp.object = Some([9, 42]);
        Arc::make_mut(&mut next.entries)
            .get_mut(key)
            .unwrap()
            .set_fingerprint(stamp);
        assert!(next.checked_key().is_ok());
        assert!(!covers_pending_save(&next, &catalog));

        let mut row = Arc::make_mut(&mut next.entries).remove(key).unwrap();
        row.set_fingerprint(*catalog.entries[key].fingerprint());
        Arc::make_mut(&mut next.entries).insert("Z.mkv".into(), row);
        assert_eq!(next.entries.len(), catalog.entries.len());
        assert!(!covers_pending_save(&next, &catalog));
    }

    #[test]
    fn queue_returns_replaced_and_completed_snapshots_for_release_after_unlocking() {
        let witness = |job: &Job| match job {
            Job::SaveCatalog { catalog, .. } => Arc::downgrade(&catalog.entries),
            _ => unreachable!(),
        };
        let mut queue = Queue::new(2);
        let first = save("/a", 3, 1);
        let replaced = witness(&first);
        assert!(queue.submit(first.lane(), first).is_none());
        let second = save("/a", 4, 2);
        let finished = witness(&second);
        let retired = queue.submit(second.lane(), second).unwrap();
        assert_eq!(replaced.strong_count(), 1);
        let (key, job) = queue.take().unwrap();
        assert!(matches!(job, Job::SaveCatalog { seq: 2, .. }));
        drop(job);
        let pending = load("/a", 3);
        queue.submit(pending.lane(), pending);
        let written = queue.finish(key).unwrap();
        assert_eq!(finished.strong_count(), 1);
        assert_eq!(queue.busy(), 0);
        let (key, job) = queue.take().unwrap();
        assert!(matches!(job, Job::LoadCatalog { load_id: 3, .. }));
        assert!(queue.finish(key).is_none());
        drop((retired, written));
        assert_eq!(replaced.strong_count(), 0);
        assert_eq!(finished.strong_count(), 0);
    }

    #[test]
    fn an_invalid_amendment_is_not_a_retry_of_the_valid_queued_snapshot() {
        let Job::SaveCatalog {
            file,
            folder,
            catalog,
            ..
        } = save("/films", 1, 1)
        else {
            unreachable!()
        };
        let watched = amend_first_movie(&catalog, |row| row.set_watched(true));
        let invalid = amend_first_movie(&catalog, |row| row.set_raw_filename("Wrong.mkv".into()));
        let job = |seq, catalog| Job::SaveCatalog {
            file: file.clone(),
            folder: folder.clone(),
            catalog,
            seq,
        };
        let mut jobs = VecDeque::new();
        enqueue(&mut jobs, job(1, catalog));
        enqueue(&mut jobs, job(2, watched.clone()));
        enqueue(&mut jobs, job(3, watched));
        assert_eq!(jobs.len(), 1);
        enqueue(&mut jobs, job(4, invalid));
        assert_eq!(jobs.len(), 2);
        let Job::SaveCatalog { seq, catalog, .. } = jobs.pop_front().unwrap() else {
            unreachable!()
        };
        assert_eq!(seq, 3);
        assert!(catalog.rows().next().unwrap().1.is_watched());
    }

    #[test]
    fn a_malformed_new_row_cannot_displace_valid_queued_changes() {
        let dir = scratch_dir("bad-queued-row");
        let catalogue = open_catalogue(&dir);
        for complete in [true, false] {
            let mut jobs = VecDeque::new();
            if complete {
                enqueue(&mut jobs, save_in(&dir, &dir, catalog_with(2), 1));
            } else {
                enqueue(&mut jobs, watched_edit(&dir, 0, 1));
            }
            let mut invalid = save_in(&dir, &dir, catalog_with(2), 2);
            if let Job::SaveCatalog { catalog, .. } = &mut invalid {
                catalog.complete = complete;
                let entries = Arc::make_mut(&mut catalog.entries);
                entries
                    .get_mut("Film.1.mkv")
                    .unwrap()
                    .set_fingerprint(FileFingerprint {
                        modified_subsec_nanos: 1_000_000_000,
                        ..Default::default()
                    });
            }
            enqueue(&mut jobs, invalid);
            assert_eq!(jobs.len(), 2);
            assert!(matches!(
                run_job(&catalogue, jobs.pop_front().unwrap()),
                Outcome::CatalogSaved {
                    seq: 1,
                    result: Ok(()),
                    ..
                }
            ));
            assert!(matches!(
                run_job(&catalogue, jobs.pop_front().unwrap()),
                Outcome::CatalogSaved {
                    seq: 2,
                    result: Err(_),
                    ..
                }
            ));
            let loaded = catalogue.load(&dir).unwrap();
            assert_eq!(loaded.catalog.entries.len(), 2);
            assert_eq!(loaded.catalog.entries["Film.0.mkv"].is_watched(), !complete);
        }
        drop(catalogue);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn poster_cleanup_must_stay_with_the_open_catalogue() {
        let dir = scratch_dir("poster-parent");
        let catalogue = open_catalogue(&dir);
        let elsewhere = dir.join("another-installation").join("posters");
        let url = "https://image.tmdb.org/t/p/w342/other.jpg";
        let cached = posters::cache_path(&elsewhere, PosterKind::Movie, url);
        std::fs::create_dir_all(cached.parent().unwrap()).unwrap();
        std::fs::write(&cached, b"other").unwrap();
        let clean = |posters| {
            run_job(
                &catalogue,
                Job::ForgetPosters {
                    file: catalogue.path().to_owned(),
                    folder: dir.clone(),
                    posters,
                    urls: vec![(PosterKind::Movie, url.to_owned())],
                },
            );
        };
        clean(elsewhere.clone());
        assert!(cached.is_file());
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let posters = dir.join("posters");
            symlink(&elsewhere, &posters).unwrap();
            clean(posters.clone());
            assert!(cached.is_file());
            std::fs::remove_file(&posters).unwrap();
            std::fs::create_dir(&posters).unwrap();
            symlink(elsewhere.join("movies"), posters.join("movies")).unwrap();
            clean(posters);
            assert!(cached.is_file());
        }
        drop(catalogue);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_later_edit_cannot_jump_ahead_of_an_intervening_save() {
        let dir = Path::new("/library");
        let mut jobs = VecDeque::new();
        enqueue(&mut jobs, watched_edit(dir, 0, 1));
        enqueue(&mut jobs, watched_edit(dir, 1, 2));
        enqueue(&mut jobs, save_in(dir, dir, catalog_with(2), 3));
        // The full snapshot clears both marks. An older edit after it would
        // incorrectly reinstate a mark.
        assert!(matches!(jobs.back(), Some(Job::SaveCatalog { seq: 3, .. })));
    }

    #[test]
    fn opening_checks_started_series_across_windows_in_catalogue_order() {
        resources::worker_limit();
        let mut catalog = catalog_with(2);
        let path = Path::new("Fern.S01E01.mkv");
        let episode = omdb::unmatched_record(
            &crate::Core::parser::parse_video_path(path, None),
            omdb::FileFacts::new(path, FileFingerprint::default()),
            0,
        );
        let last = parallel::ROW_BATCH + 7;
        for i in 0..=last {
            let key = format!("Show.{i:05}.mkv");
            let mut row = episode.clone();
            let AxonCatalogRecord::TvSeriesEpisode {
                series_imdb_id,
                series_tvdb_id,
                episode_number,
                ..
            } = &mut row
            else {
                unreachable!()
            };
            *episode_number = i as u32 + 1;
            // Only the penultimate record links the two providers.
            if i >= last - 1 {
                *series_imdb_id = "tt0000001".into();
            }
            if i < last {
                *series_tvdb_id = "42".into();
            }
            row.set_raw_filename(key.clone());
            row.set_file_path(key.clone());
            row.set_fingerprint(FileFingerprint {
                size_bytes: i as u64 + 1,
                ..Default::default()
            });
            catalog.entries.insert(key, row);
        }
        let mut untouched = episode;
        if let AxonCatalogRecord::TvSeriesEpisode { series_tvdb_id, .. } = &mut untouched {
            *series_tvdb_id = "55".into();
        }
        catalog.entries.insert("Untouched.mkv".into(), untouched);
        catalog.reindex_series();
        assert!(paths_on_open(&catalog).is_empty());
        catalog
            .entries
            .get_mut("Film.1.mkv")
            .unwrap()
            .set_watched(true);
        assert_eq!(
            paths_on_open(&catalog),
            [("Film.1.mkv".into(), FileFingerprint::default(), false)]
        );
        catalog
            .entries
            .get_mut(&format!("Show.{last:05}.mkv"))
            .unwrap()
            .set_watched(true);
        let expected: Vec<_> = catalog
            .entries
            .iter()
            .filter(|(key, _)| key.starts_with("Show.") || key.as_str() == "Film.1.mkv")
            .map(|(key, row)| (key.clone(), *row.fingerprint(), false))
            .collect();
        assert!(paths_on_open(&catalog).iter().eq(&expected));
        for (key, row) in &mut catalog.entries {
            if key.starts_with("Show.") {
                row.set_watched(true);
            }
        }
        assert!(paths_on_open(&catalog).iter().eq(&expected));
    }

    #[test]
    fn opening_a_library_checks_watched_paths_before_the_first_view_without_erasing_history() {
        let dir = scratch_dir("watched-on-open");
        let catalogue = open_catalogue(&dir);
        let mut catalog = catalog_with(3);
        catalog.root_identity = crate::Core::media_identity::root_id(&dir).unwrap();
        for i in 0..3 {
            let name = format!("Film.{i}.mkv");
            let file = dir.join(&name);
            std::fs::write(&file, b"movie file").unwrap();
            let row = catalog.entries.get_mut(&name).unwrap();
            row.set_watched(i != 2);
            row.set_fingerprint(crate::Core::scanner::compute_fingerprint(&file).unwrap());
        }
        let fp = *catalog.entries["Film.0.mkv"].fingerprint();
        assert!(matches!(
            run_job(&catalogue, save_in(&dir, &dir, catalog, 1)),
            Outcome::CatalogSaved { result: Ok(_), .. }
        ));
        std::fs::remove_file(dir.join("Film.0.mkv")).unwrap();
        std::fs::remove_file(dir.join("Film.2.mkv")).unwrap();
        let Outcome::CatalogLoaded {
            absent_on_open,
            result: Ok(original),
            ..
        } = run_job(&catalogue, load_in(&dir, &dir, 2))
        else {
            panic!("expected a library load")
        };
        assert_eq!(absent_on_open, vec![("Film.0.mkv".into(), fp)]);
        assert_eq!(original.catalog.entries.len(), 3);
        assert!(original.catalog.entries["Film.0.mkv"].is_watched());
        assert!(original.catalog.entries["Film.1.mkv"].is_watched());
        assert!(catalogue.load(&dir).unwrap().catalog.entries["Film.0.mkv"].is_watched());
        drop(catalogue);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn opening_a_library_on_a_fat32_drive_drops_the_numbers_an_earlier_version_saved() {
        let dir = scratch_dir("fat32-on-open");
        let library = dir.join("Library");
        std::fs::create_dir(&library).unwrap();
        let catalogue = open_catalogue(&dir);
        let mut catalog = catalog_with(2);
        catalog.root_identity = media_identity::root_id(&library).unwrap();
        for i in 0..2 {
            let name = format!("Film.{i}.mkv");
            let file = library.join(&name);
            std::fs::write(&file, b"movie file").unwrap();
            let row = catalog.entries.get_mut(&name).unwrap();
            row.set_watched(true);
            row.set_file_path(file.to_str().unwrap().into());
            let stamp = crate::Core::scanner::compute_fingerprint(&file).unwrap();
            let [drive, number] = stamp.object.unwrap();
            // The drive was connected again since.
            row.set_fingerprint(stamp.with_object(Some([drive, number ^ 1])));
        }
        let saved_as = catalog.root_identity.clone();
        assert!(matches!(
            run_job(&catalogue, save_in(&dir, &library, catalog, 1)),
            Outcome::CatalogSaved { result: Ok(_), .. }
        ));
        media_identity::pretend_fat(&library);
        for round in 0..2 {
            let Outcome::CatalogLoaded {
                absent_on_open,
                result: Ok(loaded),
                ..
            } = run_job(&catalogue, load_in(&dir, &library, 2 + round))
            else {
                panic!("expected a library load")
            };
            assert!(absent_on_open.is_empty(), "no video counts as replaced");
            let catalog = loaded.catalog;
            assert_ne!(catalog.root_identity, saved_as);
            assert!(media_identity::same_root(&saved_as, &catalog.root_identity));
            for row in catalog.entries.values() {
                assert_eq!(row.fingerprint().object, None);
                assert!(row.is_watched());
            }
            // The document agrees, so a watched mark can be saved on its own.
            let written = catalogue.load(&library).unwrap().catalog;
            assert_eq!(written.entries, catalog.entries);
            assert_eq!(written.root_identity, catalog.root_identity);
            let mut row = catalog.entries["Film.0.mkv"].clone();
            row.set_shelf_genre(format!("Shelf {round}"));
            let edit = CatalogUpdate {
                library_root: catalog.library_root.clone(),
                root_identity: catalog.root_identity.clone(),
                entries: Arc::new(std::collections::BTreeMap::from([(
                    "Film.0.mkv".to_owned(),
                    row,
                )])),
                amendments: None,
                complete: false,
            };
            assert_eq!(catalogue.save(&edit), Ok(1));
        }
        drop(catalogue);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn opening_skips_missing_next_episodes_and_removes_finished_shows_from_continue_watching() {
        check_continue_on_open(false);
    }

    #[test]
    fn reopening_skips_changed_episodes_without_overwriting_saved_progress() {
        check_continue_on_open(true);
    }

    fn check_continue_on_open(changed: bool) {
        let dir = scratch_dir("continue-on-open");
        let catalogue = open_catalogue(&dir);
        let mut catalog = AxonDirectoryCatalog {
            root_identity: crate::Core::media_identity::root_id(&dir).unwrap(),
            ..Default::default()
        };
        let first = "Fern.S01E01.mkv";
        let next = "Fern.S01E02.mkv";
        let last = "Fern.S01E03.mkv";
        let untouched = "Valley.S01E01.mkv";
        for key in [first, next, last, untouched] {
            let path = dir.join(key);
            std::fs::write(&path, b"episode").unwrap();
            let mut row = omdb::unmatched_record(
                &crate::Core::parser::parse_video_path(&path, None),
                omdb::FileFacts::new(
                    &path,
                    crate::Core::scanner::compute_fingerprint(&path).unwrap(),
                ),
                0,
            );
            row.set_watched(key == first);
            catalog.entries.insert(key.to_owned(), row);
        }
        assert!(matches!(
            run_job(&catalogue, save_in(&dir, &dir, catalog, 1)),
            Outcome::CatalogSaved { result: Ok(_), .. }
        ));
        std::fs::remove_file(dir.join(untouched)).unwrap();
        for (removed, count) in [(next, 1), (last, 0)] {
            if changed {
                std::fs::write(dir.join(removed), b"changed video").unwrap();
            } else {
                std::fs::remove_file(dir.join(removed)).unwrap();
            }
            let Outcome::CatalogLoaded {
                absent_on_open,
                result: Ok(loaded),
                ..
            } = run_job(&catalogue, load_in(&dir, &dir, 2))
            else {
                panic!("expected a library load")
            };
            let mut catalog = loaded.catalog;
            assert_eq!(catalog.entries.len(), 4);
            assert!(catalog.entries[first].is_watched());
            let mut missing = Default::default();
            for (key, stamp) in absent_on_open {
                assert!(crate::Core::visibility::set_file_visibility(
                    &mut catalog.entries,
                    &mut missing,
                    &key,
                    stamp,
                    true
                ));
            }
            catalog.reindex_series();
            assert!(catalog.entries.contains_key(untouched));
            assert!(missing.contains_key(next));
            assert_eq!(missing[removed].fingerprint().size_bytes, 7);
            assert_eq!(crate::Core::shelf::partly_watched_count(&catalog), count);
            if count == 1 {
                let group = catalog.series_links.key(&catalog.entries[first]).unwrap();
                assert_eq!(
                    crate::Core::shelf::next_episode(&catalog, &group).unwrap(),
                    last
                );
            }
        }
        drop(catalogue);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn partial_edits_preserve_the_initial_snapshot_and_other_queued_edits() {
        let dir = scratch_dir("pending-edits");
        let catalogue = open_catalogue(&dir);
        let mut jobs = VecDeque::new();
        enqueue(&mut jobs, save_in(&dir, &dir, catalog_with(3), 1));
        enqueue(&mut jobs, watched_edit(&dir, 0, 2));
        enqueue(&mut jobs, watched_edit(&dir, 1, 3));
        enqueue(&mut jobs, load_in(&dir, &dir, 4));
        for expected in 1..=3 {
            assert!(matches!(
                run_job(&catalogue, jobs.pop_front().unwrap()),
                Outcome::CatalogSaved { seq, result: Ok(_), .. } if seq == expected
            ));
        }
        let Outcome::CatalogLoaded {
            result: Ok(loaded), ..
        } = run_job(&catalogue, jobs.pop_front().unwrap())
        else {
            panic!("expected the queued reload to succeed");
        };
        let records = loaded.catalog.entries;
        assert_eq!(records.len(), 3);
        assert!(records["Film.0.mkv"].is_watched());
        assert!(records["Film.1.mkv"].is_watched());
        assert!(!records["Film.2.mkv"].is_watched());
        drop(catalogue);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_failed_scan_cannot_swallow_a_queued_match_and_watched_mark() {
        const URL: &str = "https://example.invalid/other-film.jpg";

        for failed_scan in [true, false] {
            let dir = scratch_dir("edit-before-scan");
            let mut initial = catalog_with(2);
            initial
                .entries
                .get_mut("Film.1.mkv")
                .unwrap()
                .set_poster_url(URL.into());
            assert!(matches!(
                run_job(&open_catalogue(&dir), save_in(&dir, &dir, initial, 1)),
                Outcome::CatalogSaved { result: Ok(()), .. }
            ));
            let catalogue = open_catalogue(&dir);
            let mut snapshot = catalogue.load(&dir).unwrap().catalog;
            let first = snapshot.entries.get_mut("Film.0.mkv").unwrap();
            first.set_watched(true);
            first.set_manual_match(true);
            let AxonCatalogRecord::Movie { imdb_id, .. } = first else {
                unreachable!();
            };
            *imdb_id = "tt1234567".into();
            let expected = first.clone();
            // The edit and scan now cover the same single row. Only the
            // full scan has to remove the other film and release its poster.
            snapshot.entries.remove("Film.1.mkv");
            let mut change = save_in(&dir, &dir, snapshot.clone(), 2);
            if let Job::SaveCatalog { catalog, .. } = &mut change {
                catalog.complete = false;
            }
            let mut scan = save_in(&dir, &dir, snapshot, 3);
            if failed_scan && let Job::SaveCatalog { catalog, .. } = &mut scan {
                // The scan cannot be written: its film no longer matches its place.
                Arc::make_mut(&mut catalog.entries)
                    .get_mut("Film.0.mkv")
                    .unwrap()
                    .set_raw_filename("Film.9.mkv".into());
            }
            let mut jobs = VecDeque::new();
            enqueue(&mut jobs, change);
            enqueue(&mut jobs, scan);
            assert_eq!(jobs.len(), 2);
            assert!(matches!(
                run_job(&catalogue, jobs.pop_front().unwrap()),
                Outcome::CatalogSaved {
                    seq: 2,
                    result: Ok(()),
                    ..
                }
            ));
            assert!(matches!(
                run_job(&catalogue, jobs.pop_front().unwrap()),
                Outcome::CatalogSaved { seq: 3, result, .. } if result.is_err() == failed_scan
            ));
            drop(catalogue);
            let loaded = open_catalogue(&dir).load(&dir).unwrap().catalog;
            assert_eq!(loaded.entries["Film.0.mkv"], expected);
            assert_eq!(loaded.entries.contains_key("Film.1.mkv"), failed_scan);
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    #[test]
    fn a_stale_edit_cannot_displace_a_valid_queued_save_of_the_same_key() {
        let dir = scratch_dir("stale-edit");
        let catalogue = open_catalogue(&dir);
        assert!(matches!(
            run_job(&catalogue, save_in(&dir, &dir, catalog_with(1), 1)),
            Outcome::CatalogSaved { result: Ok(_), .. }
        ));
        let mut jobs = VecDeque::new();
        enqueue(&mut jobs, watched_edit(&dir, 0, 2));
        let mut stale = watched_edit(&dir, 0, 3);
        if let Job::SaveCatalog { catalog, .. } = &mut stale {
            let record = Arc::make_mut(&mut catalog.entries)
                .get_mut("Film.0.mkv")
                .unwrap();
            record.set_fingerprint(FileFingerprint {
                size_bytes: 42,
                ..Default::default()
            });
        }
        enqueue(&mut jobs, stale);
        assert!(matches!(
            run_job(&catalogue, jobs.pop_front().unwrap()),
            Outcome::CatalogSaved {
                seq: 2,
                result: Ok(_),
                ..
            }
        ));
        assert!(matches!(
            run_job(&catalogue, jobs.pop_front().unwrap()),
            Outcome::CatalogSaved {
                seq: 3,
                result: Err(_),
                ..
            }
        ));
        drop(catalogue);
        let reopened = open_catalogue(&dir);
        assert!(reopened.load(&dir).unwrap().catalog.entries["Film.0.mkv"].is_watched());
        drop(reopened);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_stale_additional_row_cannot_roll_back_a_valid_queued_edit() {
        for missing in [false, true] {
            let dir = scratch_dir("expanded-edit");
            let catalogue = open_catalogue(&dir);
            let initial = catalog_with(if missing { 1 } else { 2 });
            assert!(matches!(
                run_job(&catalogue, save_in(&dir, &dir, initial, 1)),
                Outcome::CatalogSaved { result: Ok(()), .. }
            ));
            let mut jobs = VecDeque::new();
            enqueue(&mut jobs, watched_edit(&dir, 0, 2));
            let mut expanded = catalog_with(2);
            for row in expanded.entries.values_mut() {
                row.set_watched(true);
            }
            if !missing {
                expanded
                    .entries
                    .get_mut("Film.1.mkv")
                    .unwrap()
                    .set_fingerprint(FileFingerprint {
                        size_bytes: 42,
                        ..Default::default()
                    });
            }
            let mut edit = save_in(&dir, &dir, expanded, 3);
            if let Job::SaveCatalog { catalog, .. } = &mut edit {
                catalog.complete = false;
            }
            enqueue(&mut jobs, edit);
            enqueue(&mut jobs, load_in(&dir, &dir, 4));
            assert!(matches!(
                run_job(&catalogue, jobs.pop_front().unwrap()),
                Outcome::CatalogSaved {
                    seq: 2,
                    result: Ok(()),
                    ..
                }
            ));
            assert!(matches!(
                run_job(&catalogue, jobs.pop_front().unwrap()),
                Outcome::CatalogSaved {
                    seq: 3,
                    result: Err(_),
                    ..
                }
            ));
            let Outcome::CatalogLoaded {
                result: Ok(loaded), ..
            } = run_job(&catalogue, jobs.pop_front().unwrap())
            else {
                panic!("expected a successful reload");
            };
            let rows = loaded.catalog.entries;
            assert!(rows["Film.0.mkv"].is_watched());
            assert_eq!(
                rows.get("Film.1.mkv").map(|r| r.is_watched()),
                (!missing).then_some(false)
            );
            drop(catalogue);
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    #[test]
    fn coalesced_edits_keep_unsaved_changes_and_untouched_records() {
        let dir = scratch_dir("edits");
        let catalogue = open_catalogue(&dir);
        let initial = save_in(&dir, &dir, catalog_with(3), 1);
        assert!(matches!(
            run_job(&catalogue, initial),
            Outcome::CatalogSaved { result: Ok(_), .. }
        ));

        let mut jobs = VecDeque::new();
        for count in 1..=2 {
            // Updating the same two rows introduces no new dependency.
            let mut changed = catalog_with(2);
            for record in changed.entries.values_mut().take(count) {
                record.set_watched(true);
            }
            let mut edit = save_in(&dir, &dir, changed, count as u64 + 1);
            if let Job::SaveCatalog { catalog, .. } = &mut edit {
                catalog.complete = false;
            }
            enqueue(&mut jobs, edit);
        }
        assert_eq!(jobs.len(), 1);
        let saved = run_job(&catalogue, jobs.pop_front().unwrap());
        assert!(matches!(
            saved,
            Outcome::CatalogSaved {
                seq: 3,
                result: Ok(_),
                ..
            }
        ));
        let records = catalogue.load(&dir).unwrap().catalog.entries;
        assert_eq!(records.len(), 3);
        assert!(records["Film.0.mkv"].is_watched());
        assert!(records["Film.1.mkv"].is_watched());
        assert!(!records["Film.2.mkv"].is_watched());
        drop(catalogue);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn delayed_acknowledgements_do_not_replay_saved_edits_over_external_changes() {
        let dir = scratch_dir("delayed-settings");
        let catalogue = open_catalogue(&dir);
        let path = dir.join("settings.axn2");
        let mut changes = SettingsChanges::default();
        let mut local = AppConfig {
            omdb_api_key: "initial".into(),
            ..AppConfig::default()
        };
        changes.changed(Setting::OmdbApiKey);
        let first = library_save(&mut changes, &mut local, &path);
        // Queue another save before the UI receives the result of the first.
        local.large_covers = true;
        changes.changed(Setting::LargeCovers);
        let (number, patch) = changes.save(&local);
        let second = Job::SaveConfig {
            path: path.clone(),
            patch,
            number,
            announce: false,
        };
        assert!(matches!(
            run_job(&catalogue, first),
            Outcome::ConfigSaved { result: Ok(_), .. }
        ));
        let mut external = AppConfig {
            omdb_api_key: "replacement".into(),
            ..AppConfig::default()
        };
        axon_store::save_app_config_unchecked_for_test(&external, &path);
        assert!(matches!(
            run_job(&catalogue, second),
            Outcome::ConfigSaved { result: Ok(_), .. }
        ));
        external.large_covers = true;
        assert_eq!(axon_store::load_app_config_from(&path).config, external);
        drop(catalogue);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_coalesced_save_still_writes_every_uncommitted_setting() {
        let dir = scratch_dir("coalesced-settings");
        let catalogue = open_catalogue(&dir);
        let path = dir.join("settings.axn2");
        axon_store::save_app_config_unchecked_for_test(&AppConfig::default(), &path);
        let mut changes = SettingsChanges::default();
        let mut local = AppConfig::default();
        let mut jobs = VecDeque::new();
        enqueue(&mut jobs, library_save(&mut changes, &mut local, &path));
        local.large_covers = true;
        changes.changed(Setting::LargeCovers);
        let (number, patch) = changes.save(&local);
        enqueue(
            &mut jobs,
            Job::SaveConfig {
                path: path.clone(),
                patch,
                number,
                announce: false,
            },
        );
        assert_eq!(jobs.len(), 1);
        let saved = run_job(&catalogue, jobs.pop_front().unwrap());
        assert!(matches!(saved, Outcome::ConfigSaved { result: Ok(_), .. }));
        assert_eq!(axon_store::load_app_config_from(&path).config, local);
        drop(catalogue);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_silent_settings_save_keeps_an_announcement_it_replaces() {
        let mut jobs = VecDeque::new();
        enqueue(&mut jobs, config_save("old", true));
        enqueue(&mut jobs, config_save("new", false));
        assert_eq!(describe(&jobs), ["config new true"]);
        enqueue(&mut jobs, config_save("newer", false));
        assert_eq!(describe(&jobs), ["config newer true"]);
    }

    #[test]
    fn only_the_newest_queued_load_is_kept_in_a_lane() {
        let mut jobs = VecDeque::new();
        enqueue(&mut jobs, load("/a", 1));
        enqueue(&mut jobs, save("/a", 1, 1));
        enqueue(&mut jobs, load("/a", 2));
        assert_eq!(describe(&jobs), ["save /a #1", "load /a #2"]);
    }

    #[test]
    fn only_writes_run_at_exit() {
        let jobs = [load("/a", 1), save("/x", 1, 1), config_save("k", false)];
        let kept: Vec<String> = jobs
            .iter()
            .filter(|j| j.runs_at_exit())
            .map(describe_job)
            .collect();
        assert_eq!(kept, ["save /x #1", "config k false"]);
    }

    #[test]
    fn shutdown_keeps_a_waiter_for_retained_writes_even_after_a_failed_spawn() {
        let mut state = State {
            libraries: Queue::new(2),
            settings: Queue::new(1),
            sampled: None,
            uncommitted: HashMap::new(),
            closed: false,
        };
        for job in [
            save("/a", 1, 1),
            save("/b", 1, 2),
            load("/c", 3),
            save("/d", 1, 4),
        ] {
            state.libraries.submit(job.lane(), job);
        }
        assert_eq!(state.reserve(Pool::Libraries), 3);
        state.libraries.take().unwrap();
        state.libraries.take().unwrap();
        state.libraries.workers -= 1; // the third thread could not start
        assert_eq!(state.begin_shutdown(), 1);
        assert!(state.closed);
        assert!(state.libraries.take().is_none());
        assert!(state.wait_for_capacity(Pool::Libraries));
        assert!(!state.wait_for_capacity(Pool::Settings));
        state.libraries.limit = 3;
        let (_, job) = state.libraries.take().unwrap();
        assert!(matches!(job, Job::SaveCatalog { seq: 4, .. }));
        assert!(state.libraries.ready.is_empty());
        assert!(!state.wait_for_capacity(Pool::Libraries));
    }

    #[test]
    fn a_waiting_disk_worker_can_resume_an_independent_lane_without_a_new_submission() {
        let mut q = Queue::new(2);
        for (i, folder) in ["/a", "/b", "/c", "/d"].into_iter().enumerate() {
            let job = save(folder, 1, i as u64);
            q.submit(job.lane(), job);
        }
        // Two slow drives and one waiting thread. The waiting thread must
        // neither occupy the third lane nor trigger a fourth reservation.
        assert_eq!(q.reserve(8), 3);
        let (a, _) = q.take().unwrap();
        let (b, _) = q.take().unwrap();
        assert_eq!(q.busy(), 2);
        assert!(q.take().is_none());
        assert_eq!(q.reserve(8), 0);
        let later = save("/a", 1, 4);
        q.submit(later.lane(), later);
        assert_eq!(q.busy(), 2);
        assert_eq!(q.reserve(8), 0);

        // The scan gives back its helpers. C and D can start even while
        // both earlier writes remain blocked. A's second save must wait.
        q.limit = 8;
        let (c, _) = q.take().unwrap();
        assert_eq!(c, save("/c", 1, 2).lane());
        assert_eq!(q.reserve(8), 1);
        let (d, _) = q.take().unwrap();
        assert_eq!(d, save("/d", 1, 3).lane());
        assert!(q.take().is_none());
        q.limit = 2;
        q.finish(a.clone());
        assert!(q.take().is_none());
        q.finish(b);
        assert!(q.take().is_none());
        q.finish(c);
        let (again, job) = q.take().unwrap();
        assert_eq!(again, a);
        assert!(matches!(job, Job::SaveCatalog { seq: 4, .. }));
        q.finish(again);
        q.finish(d);
        assert_eq!(q.busy(), 0);
        assert!(q.ready.is_empty());
    }

    #[test]
    fn changing_disk_capacity_preserves_fifo_and_rotates_busy_libraries() {
        let mut queue = Queue::new(2);
        let submit = |q: &mut Queue, folder, seq| {
            let job = save(folder, 1, seq);
            q.submit(job.lane(), job);
        };
        for (i, folder) in ["/a", "/b", "/c", "/d"].into_iter().enumerate() {
            submit(&mut queue, folder, i as u64);
        }
        assert_eq!(queue.reserve(queue.limit), 2);
        let (a, _) = queue.take().unwrap();
        let (b, _) = queue.take().unwrap();
        submit(&mut queue, "/a", 4);
        assert_eq!(queue.reserve(queue.limit), 0);
        queue.limit = 3;
        assert_eq!(queue.reserve(queue.limit), 1);
        let (c, _) = queue.take().unwrap();
        assert_eq!(c, save("/c", 1, 2).lane());

        // Retire a worker after finishing A. B and C still own their lanes,
        // and D was waiting before A became eligible for a second turn.
        queue.limit = 2;
        queue.finish(a.clone());
        assert!(queue.take().is_none());
        queue.workers -= 1;
        queue.finish(b);
        let (d, _) = queue.take().unwrap();
        assert_eq!(d, save("/d", 1, 3).lane());
        queue.finish(c);
        let (again, job) = queue.take().unwrap();
        assert_eq!(a, again);
        assert!(matches!(job, Job::SaveCatalog { seq: 4, .. }));
        queue.finish(again);
        queue.finish(d);
        assert!(queue.lanes.is_empty() && queue.ready.is_empty());
    }

    #[test]
    fn dropping_queued_loads_prunes_only_idle_lanes_and_retains_pending_saves() {
        let mut queue = Queue::new(2);
        for job in [
            load("/open", 1),
            load("/gone", 2),
            load("/save", 3),
            save("/save", 1, 4),
        ] {
            queue.submit(job.lane(), job);
        }
        let (open, _) = queue.take().unwrap();
        queue.retain(Job::runs_at_exit);
        assert!(queue.lanes.contains_key(&open));
        queue.finish(open);
        let (remaining, job) = queue.take().unwrap();
        assert!(matches!(job, Job::SaveCatalog { seq: 4, .. }));
        queue.finish(remaining);
        assert!(queue.take().is_none());
        assert!(queue.lanes.is_empty());
    }

    #[test]
    fn saturated_disk_workers_leave_settings_available_and_drain_every_save() {
        let gate = Arc::new(Gate::default());
        let wait = Arc::clone(&gate);
        let (started, ready) = mpsc::channel();
        let (tx, rx) = mpsc::channel();
        let disk = DiskWorker::with_runner(
            move |outcome| tx.send(outcome).unwrap(),
            move |job| {
                if matches!(job, Job::SaveCatalog { .. }) {
                    started.send(()).unwrap();
                    wait.wait();
                }
                failure_outcome(&job, "not run")
            },
        );
        // Two or more busy libraries, with extra lanes waiting for a worker.
        // Even a library at the settings folder cannot block the settings file.
        disk.submit(save("/cfg", 1, 0));
        for i in 1..24 {
            disk.submit(save(&format!("/films-{i}"), 1, i));
        }
        let started = (0..2).all(|_| ready.recv_timeout(Duration::from_secs(10)).is_ok());
        let (reserved, waiting) = {
            let state = disk.shared.lock();
            (state.libraries.workers, state.libraries.ready.len())
        };
        disk.submit(config_save("k", false));
        let config = rx.recv_timeout(Duration::from_secs(10));
        gate.open();
        assert!(started && (2..=8).contains(&reserved) && waiting >= 16);
        assert!(matches!(config, Ok(Outcome::ConfigSaved { .. })));
        assert!(disk.shutdown());
        let mut saved = rx
            .try_iter()
            .map(|outcome| match outcome {
                Outcome::CatalogSaved { seq, .. } => seq,
                _ => panic!("expected a catalogue save"),
            })
            .collect::<Vec<_>>();
        saved.sort_unstable();
        assert_eq!(saved, (0..24).collect::<Vec<_>>());
    }

    #[test]
    fn a_stuck_folder_does_not_hold_up_other_folders() {
        let gate = Arc::new(Gate::default());
        let (disk, rx) = gated_worker(gate.clone());
        disk.submit(save("/stuck", 1, 1));
        disk.submit(save("/fine", 1, 2));
        disk.submit(config_save("k", true));
        let mut first_two = [next(&rx), next(&rx)];
        first_two.sort();
        assert_eq!(first_two, ["config saved", "saved /fine #2"]);
        assert!(
            rx.recv_timeout(Duration::from_millis(200)).is_err(),
            "the stuck folder must still be waiting"
        );
        gate.open();
        assert_eq!(next(&rx), "saved /stuck #1");
        assert!(disk.shutdown());
    }

    #[test]
    fn shutdown_stops_waiting_for_a_stuck_folder_at_the_deadline() {
        let gate = Arc::new(Gate::default());
        let (disk, rx) = gated_worker(gate.clone());
        disk.submit(save("/stuck", 1, 1));
        disk.submit(save("/fine", 1, 2));
        assert_eq!(next(&rx), "saved /fine #2");
        let started = Instant::now();
        assert!(!disk.shutdown_within(Duration::from_millis(300)));
        let waited = started.elapsed();
        assert!(
            waited >= Duration::from_millis(250) && waited < Duration::from_secs(5),
            "{waited:?}"
        );
        gate.open(); // let the abandoned thread end
    }

    #[test]
    fn a_newer_load_drops_a_load_queued_in_another_lane() {
        let gate = Arc::new(Gate::default());
        let (disk, rx) = gated_worker(gate.clone());
        disk.submit(save("/stuck", 1, 1));
        disk.submit(load("/stuck", 1)); // waits behind the stuck save
        disk.submit(load("/other", 2)); // supersedes it
        assert_eq!(next(&rx), "loaded /other #2");
        gate.open();
        assert_eq!(next(&rx), "saved /stuck #1");
        assert!(
            rx.recv_timeout(Duration::from_millis(300)).is_err(),
            "the superseded load must not run"
        );
        assert!(disk.shutdown());
    }

    #[test]
    fn lane_threads_end_when_idle_and_start_again_on_demand() {
        let (disk, rx) = gated_worker(Arc::new(Gate::default()));
        disk.submit(save("/a", 1, 1));
        assert_eq!(next(&rx), "saved /a #1");
        wait_until_idle(&disk);
        disk.submit(save("/a", 1, 2));
        assert_eq!(next(&rx), "saved /a #2");
        wait_until_idle(&disk);
        assert!(disk.shutdown());
    }

    #[test]
    fn no_jobs_are_accepted_after_shutdown_began() {
        let (tx, rx) = mpsc::channel();
        let mut disk = DiskWorker::with_runner(
            move |outcome| {
                let _ = tx.send(outcome);
            },
            |job: Job| failure_outcome(&job, "not run"),
        );
        assert!(disk.close(Duration::from_secs(1)));
        disk.submit(save("/a", 1, 1));
        assert!(rx.recv_timeout(Duration::from_millis(200)).is_err());
    }

    #[test]
    fn saves_are_flushed_on_shutdown_and_the_newest_snapshot_wins() {
        let dir = scratch_dir("flush");
        let (disk, rx, catalogue) = worker(&dir);
        for n in 1..=20 {
            disk.submit(save_in(&dir, &dir, catalog_with(n), n as u64));
        }
        assert!(disk.shutdown());
        let outcomes: Vec<Outcome> = rx.try_iter().collect();
        assert!(
            !outcomes.is_empty() && outcomes.len() < 20,
            "{} writes for 20 saves",
            outcomes.len()
        );
        match outcomes.last().unwrap() {
            Outcome::CatalogSaved { seq, result, .. } => {
                assert_eq!(*seq, 20);
                assert!(result.is_ok(), "{result:?}");
            }
            other => panic!("unexpected {other:?}"),
        }
        let loaded = catalogue.load(&dir).unwrap();
        assert_eq!(loaded.catalog.entries.len(), 20);
        drop(catalogue);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn libraries_saved_in_their_own_lanes_all_keep_their_newest_catalog() {
        let dir = scratch_dir("two-libraries");
        let (first, second) = (dir.join("first"), dir.join("second"));
        std::fs::create_dir_all(&first).unwrap();
        std::fs::create_dir_all(&second).unwrap();
        let (disk, rx, catalogue) = worker(&dir);
        // Both lanes write to the same catalogue folder, each to its own library's document.
        for n in 1..=30 {
            disk.submit(save_in(&dir, &first, catalog_with(n), n as u64));
            disk.submit(save_in(&dir, &second, catalog_with(n + 100), n as u64));
            if n % 5 == 0 {
                thread::sleep(Duration::from_millis(2));
            }
        }
        assert!(disk.shutdown());
        for outcome in rx.try_iter() {
            if let Outcome::CatalogSaved { result, .. } = outcome {
                assert_eq!(result, Ok(()));
            }
        }
        assert_eq!(catalogue.load(&first).unwrap().catalog.entries.len(), 30);
        assert_eq!(catalogue.load(&second).unwrap().catalog.entries.len(), 130);
        drop(catalogue);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_load_queued_after_a_save_reads_what_was_saved() {
        let dir = scratch_dir("load");
        let (disk, rx, _) = worker(&dir);
        disk.submit(save_in(&dir, &dir, catalog_with(5), 1));
        disk.submit(load_in(&dir, &dir, 9));
        match rx.recv_timeout(Duration::from_secs(30)).unwrap() {
            Outcome::CatalogSaved { result, .. } => assert_eq!(result, Ok(())),
            other => panic!("unexpected {other:?}"),
        }
        match rx.recv_timeout(Duration::from_secs(30)).unwrap() {
            Outcome::CatalogLoaded {
                load_id, result, ..
            } => {
                assert_eq!(load_id, 9);
                let loaded = result.unwrap();
                assert_eq!(loaded.catalog.entries.len(), 5);
                assert!(loaded.on_disk);
            }
            other => panic!("unexpected {other:?}"),
        }
        assert!(disk.shutdown());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_library_replaced_by_a_file_is_not_reported_as_missing() {
        let dir = scratch_dir("replaced-folder");
        let catalogue = open_catalogue(&dir);
        let folder = dir.join("library");
        std::fs::write(&folder, b"regular file").unwrap();
        match run_job(&catalogue, load_in(&dir, &folder, 1)) {
            Outcome::CatalogLoaded {
                result: Err(LoadFailure::Catalog(reason)),
                ..
            } => assert!(reason.contains("no longer a folder")),
            other => panic!("unexpected {other:?}"),
        }
        assert!(!catalogue.load(&folder).unwrap().on_disk);
        drop(catalogue);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn failures_are_reported_and_each_lane_keeps_its_order() {
        let missing = std::env::temp_dir().join(format!(
            "kinochest-disk-missing-{}/nested/deeper",
            std::process::id()
        ));
        let config_dir = scratch_dir("config");
        let (disk, rx, _) = worker(&config_dir);
        // One save targets the wrong catalogue folder. The load points at the right
        // catalogue but its library folder is unavailable.
        disk.submit(save_in(&missing, &missing, catalog_with(1), 7));
        disk.submit(load_in(&config_dir, &missing, 3));
        disk.submit(defaults_save(config_dir.join("settings.axn2")));
        let outcomes: Vec<Outcome> = (0..3)
            .map(|_| rx.recv_timeout(Duration::from_secs(30)).expect("outcome"))
            .collect();
        assert!(disk.shutdown());
        // Both jobs on the missing folder fail, in the order they were queued; the settings save
        // runs in its own lane and succeeds.
        let mut missing_lane = Vec::new();
        for outcome in &outcomes {
            match outcome {
                Outcome::CatalogSaved { seq, result, .. } => {
                    assert_eq!(*seq, 7);
                    assert!(result.is_err());
                    missing_lane.push("saved");
                }
                Outcome::CatalogLoaded { result, .. } => {
                    assert!(matches!(result, Err(LoadFailure::FolderMissing)));
                    missing_lane.push("loaded");
                }
                Outcome::ConfigSaved { result, .. } => {
                    assert!(matches!(result, Ok(saved) if saved.notice.is_none()));
                }
                other => panic!("unexpected {other:?}"),
            }
        }
        assert_eq!(missing_lane, ["saved", "loaded"]);
        std::fs::remove_dir_all(&config_dir).ok();
    }

    #[test]
    fn the_posters_of_deleted_videos_go_after_the_save_unless_another_library_shows_them() {
        let dir = scratch_dir("forget-posters");
        let posters = dir.join("posters");
        std::fs::create_dir_all(posters.join("movies")).unwrap();
        let film = |i: usize| format!("https://image.tmdb.org/t/p/w342/film{i}.jpg");
        let cached = |i: usize| posters::cache_path(&posters, PosterKind::Movie, &film(i));
        let (movies, copies) = (dir.join("movies"), dir.join("copies"));
        // Two films in one library; the first is also in another library, with the same poster.
        let mut both = catalog_with(2);
        for (i, record) in both.entries.values_mut().enumerate() {
            record.set_poster_url(film(i));
        }
        let mut copy = catalog_with(1);
        copy.entries
            .values_mut()
            .for_each(|record| record.set_poster_url(film(0)));
        let (disk, rx, _) = worker(&dir);
        disk.submit(save_in(&dir, &movies, both, 1));
        disk.submit(save_in(&dir, &copies, copy, 1));
        for _ in 0..2 {
            assert!(next(&rx).starts_with("saved "));
        }
        for i in [0, 1] {
            std::fs::write(cached(i), b"poster").unwrap();
        }
        // Delete takes both out of the first library: its save, then the posters, in its lane.
        disk.submit(save_in(&dir, &movies, AxonDirectoryCatalog::default(), 2));
        disk.submit(Job::ForgetPosters {
            file: dir.join(CATALOGUE_FOLDER),
            folder: movies.clone(),
            posters: posters.clone(),
            urls: vec![(PosterKind::Movie, film(0)), (PosterKind::Movie, film(1))],
        });
        assert_eq!(next(&rx), format!("saved {} #2", movies.display()));
        assert_eq!(next(&rx), "posters forgotten");
        assert!(cached(0).is_file(), "the other library still shows it");
        assert!(!cached(1).exists());
        assert!(disk.shutdown());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn shared_scans_check_one_base_and_only_the_effective_differences() {
        let count = parallel::ROW_BATCH + 9;
        let Job::SaveCatalog { mut catalog, .. } = save("/films", count, 1) else {
            unreachable!()
        };
        let rows = Arc::make_mut(&mut catalog.entries);
        rows.get_mut("Film.0.mkv")
            .unwrap()
            .set_poster_url("always replaced".into());
        rows.get_mut("Film.1.mkv")
            .unwrap()
            .set_poster_url("restored".into());
        let version = |changes: &[(&str, &str)]| {
            let mut version = catalog.clone();
            let edits = changes.iter().map(|&(key, url)| {
                let mut row = catalog
                    .entries
                    .get(key)
                    .unwrap_or(&catalog.entries["Film.0.mkv"])
                    .clone();
                row.set_poster_url(url.into());
                (key.to_owned(), row)
            });
            version.amendments = Some(Arc::new(edits.collect()));
            version
        };
        let first = version(&[("Film.0.mkv", "first"), ("Film.1.mkv", "edited")]);
        let second = version(&[
            ("Film.0.mkv", "second"),
            ("Film.3.mkv", "third"),
            ("missing.mkv", "orphan"),
        ]);
        let pending = [second, first.clone(), first];
        let expected: std::collections::BTreeSet<_> = pending
            .iter()
            .flat_map(|batch| batch.rows())
            .map(|(_, row)| row.poster_url())
            .collect();
        let actual: Vec<_> = pending_poster_rows(&pending)
            .map(|row| row.poster_url())
            .collect();
        // Two real edits and one row restored from the original scan.
        assert_eq!(actual.len(), count + 3);
        assert_eq!(
            actual
                .into_iter()
                .collect::<std::collections::BTreeSet<_>>(),
            expected
        );
    }

    #[test]
    fn late_unsaved_references_protect_all_matching_candidates_in_order() {
        let disk = DiskWorker::with_runner(|_| unreachable!(), |_| unreachable!());
        let Job::SaveCatalog { mut catalog, .. } = save("/films", parallel::ROW_BATCH + 3, 1)
        else {
            unreachable!()
        };
        let rows = Arc::make_mut(&mut catalog.entries);
        rows.values_mut()
            .next()
            .unwrap()
            .set_poster_url("early".into());
        rows.values_mut()
            .next_back()
            .unwrap()
            .set_poster_url(" late ".into());
        disk.shared
            .lock()
            .uncommitted
            .insert(PathBuf::from("/films"), (1, catalog));
        let mut urls = vec![(PosterKind::Movie, " late".to_owned()); parallel::ROW_BATCH + 1];
        urls.push((PosterKind::Movie, "late ".to_owned()));
        urls.push((PosterKind::Movie, "early".to_owned()));
        let mut all_protected = urls.clone();
        let first = (PosterKind::Movie, " old ".to_owned());
        let second = (PosterKind::Show, "late".to_owned());
        urls.insert(0, first.clone());
        urls.push(second.clone());
        urls.push(first.clone());
        protect_unsaved_posters(&disk.shared, &mut urls);
        assert_eq!(urls, [first.clone(), second, first]);
        protect_unsaved_posters(&disk.shared, &mut all_protected);
        assert!(all_protected.is_empty());
    }

    #[test]
    fn cleanup_considers_the_effective_posters_of_each_amended_snapshot() {
        let disk = DiskWorker::with_runner(|_| unreachable!(), |_| unreachable!());
        let mut job = save("/films", 2, 1);
        let key = job.lane();
        let Job::SaveCatalog { catalog, .. } = &mut job else {
            unreachable!()
        };
        let rows = Arc::make_mut(&mut catalog.entries);
        rows.get_mut("Film.0.mkv")
            .unwrap()
            .set_poster_url("old".into());
        rows.get_mut("Film.1.mkv")
            .unwrap()
            .set_poster_url("shared".into());
        let latest = amend_first_movie(catalog, |row| row.set_poster_url("latest".into()));
        *catalog = amend_first_movie(catalog, |row| row.set_poster_url("running".into()));

        // Step the queue by hand to keep both versions visible during cleanup.
        {
            let mut state = disk.shared.lock();
            state.libraries.submit(key.clone(), job);
            state.libraries.take().unwrap();
            let mut queued = save("/films", 2, 2);
            if let Job::SaveCatalog { catalog, .. } = &mut queued {
                *catalog = latest.clone();
            }
            state.libraries.submit(key.clone(), queued);
            state.uncommitted.insert(key.clone(), (2, latest));
        }
        let removable = || {
            let mut urls = ["old", "running", "latest", "shared"]
                .map(|id| (PosterKind::Movie, id.to_owned()))
                .to_vec();
            protect_unsaved_posters(&disk.shared, &mut urls);
            urls.into_iter().map(|(_, url)| url).collect::<Vec<_>>()
        };
        assert_eq!(removable(), ["old"]);
        {
            let mut state = disk.shared.lock();
            state.libraries.finish(key.clone());
            state.libraries.take().unwrap();
            state.libraries.finish(key);
        }
        // Only the latest failed save remains in the retry queue.
        assert_eq!(removable(), ["old", "running"]);
    }

    #[test]
    fn cleanup_protects_posters_in_running_and_queued_saves_before_a_failed_edit() {
        let dir = scratch_dir("poster-save-order");
        let catalogue = open_catalogue(&dir);
        let writer = catalogue.clone();
        let cache = dir.join("posters");
        let urls = [
            "https://example.invalid/a.jpg",
            "https://example.invalid/b.jpg",
            "https://example.invalid/unused.jpg",
        ];
        let cached = |url| posters::cache_path(&cache, PosterKind::Movie, url);
        std::fs::create_dir_all(cache.join("movies")).unwrap();
        for url in urls {
            std::fs::write(cached(url), b"poster").unwrap();
        }
        let gate = Arc::new(Gate::default());
        let wait = gate.clone();
        let (started, ready) = mpsc::channel();
        let (tx, rx) = mpsc::channel();
        let disk = DiskWorker::with_runner(
            move |outcome| tx.send(outcome).unwrap(),
            move |job| {
                if matches!(&job, Job::SaveCatalog { seq: 1, .. }) {
                    started.send(()).unwrap();
                    wait.wait();
                }
                run_job(&writer, job)
            },
        );
        let mut initial = catalog_with(2);
        initial
            .entries
            .get_mut("Film.0.mkv")
            .unwrap()
            .set_poster_url(urls[0].into());
        disk.submit(save_in(&dir, &dir, initial, 1));
        ready.recv_timeout(Duration::from_secs(10)).unwrap();
        let mut second = watched_edit(&dir, 1, 2);
        if let Job::SaveCatalog { catalog, .. } = &mut second {
            Arc::make_mut(&mut catalog.entries)
                .get_mut("Film.1.mkv")
                .unwrap()
                .set_poster_url(urls[1].into());
        }
        disk.submit(second);
        // The newest edit names a missing row. It cannot supersede either
        // earlier save and references neither poster.
        disk.submit(watched_edit(&dir, 2, 3));
        disk.submit(Job::ForgetPosters {
            file: dir.join(CATALOGUE_FOLDER),
            folder: dir.join("other"),
            posters: cache.clone(),
            urls: urls
                .iter()
                .map(|url| (PosterKind::Movie, (*url).into()))
                .collect(),
        });
        let cleanup = rx.recv_timeout(Duration::from_secs(10));
        gate.open();
        assert!(matches!(cleanup, Ok(Outcome::PostersForgotten)));
        assert!(cached(urls[0]).is_file());
        assert!(cached(urls[1]).is_file());
        assert!(!cached(urls[2]).exists());
        for seq in 1..=3 {
            let Outcome::CatalogSaved {
                seq: saved, result, ..
            } = rx.recv_timeout(Duration::from_secs(10)).unwrap()
            else {
                panic!("expected a save result");
            };
            assert_eq!(saved, seq);
            assert_eq!(result.is_ok(), seq != 3);
        }
        assert!(disk.shutdown());
        let saved = catalogue.load(&dir).unwrap().catalog;
        assert_eq!(saved.entries["Film.0.mkv"].poster_url(), urls[0]);
        assert_eq!(saved.entries["Film.1.mkv"].poster_url(), urls[1]);
        drop(catalogue);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_shared_poster_survives_an_uncommitted_or_failed_save_in_another_lane() {
        let dir = scratch_dir("unsaved-poster");
        let catalogue = open_catalogue(&dir);
        let cache = dir.join("posters");
        let shared = "https://example.invalid/needed.jpg";
        let unused = "https://example.invalid/gone.jpg";
        let cached = |url| posters::cache_path(&cache, PosterKind::Movie, url);
        std::fs::create_dir_all(cache.join("movies")).unwrap();
        let copies = dir.join("copies");
        let mut batch = catalog_with(1);
        batch
            .entries
            .values_mut()
            .next()
            .unwrap()
            .set_poster_url(shared.into());
        let gate = Arc::new(Gate::default());
        let wait = gate.clone();
        let (tx, rx) = mpsc::channel();
        let disk = DiskWorker::with_runner(
            move |outcome| tx.send(outcome).unwrap(),
            move |job| {
                if matches!(&job, Job::SaveCatalog { seq: 1, .. }) {
                    wait.wait();
                    return failure_outcome(&job, "write failed");
                }
                run_job(&catalogue, job)
            },
        );
        let cleanup = || Job::ForgetPosters {
            file: dir.join(CATALOGUE_FOLDER),
            folder: dir.join("originals"),
            posters: cache.clone(),
            urls: vec![
                (PosterKind::Movie, format!(" {shared} ")),
                (PosterKind::Movie, unused.into()),
            ],
        };
        std::fs::write(cached(shared), b"keep").unwrap();
        std::fs::write(cached(unused), b"remove").unwrap();
        disk.submit(save_in(&dir, &copies, batch, 1));
        disk.submit(cleanup());
        let first = rx.recv_timeout(Duration::from_secs(10));
        gate.open();
        assert!(matches!(first, Ok(Outcome::PostersForgotten)));
        assert!(cached(shared).exists());
        assert!(!cached(unused).exists());
        assert!(matches!(
            rx.recv_timeout(Duration::from_secs(10)),
            Ok(Outcome::CatalogSaved {
                seq: 1,
                result: Err(_),
                ..
            })
        ));
        disk.submit(cleanup());
        assert_eq!(next(&rx), "posters forgotten");
        assert!(cached(shared).exists());
        disk.submit(save_in(&dir, &copies, catalog_with(0), 2));
        assert!(matches!(
            rx.recv_timeout(Duration::from_secs(10)),
            Ok(Outcome::CatalogSaved {
                seq: 2,
                result: Ok(()),
                ..
            })
        ));
        disk.submit(cleanup());
        assert_eq!(next(&rx), "posters forgotten");
        assert!(!cached(shared).exists());
        assert!(disk.shutdown());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn shutdown_drops_queued_loads_but_finishes_queued_writes() {
        let dir = scratch_dir("shutdown");
        let (disk, rx, _) = worker(&dir);
        // A large first save keeps the library's lane busy while the load is queued behind it.
        disk.submit(save_in(&dir, &dir, catalog_with(3_000), 1));
        disk.submit(load_in(&dir, &dir, 1));
        disk.submit(defaults_save(dir.join("settings.axn2")));
        assert!(disk.shutdown());
        let outcomes: Vec<Outcome> = rx.try_iter().collect();
        // The settings have a separate queue, so the two writes can finish
        // in either order. Both finish, and the queued load does not run.
        assert_eq!(outcomes.len(), 2);
        assert!(
            outcomes
                .iter()
                .any(|outcome| matches!(outcome, Outcome::CatalogSaved { result: Ok(_), .. }))
        );
        assert!(outcomes.iter().any(|outcome| matches!(
            outcome,
            Outcome::ConfigSaved {
                result: Ok(SavedSettings { notice: None, .. }),
                ..
            }
        )));
        assert!(dir.join("settings.axn2").is_file());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn settings_copied_in_while_the_app_runs_come_back_from_a_check() {
        let dir = scratch_dir("config-check");
        let path = dir.join("settings.axn2");
        let (disk, rx, _) = worker(&dir);
        disk.submit(defaults_save(path.clone()));
        assert!(matches!(
            rx.recv_timeout(Duration::from_secs(30)).unwrap(),
            Outcome::ConfigSaved {
                result: Ok(SavedSettings { notice: None, .. }),
                ..
            }
        ));
        disk.submit(Job::CheckConfig { path: path.clone() });
        assert!(matches!(
            rx.recv_timeout(Duration::from_secs(30)).unwrap(),
            Outcome::ConfigUnchanged
        ));
        let theirs = AppConfig {
            omdb_api_key: "copied".into(),
            ..AppConfig::default()
        };
        axon_store::save_app_config_unchecked_for_test(&theirs, &path);
        disk.submit(Job::CheckConfig { path: path.clone() });
        match rx.recv_timeout(Duration::from_secs(30)).unwrap() {
            Outcome::ConfigChanged(found) => {
                assert_eq!(found.config, theirs);
                assert!(found.notice.is_none());
            }
            other => panic!("expected the copied settings, got {other:?}"),
        }
        assert_eq!(
            format!(
                "{:?}",
                ChangedSettings {
                    config: theirs,
                    notice: None
                }
            ),
            "ChangedSettings(..)"
        );
        assert!(disk.shutdown());
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Simulate copying the current pair of settings and key documents
    /// from another installation while this copy is running.
    fn copy_settings_and_keys(path: &Path) {
        let config = AppConfig {
            omdb_api_key: "omdb-k".into(),
            tmdb_read_access_token: "eyJ.fake.token".into(),
            tmdb_token_added_unix_secs: 1_795_561_999,
            tvdb_api_key: "tvdb-k".into(),
            tvdb_key_added_unix_secs: 1_795_561_840,
            ..AppConfig::default()
        };
        axon_store::save_app_config_unchecked_for_test(&config, path);
    }

    /// The save the app queues when a library is opened: the folder set, the library added, over
    /// the settings it had (`in_use`).
    fn library_save(changes: &mut SettingsChanges, in_use: &mut AppConfig, path: &Path) -> Job {
        let library = models::LibraryEntry {
            name: "Downloads".into(),
            path: r"C:\Users\Someone\Downloads".into(),
        };
        in_use.active_directory = Some(library.path.clone());
        in_use.libraries.push(library.clone());
        changes.changed(Setting::ActiveDirectory);
        changes.library_added(library);
        let (number, patch) = changes.save(in_use);
        Job::SaveConfig {
            path: path.to_path_buf(),
            patch,
            number,
            announce: false,
        }
    }

    fn assert_keys_and_library(config: &AppConfig) {
        assert_eq!(config.omdb_api_key, "omdb-k");
        assert_eq!(config.tvdb_api_key, "tvdb-k");
        assert_eq!(config.tmdb_read_access_token, "eyJ.fake.token");
        assert_eq!(config.tvdb_key_added_unix_secs, 1_795_561_840);
        assert_eq!(config.tmdb_token_added_unix_secs, 1_795_561_999);
        assert_eq!(
            config.active_directory.as_deref(),
            Some(r"C:\Users\Someone\Downloads")
        );
        assert_eq!(config.libraries.len(), 1);
        assert_eq!(config.libraries[0].name, "Downloads");
    }

    /// The first start in a new folder, its settings file written by the worker.
    fn first_start(name: &str) -> (PathBuf, PathBuf, DiskWorker, mpsc::Receiver<Outcome>) {
        let dir = scratch_dir(name);
        let path = dir.join("settings.axn2");
        assert!(axon_store::load_app_config_from(&path).missing);
        let (disk, rx, _) = worker(&dir);
        disk.submit(defaults_save(path.clone()));
        assert!(matches!(
            rx.recv_timeout(Duration::from_secs(30)).unwrap(),
            Outcome::ConfigSaved { result: Ok(_), .. }
        ));
        (dir, path, disk, rx)
    }

    #[test]
    fn keys_copied_in_survive_a_library_added_after_a_check_read_them() {
        // The user's steps: a new copy starts and writes its settings; the user copies settings
        // with keys over that file; a check reads them; the library the user then adds is saved
        // with the settings the app had before it used the copied ones.
        let (dir, path, disk, rx) = first_start("copied-then-checked");
        copy_settings_and_keys(&path);
        disk.submit(Job::CheckConfig { path: path.clone() });
        match rx.recv_timeout(Duration::from_secs(30)).unwrap() {
            Outcome::ConfigChanged(found) => assert_eq!(found.config.omdb_api_key, "omdb-k"),
            other => panic!("the check reads the copied keys, got {other:?}"),
        }
        // The app has not used them yet when the library's save is queued.
        let mut changes = SettingsChanges::default();
        let mut in_use = AppConfig::default();
        disk.submit(library_save(&mut changes, &mut in_use, &path));
        match rx.recv_timeout(Duration::from_secs(30)).unwrap() {
            Outcome::ConfigSaved {
                result: Ok(saved), ..
            } => {
                assert_keys_and_library(&saved.config);
                assert!(!saved.found_changed, "the check had read them already");
                assert!(saved.notice.is_none());
            }
            other => panic!("saved, got {other:?}"),
        }
        let on_disk = axon_store::load_app_config_from(&path).config;
        assert_keys_and_library(&on_disk);
        assert!(disk.shutdown());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn keys_copied_in_survive_a_library_added_before_any_check() {
        // As above, with the library saved before a check runs: the save finds the copied keys
        // itself, keeps them, and reports them for the app to use.
        let (dir, path, disk, rx) = first_start("copied-then-saved");
        copy_settings_and_keys(&path);
        let mut changes = SettingsChanges::default();
        let mut in_use = AppConfig::default();
        disk.submit(library_save(&mut changes, &mut in_use, &path));
        match rx.recv_timeout(Duration::from_secs(30)).unwrap() {
            Outcome::ConfigSaved {
                result: Ok(saved),
                number,
                ..
            } => {
                assert_keys_and_library(&saved.config);
                assert!(saved.found_changed);
                assert!(saved.notice.is_none());
                changes.written(number);
                assert!(changes.is_empty());
            }
            other => panic!("saved, got {other:?}"),
        }
        assert_keys_and_library(&axon_store::load_app_config_from(&path).config);
        // Nothing for the next check: what is in the file is what the save wrote.
        disk.submit(Job::CheckConfig { path: path.clone() });
        assert!(matches!(
            rx.recv_timeout(Duration::from_secs(30)).unwrap(),
            Outcome::ConfigUnchanged
        ));
        assert!(disk.shutdown());
        std::fs::remove_dir_all(&dir).ok();
    }
}
