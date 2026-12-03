//! The competitors of a race in this crate's tests: threads that ask a question for as long as
//! the test's own work lasts, and are stopped and joined when it ends - whether it returns or
//! unwinds.
//!
//! A race's competitors are not the test's logic, they are the shape every race in this crate
//! has, so they live here rather than in each test's module: a test that spawns its own threads
//! has to get the ending right on its own, and the panic path - the one a regression is - is
//! the path that is easy to get wrong. The meeting point at which the competitors begin asking
//! is part of that shape for the same reason: it is a wait, and a wait the test can still be
//! inside when it fails is a wait that nothing else can end, so the one here is the harness's
//! and the harness ends it (see [`Racers::start`] and [`Racers`]).

use std::any::Any;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};

use anyhow::Result;

/// The competing threads of one test, let loose by [`Racers::start`], stopped and joined when
/// the test's own work ends - whether it returns or unwinds.
///
/// A competitor that is only stopped on the success path goes on taking leases and rebuilding
/// `tmp/` under a directory the test has already thrown away, for the rest of the test binary's
/// run: the panic path is the main path of a test like these - it is what a regression looks
/// like - and the rest of the crate's tests run next to it. A competitor whose own call fails is
/// reported instead of dropped for the same reason: one that stopped asking would let the test
/// pass without a competitor at all.
pub(crate) struct Racers {
    /// Where the competitors wait for the test's own work to start, and what lets them go when
    /// it ends before they got there.
    ///
    /// The obvious meeting point is a `Barrier` the test owns, and it is the one thing that
    /// cannot be given up: a thread parked in `Barrier::wait` is woken by the other side
    /// arriving and by nothing else, and std's barrier has no "the other side is gone" - so a
    /// test that fails between spawning a competitor and arriving itself leaves the competitor
    /// parked forever. [`Racers`] joins its competitors when the test ends, so that parked
    /// thread would turn a failing test into a test binary that never returns - `cargo test` has
    /// no per-test timeout, so the cost is the whole binary and the whole job, and the reason
    /// (the failure that came first) is buried in the hang. A condition variable can be opened
    /// on the way out too, so the one wait here ends either way.
    gate: Arc<Gate>,
    stop: Arc<AtomicBool>,
    /// One entry per competitor that could not go on.
    failures: Arc<Mutex<Vec<String>>>,
    competitors: Vec<(&'static str, JoinHandle<()>)>,
}

impl Racers {
    pub(crate) fn new() -> Self {
        Self {
            gate: Arc::new(Gate::new()),
            stop: Arc::new(AtomicBool::new(false)),
            failures: Arc::new(Mutex::new(Vec::new())),
            competitors: Vec::new(),
        }
    }

    /// Ask `question` in a competing thread, from [`Racers::start`] until the test's own work
    /// ends.
    ///
    /// A `question` that fails ends its competitor and is reported by [`Racers::finish`]: a
    /// competitor that cannot ask any more is not one the test can still rely on.
    pub(crate) fn spawn(
        &mut self,
        what: &'static str,
        question: impl Fn() -> Result<()> + Send + 'static,
    ) {
        let gate = Arc::clone(&self.gate);
        let stop = Arc::clone(&self.stop);
        let failures = Arc::clone(&self.failures);
        let competitor = thread::spawn(move || {
            if !gate.wait() {
                // The test's own work was over before this competitor got to the meeting
                // point: it never had anything to ask about, and it ends without asking.
                return;
            }
            while !stop.load(Ordering::Relaxed) {
                if let Err(error) = question() {
                    failures
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .push(format!("{what}: {error:#}"));
                    // Nothing is being asked any more: the test reports it instead.
                    return;
                }
            }
        });
        self.competitors.push((what, competitor));
    }

    /// Let the competitors ask: this is where the test's own work starts, with every competitor
    /// already in place behind the gate.
    ///
    /// The test's own work ends the gate, not this call: a competitor that was let loose keeps
    /// asking until the test is over ([`Racers::finish`], or [`Racers`] being dropped).
    pub(crate) fn start(&self) {
        self.gate.open();
    }

    /// Stop the competitors and report what they could not do.
    pub(crate) fn finish(mut self) -> Vec<String> {
        self.halt();
        self.failures
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// Stop every competitor - including the ones that never got past the gate - and join them.
    fn halt(&mut self) {
        // The order matters: a competitor released by the gate below reads `stop` next, and it
        // is to read it as set.
        self.stop.store(true, Ordering::Relaxed);
        self.gate.abandon();
        self.join();
    }

    /// Join every competitor that has not been joined yet, reporting what it panicked with.
    fn join(&mut self) {
        for (what, competitor) in self.competitors.drain(..) {
            if let Err(panic) = competitor.join() {
                self.failures
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .push(format!("{what}: {}", what_the_panic_said(panic)));
            }
        }
    }
}

impl Drop for Racers {
    fn drop(&mut self) {
        // The test's own work is over, whatever it ended with: its competitors stop here
        // instead of outliving it.
        self.halt();
    }
}

/// The meeting point of one test's competitors: closed until [`Racers::start`], and abandoned
/// when the test ends - which is the one thing a `Barrier` cannot do, and the reason the wait
/// is here rather than in the tests.
struct Gate {
    state: Mutex<GateState>,
    opened: Condvar,
}

/// How far one test's competitors have come: waiting for its own work to start, running, or
/// released because the work ended before it started.
#[derive(Clone, Copy, PartialEq, Eq)]
enum GateState {
    Closed,
    Open,
    Abandoned,
}

impl Gate {
    fn new() -> Self {
        Self {
            state: Mutex::new(GateState::Closed),
            opened: Condvar::new(),
        }
    }

    /// Wait for the test's own work to start: `false` when it ended first, and nothing is to be
    /// asked.
    fn wait(&self) -> bool {
        let mut state = self.lock();
        while *state == GateState::Closed {
            state = self
                .opened
                .wait(state)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
        }
        *state == GateState::Open
    }

    /// The test's own work starts: everyone waiting, and everyone that arrives later, asks.
    fn open(&self) {
        *self.lock() = GateState::Open;
        self.opened.notify_all();
    }

    /// The test's own work is over: everyone waiting - and everyone that arrives later - ends
    /// without asking.
    fn abandon(&self) {
        *self.lock() = GateState::Abandoned;
        self.opened.notify_all();
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, GateState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// What a competitor that panicked said, so the test reports that instead of "a competitor
/// panicked": a race's competitors check the same rule the test does, and which of them saw it
/// first is what the report is for.
fn what_the_panic_said(panic: Box<dyn Any + Send>) -> String {
    if let Some(message) = panic.downcast_ref::<&str>() {
        (*message).to_string()
    } else if let Some(message) = panic.downcast_ref::<String>() {
        message.clone()
    } else {
        "the competitor panicked".to_string()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;
    use std::sync::mpsc;
    use std::time::Duration;

    use super::*;

    /// The end of a test stops a competitor that never got past the meeting point, too: the
    /// gate is the harness's, so ending the test can open it, and the join that follows is an
    /// answer this test can fail on instead of a wait it hangs in. A `Barrier` in the test's
    /// own hands could not do that - a thread parked in one is woken by the other side
    /// arriving and by nothing else - which is the case this is: a test failing between
    /// spawning its competitors and starting its own work.
    #[test]
    fn the_end_of_a_test_lets_loose_a_competitor_that_never_started_asking() {
        let asked = Arc::new(AtomicUsize::new(0));
        let mut racers = Racers::new();
        {
            let asked = Arc::clone(&asked);
            racers.spawn("a competitor", move || {
                asked.fetch_add(1, Ordering::Relaxed);
                Ok(())
            });
        }
        // No [`Racers::start`] before the drop: the competitor is still at the gate.
        let (ended, end) = mpsc::channel();
        let stopping = thread::spawn(move || {
            drop(racers);
            let _ = ended.send(());
        });
        assert!(
            end.recv_timeout(Duration::from_secs(5)).is_ok(),
            "the end of the test did not stop a competitor that was never let loose"
        );
        stopping.join().unwrap();
        assert_eq!(
            asked.load(Ordering::Relaxed),
            0,
            "a competitor asked although the test's own work never started"
        );
    }
}
