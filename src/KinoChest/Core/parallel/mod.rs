//! Ordered, independent work. The caller owns all observable effects and
//! participates in the computation. Never hold a resource while waiting for
//! another pool. A nested or overlapping job can always make progress inline.
use crate::Core::resources::{self, MAX_WORKERS};
use rayon_core::{ThreadPool, ThreadPoolBuilder};
use std::cell::Cell;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
#[cfg(test)]
use std::thread;
use std::time::{Duration, Instant};

mod sort;
pub(crate) use sort::sort_by;

static HELPERS: AtomicUsize = AtomicUsize::new(0);

/// Only count outstanding grants. Idle threads in the cached pool are free.
pub(crate) fn reserved_helpers() -> usize {
    HELPERS.load(Ordering::Relaxed)
}

thread_local! {
    static COORDINATING: Cell<bool> = const { Cell::new(false) };
}

// Subtract outstanding grants from the shared capacity, not from the new
// job's request. Two small, independent jobs can then each take one helper.
fn reserve(used: &AtomicUsize, capacity: usize, requested: usize) -> usize {
    let mut current = used.load(Ordering::Relaxed);
    while current < capacity && requested != 0 {
        let grant = requested.min(capacity - current);
        match used.compare_exchange_weak(
            current,
            current + grant,
            Ordering::Relaxed,
            Ordering::Relaxed,
        ) {
            Ok(_) => return grant,
            Err(actual) => current = actual,
        }
    }
    0
}

// Transfer one slot to each spawned helper. A worker can finish long
// before another reader returns from a slow drive. Return that capacity
// immediately, even on unwind. Unassigned slots stay with the caller.
struct Slots<'a> {
    used: &'a AtomicUsize,
    count: usize,
}

impl<'a> Slots<'a> {
    fn split_one(&mut self) -> Self {
        assert!(self.count > 0);
        self.count -= 1;
        Self {
            used: self.used,
            count: 1,
        }
    }
}

impl Drop for Slots<'_> {
    fn drop(&mut self) {
        if self.count != 0 {
            self.used.fetch_sub(self.count, Ordering::Relaxed);
        }
    }
}

// Only the caller resets its nesting guard, after every helper has
// returned. Neither the caller nor a helper can start a nested team.
struct Lease {
    slots: Slots<'static>,
    _local: std::marker::PhantomData<std::rc::Rc<()>>,
}

fn nested() -> bool {
    COORDINATING.get() || rayon_core::current_thread_index().is_some()
}

impl Lease {
    fn take(wanted: usize) -> Option<Self> {
        if wanted <= 1 || nested() {
            return None;
        }
        let count = reserve(&HELPERS, resources::helper_capacity(), wanted - 1);
        if count == 0 {
            return None;
        }
        COORDINATING.set(true);
        Some(Self {
            slots: Slots {
                used: &HELPERS,
                count,
            },
            _local: std::marker::PhantomData,
        })
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        COORDINATING.set(false);
    }
}

// A private pool keeps local work independent of any library which uses
// Rayon’s global pool. Grow on demand, parking threads between batches.
// Contention during startup or an OS refusal leaves the caller free to
// finish its own input. Never hold this lock while executing user code.
fn pool(helpers: usize) -> Option<Arc<ThreadPool>> {
    static POOL: Mutex<Option<Arc<ThreadPool>>> = Mutex::new(None);
    let mut cached = POOL.try_lock().ok()?;
    // Honour grants made before a concurrent resource sample reduced the
    // ceiling, including grants held by another job that may be blocked.
    let needed = reserved_helpers().max(helpers).clamp(1, MAX_WORKERS - 1);
    if cached
        .as_ref()
        .is_none_or(|p| p.current_num_threads() < needed)
    {
        let new = ThreadPoolBuilder::new()
            .num_threads(needed)
            .thread_name(|i| format!("catalogue-work-{i}"))
            .build()
            .ok()?;
        *cached = Some(Arc::new(new));
    }
    cached.clone()
}

// A reservation is useful only with a ready pool. If the pool cannot be
// acquired, release the entire grant before starting any slow work inline.
struct Team {
    lease: Lease,
    pool: Arc<ThreadPool>,
}

impl Team {
    fn take(wanted: usize) -> Option<Self> {
        let lease = Lease::take(wanted)?;
        let pool = pool(lease.slots.count)?;
        Some(Self { lease, pool })
    }

    fn width(&self) -> usize {
        self.lease.slots.count + 1
    }

    fn run<T: Send, U: Send>(mut self, batches: Vec<T>, run: impl Fn(T) -> U + Sync) -> Vec<U> {
        distribute(&self.pool, batches, &mut self.lease.slots, run)
    }
}

// Reserve one initial piece for each participant, then claim smaller pieces
// as workers finish. A run of expensive titles cannot strand the other workers.
// Each piece carries exclusive access to its result slot. Only the pending
// iterator needs a lock, even if results are Send but not Sync.
fn distribute<T: Send, U: Send>(
    pool: &ThreadPool,
    batches: Vec<T>,
    helpers: &mut Slots<'_>,
    run: impl Fn(T) -> U + Sync,
) -> Vec<U> {
    let mut results: Vec<Option<U>> = (0..batches.len()).map(|_| None).collect();
    let mut pending = batches.into_iter().zip(&mut results);
    let first: Vec<_> = pending.by_ref().take(helpers.count + 1).collect();
    let pending = Mutex::new(pending);
    // Release the guard before a slow or panicking job is entered.
    let next = || pending.lock().unwrap().next();
    let process = |(piece, slot): (T, &mut Option<U>)| {
        *slot = Some(run(piece));
        while let Some((piece, slot)) = next() {
            *slot = Some(run(piece));
        }
    };
    pool.in_place_scope(|scope| {
        let process = &process;
        let mut first = first.into_iter();
        let Some(local) = first.next() else { return };
        for piece in first {
            let slot = helpers.split_one();
            scope.spawn(move |_| {
                let _slot = slot;
                process(piece);
            });
        }
        process(local);
    });
    results.into_iter().map(Option::unwrap).collect()
}

fn piece_size(len: usize, width: usize) -> usize {
    len.div_ceil(width * 4).max(32)
}

/// Parse consecutive ranges into per-piece buffers without first allocating
/// an entry for each row. Size the pieces from the grant the caller obtained.
pub(crate) fn map_ranges<U: Send>(
    len: usize,
    limit: usize,
    job: impl Fn(std::ops::Range<usize>) -> U + Sync,
) -> Vec<U> {
    if len == 0 {
        return Vec::new();
    }
    let Some(team) = Team::take(limit.min(len / 32)) else {
        return vec![job(0..len)];
    };
    let size = piece_size(len, team.width());
    let ranges = (0..len)
        .step_by(size)
        .map(|start| start..start.saturating_add(size).min(len))
        .collect();
    team.run(ranges, job)
}

/// Inspect a bounded window of cheap references, then commit in order.
/// The consumer stays on the caller and may borrow non-Send UI state.
/// Tiny inputs and single-worker environments need no staging vector.
pub(crate) const ROW_BATCH: usize = 4096;

/// Look for a match without sending the iterator itself to another thread.
/// Keep common early hits lazy. A hit in a later window stops the other
/// pieces from doing expensive comparisons and prevents another window.
pub(crate) fn any<T: Copy + Sync>(
    mut rows: impl Iterator<Item = T>,
    rows_per_worker: usize,
    matches: impl Fn(T) -> bool + Sync,
) -> bool {
    if rows.by_ref().take(64).any(&matches) {
        return true;
    }
    let grain = rows_per_worker.clamp(32, ROW_BATCH);
    if nested() || grain * 2 > ROW_BATCH {
        return rows.any(matches);
    }

    // A yes/no question needs no vector of answers. Start with enough
    // input for the available workers, reusing that allocation on misses.
    // A nested or serial search can stop at the exact matching key.
    let mut batch = Vec::new();
    let found = AtomicBool::new(false);
    while rows.size_hint().1.is_none_or(|n| n >= grain * 2) {
        let width = resources::local_limit();
        if width == 1 {
            for _ in 0..ROW_BATCH {
                let Some(row) = rows.next() else { return false };
                if matches(row) {
                    return true;
                }
            }
            continue;
        }
        let size = (grain * width).next_power_of_two().min(ROW_BATCH);
        batch.clear();
        batch.extend(rows.by_ref().take(size));
        if batch.is_empty() {
            return false;
        }
        if !all_limit(&batch, batch.len() / grain, |part| {
            for &row in part {
                if found.load(Ordering::Relaxed) {
                    return false;
                }
                if matches(row) {
                    found.store(true, Ordering::Relaxed);
                    return false;
                }
            }
            true
        }) {
            return true;
        }
        if batch.len() < size {
            return false;
        }
    }
    rows.any(matches)
}

pub(crate) fn project<T: Copy + Sync, U: Send>(
    rows: impl Iterator<Item = T>,
    rows_per_worker: usize,
    inspect: impl Fn(T) -> U + Sync,
    mut accept: impl FnMut(U),
) {
    try_project(rows, rows_per_worker, inspect, |item| {
        accept(item);
        Ok::<(), std::convert::Infallible>(())
    })
    .unwrap()
}

/// Only the current window may run ahead. On error, never commit a later
/// result or start another window. Errors may borrow caller-only state.
pub(crate) fn try_project<T: Copy + Sync, U: Send, E>(
    rows: impl Iterator<Item = T>,
    rows_per_worker: usize,
    inspect: impl Fn(T) -> U + Sync,
    accept: impl FnMut(U) -> Result<(), E>,
) -> Result<(), E> {
    project_rows(rows, rows_per_worker, |row| [inspect(row)], accept)
}

/// Most rows of a current catalogue may have nothing due. Drop skipped
/// results on the worker, before allocating space for them in the window.
pub(crate) fn select<T: Copy + Sync, U: Send>(
    rows: impl Iterator<Item = T>,
    rows_per_worker: usize,
    inspect: impl Fn(T) -> Option<U> + Sync,
    mut accept: impl FnMut(U),
) {
    project_rows(rows, rows_per_worker, inspect, |item| {
        accept(item);
        Ok::<(), std::convert::Infallible>(())
    })
    .unwrap()
}

// A fixed one-element array for dense rows, or an Option for sparse rows.
// Both inline and parallel paths use the same projection and commit order.
fn project_rows<T: Copy + Sync, U: Send, I: IntoIterator<Item = U>, E>(
    mut rows: impl Iterator<Item = T>,
    rows_per_worker: usize,
    inspect: impl Fn(T) -> I + Sync,
    mut accept: impl FnMut(U) -> Result<(), E>,
) -> Result<(), E> {
    let grain = rows_per_worker.clamp(32, ROW_BATCH);
    // Some proposals contain a complete movie or episode. Apply the
    // same inline storage target as dense maps, with enough rows for two
    // participants. Reuse the input buffer, never the worker results.
    let window = map_window::<T, U>().max(2 * grain).min(ROW_BATCH);
    let mut batch = Vec::new();
    while 2 * grain <= window && !nested() && rows.size_hint().1.is_none_or(|n| n >= 2 * grain) {
        if resources::local_limit() == 1 {
            // Check again after this window. Another job can finish, or
            // memory can become available, during a long projection.
            let mut count = 0;
            for row in rows.by_ref().take(window) {
                for item in inspect(row) {
                    accept(item)?;
                }
                count += 1;
            }
            if count < window {
                return Ok(());
            }
            continue;
        }
        batch.clear();
        batch.extend(rows.by_ref().take(window));
        if batch.is_empty() {
            return Ok(());
        }
        if let Some(parts) = map_parts(&batch, batch.len() / grain, |part| {
            part.iter().copied().flat_map(&inspect).collect()
        }) {
            // Deliver directly from worker buffers. A second contiguous
            // copy of thousands of large records can be several MiB.
            for item in parts.into_iter().flatten() {
                accept(item)?;
            }
        } else {
            for &row in &batch {
                for item in inspect(row) {
                    accept(item)?;
                }
            }
        }
    }
    for row in rows {
        for item in inspect(row) {
            accept(item)?;
        }
    }
    Ok(())
}

pub(crate) fn map<T: Sync, U: Send>(items: &[T], job: impl Fn(&T) -> U + Sync) -> Vec<U> {
    map_limit(items, items.len() / 64, job)
}

pub(crate) fn map_limit<T: Sync, U: Send>(
    items: &[T],
    limit: usize,
    job: impl Fn(&T) -> U + Sync,
) -> Vec<U> {
    let mut out = Vec::with_capacity(items.len());
    for window in items.chunks(map_window::<(), U>()) {
        if let Some(parts) = map_parts(window, limit, |part| part.iter().map(&job).collect()) {
            for part in parts {
                out.extend(part);
            }
        } else {
            out.extend(window.iter().map(&job));
        }
    }
    out
}

// Bound staging by row count and inline record size. Aim for one MiB of
// temporary input and output, retaining room for a 32-row piece per worker.
// Borrowed input remains in place and contributes no bytes to this estimate.
fn map_window<T, U>() -> usize {
    let bytes = size_of::<T>().saturating_add(size_of::<U>()).max(1);
    ((1024 * 1024) / bytes).clamp(MAX_WORKERS * 32, ROW_BATCH)
}

fn map_parts<T: Sync, U: Send>(
    items: &[T],
    limit: usize,
    job: impl Fn(&[T]) -> Vec<U> + Sync,
) -> Option<Vec<Vec<U>>> {
    let team = Team::take(limit.min(items.len() / 32))?;
    let batches = items
        .chunks(piece_size(items.len(), team.width()))
        .collect();
    Some(team.run(batches, job))
}

// Give each participant an initial range and let whichever finishes first
// claim the next one. Only the cursor and failure flag are shared. Reader
// state is created on the thread using it and never crosses a window.
fn check_parts<T: Sync, S: Default>(
    pool: &ThreadPool,
    helpers: &mut Slots<'_>,
    window: &[T],
    size: usize,
    check: &(impl Fn(&mut S, &[T]) -> bool + Sync),
) -> bool {
    check_ranges(pool, helpers, window.len(), size, &|state, range| {
        check(state, &window[range])
    })
}

// Some checks need one more row to cover the pair between adjacent
// pieces. Give those callers the same work sharing and early exit.
fn check_ranges<S: Default>(
    pool: &ThreadPool,
    helpers: &mut Slots<'_>,
    len: usize,
    size: usize,
    check: &(impl Fn(&mut S, std::ops::Range<usize>) -> bool + Sync),
) -> bool {
    let width = helpers.count + 1;
    let next = AtomicUsize::new(width * size);
    let failed = AtomicBool::new(false);
    let run = |mut start: usize| {
        let mut state = S::default();
        while start < len && !failed.load(Ordering::Relaxed) {
            let end = (start + size).min(len);
            if !check(&mut state, start..end) {
                failed.store(true, Ordering::Relaxed);
                return;
            }
            start = next.fetch_add(size, Ordering::Relaxed);
        }
    };
    pool.in_place_scope(|scope| {
        let run = &run;
        for i in 1..width {
            let slot = helpers.split_one();
            scope.spawn(move |_| {
                let _slot = slot;
                run(i * size);
            });
        }
        run(0);
    });
    !failed.into_inner()
}

/// Check disjoint, contiguous parts of an in-memory batch.
pub(crate) fn all_limit<T: Sync>(
    items: &[T],
    limit: usize,
    check: impl Fn(&[T]) -> bool + Sync,
) -> bool {
    items.chunks(ROW_BATCH).all(|window| {
        let Some(mut team) = Team::take(limit.min(window.len() / 32)) else {
            return check(window);
        };
        let width = team.width();
        check_parts(
            &team.pool,
            &mut team.lease.slots,
            window,
            piece_size(window.len(), width),
            &|_: &mut (), part| check(part),
        )
    })
}

/// Update independent records in place. Each participant owns disjoint
/// subslices, so entries stay in order and even non-Sync records can be
/// updated without cloning them. Shared decisions must wait for all rows.
pub(crate) fn for_each_mut<T: Send>(
    rows: &mut [T],
    rows_per_worker: usize,
    process: impl Fn(&mut T) + Sync,
) {
    let grain = rows_per_worker.clamp(32, ROW_BATCH);
    for window in rows.chunks_mut(ROW_BATCH) {
        let Some(team) = Team::take(window.len() / grain) else {
            window.iter_mut().for_each(&process);
            continue;
        };
        let size = piece_size(window.len(), team.width());
        let pieces = window.chunks_mut(size).collect();
        team.run(pieces, |piece| piece.iter_mut().for_each(&process));
    }
}

pub(crate) fn map_owned<T: Send, U: Send>(items: Vec<T>, job: impl Fn(T) -> U + Sync) -> Vec<U> {
    let limit = items.len() / 64;
    map_owned_limit(items, limit, job)
}

pub(crate) fn map_owned_limit<T: Send, U: Send>(
    items: Vec<T>,
    limit: usize,
    job: impl Fn(T) -> U + Sync,
) -> Vec<U> {
    // With no spare processor or memory, keep the consuming iterator
    // intact. Rust can then reuse its allocation for compatible output
    // types, instead of allocating a second full table. A temporary loss
    // of helpers on a wider machine is handled one window at a time below.
    if limit < 2
        || items.len() < 64
        || nested()
        || (resources::local_limit() == 1
            && resources::last_limit() == 1
            && size_of::<U>() <= size_of::<T>()
            && align_of::<T>() == align_of::<U>())
    {
        return items.into_iter().map(job).collect();
    }
    let window = map_window::<T, U>();
    let mut out = Vec::with_capacity(items.len());
    let mut rows = items.into_iter();
    while rows.len() > 0 {
        let len = rows.len().min(window);
        let Some(team) = Team::take(limit.min(len / 32)) else {
            out.extend(rows.by_ref().take(len).map(&job));
            continue;
        };
        // Move just the current window. Splitting the entire input would
        // leave the first worker holding the original allocation as well.
        let size = piece_size(len, team.width());
        let pieces = (0..len)
            .step_by(size)
            .map(|i| rows.by_ref().take(size.min(len - i)).collect::<Vec<_>>())
            .collect();
        let parts = team.run(pieces, |part| {
            part.into_iter().map(&job).collect::<Vec<_>>()
        });
        for part in parts {
            out.extend(part);
        }
    }
    out
}

// A fast fixed disk and a busy mechanical one can report the same drive
// type. Time only local preparation, excluding progress, lookups and merge.
// Probe a wider batch, back off on regression, and periodically try again.
pub(crate) struct Pace {
    limit: usize,
    width: usize,
    previous: Option<(usize, Duration)>,
    hold: u8,
}

impl Pace {
    /// Use one instance per operation and drive. Successive input batches
    /// share timings, never helper reservations, file data or progress.
    pub(crate) fn for_batches(limit: usize) -> Self {
        Self::new(limit, usize::MAX)
    }

    pub(crate) fn ordered<'s, T: Sync, U: Send + 's>(
        &'s mut self,
        input: &'s [T],
        cancel: &'s AtomicBool,
        job: &'s (impl Fn(&T) -> U + Sync),
    ) -> impl Iterator<Item = U> + 's {
        ordered_with(std::iter::once(input), self, cancel, job)
    }

    pub(crate) fn verify<T: Sync>(
        &mut self,
        remaining: &[T],
        check: impl Fn(&[T]) -> bool + Sync,
    ) -> bool {
        self.verify_with(remaining, |_: &mut (), rows| check(rows))
    }

    fn verify_with<T: Sync, S: Default>(
        &mut self,
        mut remaining: &[T],
        check: impl Fn(&mut S, &[T]) -> bool + Sync,
    ) -> bool {
        if self.limit == 1 || remaining.len() < 32 {
            return remaining
                .chunks(128)
                .all(|part| check(&mut S::default(), part));
        }
        while !remaining.is_empty() {
            let valid = self.read(&mut remaining, |window, team| {
                let ok = match team {
                    Some(mut team) => {
                        check_parts(&team.pool, &mut team.lease.slots, window, 4, &check)
                    }
                    None => check(&mut S::default(), window),
                };
                ok.then_some(())
            });
            if valid.is_none() {
                return false;
            }
        }
        true
    }

    fn new(limit: usize, count: usize) -> Self {
        let limit = limit.min(count / 16).clamp(1, MAX_WORKERS);
        Self {
            limit,
            // Compare one reader with two even on storage capped at two.
            // Very short runs have room for only the parallel window.
            width: if count >= 16 + 32 { 1 } else { limit.min(2) },
            previous: None,
            hold: 0,
        }
    }

    /// Time only the work inside a window. A late start, a busy pool or
    /// a short tail must not distort the next drive-speed decision.
    /// None means the operation stopped before completing the whole window.
    fn read<'a, T, U>(
        &mut self,
        remaining: &mut &'a [T],
        run: impl FnOnce(&'a [T], Option<Team>) -> Option<U>,
    ) -> Option<U> {
        let requested = self.request(resources::recent_limit());
        let team = Team::take(requested.min(remaining.len() / 8));
        let width = team.as_ref().map_or(1, Team::width);
        let size = (remaining.len() / width).min(16);
        let (window, rest) = remaining.split_at(size * width);
        *remaining = rest;
        let started = Instant::now();
        let result = run(window, team)?;
        if size == 16 {
            self.observe(width, started.elapsed() / window.len() as u32);
        }
        Some(result)
    }

    // The drive may allow eight readers while this machine can supply only
    // three. Time the three-reader probe, without treating an unavailable
    // helper or a short final batch as evidence about the drive.
    fn request(&mut self, budget: usize) -> usize {
        let ceiling = budget.clamp(1, self.limit);
        if self.previous.is_some_and(|(width, _)| width > ceiling) {
            // A change in CPU or memory made the old baseline unreachable.
            self.previous = None;
            self.hold = 0;
        }
        self.width = self.width.min(ceiling);
        self.width
    }

    fn observe(&mut self, width: usize, cost: Duration) {
        if width != self.width || self.limit == 1 {
            return;
        }
        let previous = self.previous.replace((width, cost));
        if let Some((old, before)) = previous {
            // A lone reader cannot back off further. A single slow file
            // must not keep restarting the wait for the next trial.
            if width > 1 && width >= old && cost > before + before / 3 {
                self.width = if width > old { old } else { (width / 2).max(1) };
                self.hold = 3;
                return;
            }
            if self.hold != 0 {
                self.hold -= 1;
            } else if width == old || cost + cost / 12 < before {
                self.width = (width * 2).min(self.limit);
            } else {
                self.width = old;
                self.hold = 3;
            }
        } else {
            self.width = (width * 2).min(self.limit);
        }
    }
}

/// Recheck a scan in bounded windows. Each reader can cache the parents of
/// adjacent paths. A failed check invalidates the review, so no later window
/// should touch the drive. Release helpers and reconsider load between windows.
pub(crate) fn verify_files<T: Sync, S: Default>(
    remaining: &[T],
    limit: usize,
    check: impl Fn(&mut S, &[T]) -> bool + Sync,
) -> bool {
    Pace::new(limit, remaining.len()).verify_with(remaining, check)
}

// One slow file should not strand the rest of a reader's allocation.
// Keep the same read-ahead limit, but leave work for the first reader
// to finish. Even the shortest parallel window has eight files per reader.
fn read_pieces<T>(window: &[T], width: usize) -> Vec<&[T]> {
    window.chunks(window.len().div_ceil(width * 4)).collect()
}

/// Keep only one bounded window in flight. The shared pool releases all
/// helper permits before the next result reaches the caller, so a slow
/// provider cannot hold workers needed for browsing or another scan.
pub(crate) fn ordered<'s, T: Sync, U: Send + 's>(
    input: &'s [T],
    limit: usize,
    cancel: &'s AtomicBool,
    job: &'s (impl Fn(&T) -> U + Sync),
) -> impl Iterator<Item = U> + 's {
    ordered_with(
        std::iter::once(input),
        Pace::new(limit, input.len()),
        cancel,
        job,
    )
}

/// Share timings across runs on the same drive. A request for the last
/// item in a run must never start a read past a retained file.
pub(crate) fn ordered_runs<'s, T: Sync + 's, U: Send + 's>(
    runs: impl Iterator<Item = &'s [T]> + 's,
    limit: usize,
    cancel: &'s AtomicBool,
    job: &'s (impl Fn(&T) -> U + Sync),
) -> impl Iterator<Item = U> + 's {
    ordered_with(runs, Pace::for_batches(limit), cancel, job)
}

fn ordered_with<'s, T: Sync + 's, U: Send + 's>(
    mut runs: impl Iterator<Item = &'s [T]> + 's,
    mut timing: impl std::borrow::BorrowMut<Pace> + 's,
    cancel: &'s AtomicBool,
    job: &'s (impl Fn(&T) -> U + Sync),
) -> impl Iterator<Item = U> + 's {
    let mut remaining: &'s [T] = &[];
    let mut short = false;
    // Consume the worker buffers directly. Concatenating them here
    // would copy each result and count that work as drive latency.
    let mut buffered = Vec::<Vec<U>>::new().into_iter().flatten();
    let stopped = move || cancel.load(Ordering::Relaxed);
    let process = move |slice: &'s [T]| {
        slice
            .iter()
            .take_while(|_| !stopped())
            .map(job)
            .collect::<Vec<_>>()
    };
    std::iter::from_fn(move || {
        if stopped() {
            buffered = Vec::new().into_iter().flatten();
            return None;
        }
        if let Some(value) = buffered.next() {
            return Some(value);
        }
        while remaining.is_empty() {
            remaining = runs.next()?;
            if stopped() {
                return None;
            }
            short = remaining.len() < 32;
        }
        let pace = timing.borrow_mut();
        if pace.limit == 1 || short || remaining.len() < 16 {
            let (item, rest) = remaining.split_first()?;
            remaining = rest;
            let value = job(item);
            return (!stopped()).then_some(value);
        }
        let ready = pace.read(&mut remaining, |window, team| {
            let values = if let Some(team) = team {
                let pieces = read_pieces(window, team.width());
                team.run(pieces, process)
            } else {
                vec![process(window)]
            };
            (!stopped() && values.iter().map(Vec::len).sum::<usize>() == window.len())
                .then_some(values)
        })?;
        if stopped() {
            return None;
        }
        buffered = ready.into_iter().flatten();
        buffered.next()
    })
    .fuse()
}

#[cfg(test)]
mod tests;
