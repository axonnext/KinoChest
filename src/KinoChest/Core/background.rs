//! Bounded queues for independent background actions. A slow round of provider
//! requests cannot occupy the workers needed for Play or a file information page.
//! Catalogue writes and ordered scan work have separate queues.

use crate::Core::resources;
use std::collections::VecDeque;
use std::io;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Condvar, LazyLock, Mutex, MutexGuard};
use std::thread;
use std::time::Duration;

#[derive(Clone, Copy)]
pub(crate) enum Kind {
    Interactive,
    Maintenance,
}

impl Kind {
    fn workers(self, budget: usize) -> usize {
        // These actions can wait for a network or disk. Keep one other slot
        // available when a single call blocks, even on a single processor.
        match self {
            Self::Interactive => budget.clamp(2, 5),
            Self::Maintenance => budget.div_ceil(2).clamp(2, 3),
        }
    }

    fn backlog(self) -> usize {
        match self {
            Self::Interactive => 16,
            Self::Maintenance => 8,
        }
    }
}

type Job = Box<dyn FnOnce() + Send>;

#[derive(Default)]
struct State {
    pending: VecDeque<Job>,
    workers: usize,
    active: usize,
}

struct Pool {
    kind: Kind,
    state: Mutex<State>,
    ready: Condvar,
}

impl Pool {
    fn new(kind: Kind) -> Arc<Self> {
        Arc::new(Self {
            kind,
            state: Mutex::new(State::default()),
            ready: Condvar::new(),
        })
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|err| err.into_inner())
    }

    fn limit(&self, active: usize) -> usize {
        self.kind
            .workers(resources::queue_limit(resources::last_limit(), active))
    }

    // The worker cannot claim a job until the reservation is recorded.
    fn grow(self: &Arc<Self>, state: &mut State) -> io::Result<()> {
        let limit = self.limit(state.active);
        let target = resources::queue_threads(
            state.active + state.pending.len(),
            limit,
            self.kind.workers(resources::MAX_WORKERS),
        );
        if state.workers < target {
            let pool = Arc::clone(self);
            match thread::Builder::new()
                .name("background-task".into())
                .spawn(move || pool.work())
            {
                Ok(_) => state.workers += 1,
                // A missed wake-up check must not reject an otherwise runnable job.
                Err(_) if state.workers >= limit => {}
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }

    fn enqueue(self: &Arc<Self>, job: Job) -> io::Result<()> {
        let mut state = self.lock();
        if state.pending.len() >= self.kind.backlog() {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "Too many tasks are waiting. Please try again shortly.",
            ));
        }
        state.pending.push_back(job);
        if let Err(err) = self.grow(&mut state) {
            let rejected = state.pending.pop_back();
            drop(state);
            drop(rejected);
            return Err(err);
        }
        self.ready.notify_one();
        Ok(())
    }

    fn work(self: Arc<Self>) {
        let mut state = self.lock();
        loop {
            if state.pending.is_empty() {
                state = self
                    .ready
                    .wait_timeout_while(state, Duration::from_secs(1), |s| s.pending.is_empty())
                    .unwrap_or_else(|err| err.into_inner())
                    .0;
            }
            let limit = self.limit(state.active);
            if !state.pending.is_empty()
                && state.active >= limit
                && state.workers == state.active + 1
            {
                // Every active job might be waiting for a provider. A slot
                // can become available without a new submission or completion.
                let (guard, timeout) = self
                    .ready
                    .wait_timeout_while(state, Duration::from_secs(1), |s| {
                        !s.pending.is_empty() && s.active >= limit
                    })
                    .unwrap_or_else(|err| err.into_inner());
                if timeout.timed_out() {
                    drop(guard);
                    resources::worker_limit();
                    state = self.lock();
                } else {
                    state = guard;
                }
                continue;
            }
            if state.pending.is_empty() || state.active >= limit {
                state.workers -= 1;
                self.ready.notify_all();
                return;
            }
            let job = state.pending.pop_front().unwrap();
            state.active += 1;
            let activity = resources::activity();
            drop(state);

            // Sample on a worker and outside the lock. A larger budget can
            // start the next queued job even if nobody submits another one.
            resources::recent_limit();
            let _ = self.grow(&mut self.lock());
            let _ = catch_unwind(AssertUnwindSafe(job));

            state = self.lock();
            state.active -= 1;
            drop(activity);
            self.ready.notify_one();
        }
    }
}

/// Returns immediately on saturation. An error means this job will never run.
pub(crate) fn submit(kind: Kind, job: impl FnOnce() + Send + 'static) -> io::Result<()> {
    static ACTIONS: LazyLock<Arc<Pool>> = LazyLock::new(|| Pool::new(Kind::Interactive));
    static UPKEEP: LazyLock<Arc<Pool>> = LazyLock::new(|| Pool::new(Kind::Maintenance));
    let pool = match kind {
        Kind::Interactive => &ACTIONS,
        Kind::Maintenance => &UPKEEP,
    };
    pool.enqueue(Box::new(job))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    const WAIT: Duration = Duration::from_secs(6);

    #[test]
    fn background_limits_keep_room_for_blocking_calls_and_bound_both_pools() {
        for budget in 1..=32 {
            let actions = Kind::Interactive.workers(budget);
            let upkeep = Kind::Maintenance.workers(budget);
            assert!((2..=5).contains(&actions));
            assert!((2..=3).contains(&upkeep));
            assert!(actions + upkeep <= 8);
        }
        assert_eq!(Kind::Interactive.workers(1), 2);
        assert_eq!(Kind::Maintenance.workers(8), 3);
    }

    #[test]
    fn a_full_maintenance_queue_rejects_work_without_delaying_interactive_tasks() {
        let maintenance = Pool::new(Kind::Maintenance);
        let actions = Pool::new(Kind::Interactive);
        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        let (start, running) = mpsc::channel();
        let (done, completed) = mpsc::channel();

        let mut accepted = 0;
        let error = loop {
            let (gate, start, done) = (Arc::clone(&gate), start.clone(), done.clone());
            let i = accepted;
            let submitted = maintenance.enqueue(Box::new(move || {
                start.send(()).unwrap();
                let _wait = gate
                    .1
                    .wait_timeout_while(gate.0.lock().unwrap(), WAIT, |open| !*open)
                    .unwrap();
                done.send(i).unwrap();
            }));
            if let Err(error) = submitted {
                break error;
            }
            accepted += 1;
            assert!(accepted <= Kind::Maintenance.backlog() + 3);
        };
        let started = (0..2).all(|_| running.recv_timeout(WAIT).is_ok());
        let (help, opened) = mpsc::channel();
        actions
            .enqueue(Box::new(move || help.send(()).unwrap()))
            .unwrap();
        let responsive = opened.recv_timeout(WAIT).is_ok();
        let blocked = completed.try_recv().is_err();
        *gate.0.lock().unwrap() = true;
        gate.1.notify_all();

        assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
        assert!(started && responsive && blocked);
        drop(done);
        let mut observed: Vec<_> = completed.into_iter().collect();
        observed.sort_unstable();
        assert_eq!(observed, (0..accepted).collect::<Vec<_>>());
    }

    #[test]
    fn a_panicking_action_leaves_the_pool_usable_and_idle_workers_retire() {
        let pool = Pool::new(Kind::Interactive);
        pool.enqueue(Box::new(|| panic!("deliberate panic inside a helper")))
            .unwrap();
        let (tx, rx) = mpsc::channel();
        pool.enqueue(Box::new(move || tx.send(()).unwrap()))
            .unwrap();
        rx.recv_timeout(WAIT).unwrap();
        let (state, _) = pool
            .ready
            .wait_timeout_while(pool.lock(), WAIT, |s| s.workers != 0)
            .unwrap();
        assert_eq!(state.workers, 0);
        assert_eq!(state.active, 0);
        assert!(state.pending.is_empty());
        drop(state);
        let (tx, rx) = mpsc::channel();
        pool.enqueue(Box::new(move || tx.send(()).unwrap()))
            .unwrap();
        rx.recv_timeout(WAIT).unwrap();
    }
}
