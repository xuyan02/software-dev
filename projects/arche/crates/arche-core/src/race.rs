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
/// pass without a competitor at all. A competitor that never asked is reported by
/// [`Racers::finish`] as well - and that is a question only this harness can answer, since a
/// test can tell that it asked, not that every competitor did: a race whose competitor asked
/// nothing is a sequential run that looks like a race.
pub(crate) struct Racers {
    /// Where the competitors wait for the test's own work to start, and the answer to whether
    /// it is still going: one value, because at any moment those two questions have the same
    /// answer (see [`Gate`]).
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
    /// One entry per competitor that could not go on.
    failures: Arc<Mutex<Vec<String>>>,
    competitors: Vec<Competitor>,
}

/// One competing thread and the one fact only it can tell: whether it asked at all.
struct Competitor {
    what: &'static str,
    /// Set by the competitor when it is about to ask its first question. Read after its thread
    /// has been joined, and the join is what orders the two.
    asked: Arc<AtomicBool>,
    handle: JoinHandle<()>,
}

impl Racers {
    pub(crate) fn new() -> Self {
        Self {
            gate: Arc::new(Gate::new()),
            failures: Arc::new(Mutex::new(Vec::new())),
            competitors: Vec::new(),
        }
    }

    /// Ask `question` in a competing thread, from [`Racers::start`] until the test's own work
    /// ends.
    ///
    /// A `question` that fails ends its competitor and is reported by [`Racers::finish`]: a
    /// competitor that cannot ask any more is not one the test can still rely on. A competitor
    /// that never asks at all - the test never opened the meeting point, or it ended before
    /// this one got there - is reported by the same call, for the same reason.
    pub(crate) fn spawn(
        &mut self,
        what: &'static str,
        question: impl Fn() -> Result<()> + Send + 'static,
    ) {
        let gate = Arc::clone(&self.gate);
        let asked = Arc::new(AtomicBool::new(false));
        let asked_by_competitor = Arc::clone(&asked);
        let failures = Arc::clone(&self.failures);
        let handle = thread::spawn(move || {
            if !gate.wait() {
                // The test's own work was over before this competitor got to the meeting
                // point: it never had anything to ask about, and it ends without asking.
                return;
            }
            while gate.is_asking() {
                asked_by_competitor.store(true, Ordering::Relaxed);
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
        self.competitors.push(Competitor {
            what,
            asked,
            handle,
        });
    }

    /// Let the competitors ask: this is where the test's own work starts, with every competitor
    /// already in place behind the meeting point.
    ///
    /// The test's own work ends the meeting point, not this call: a competitor that was let
    /// loose keeps asking until the test is over ([`Racers::finish`], or [`Racers`] being
    /// dropped). A call after that leaves the meeting point where it was - [`Gate::open`] cannot
    /// take it back out of "over", which is the one answer there is no way back from.
    pub(crate) fn start(&self) {
        self.gate.open();
    }

    /// Stop the competitors and report what they could not do: a question that failed, and a
    /// competitor that never got to ask.
    pub(crate) fn finish(mut self) -> Vec<String> {
        self.halt();
        self.failures
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// Stop every competitor - including the ones that never got past the meeting point - and
    /// join them.
    fn halt(&mut self) {
        // The end is one value and it is set before the join below: a competitor inside
        // `question` stops when the meeting point answers "over", and one still waiting at it
        // is let go by the same answer. Joining without that would wait for a thread that has
        // no reason to return.
        self.gate.abandon();
        self.join();
    }

    /// Join every competitor that has not been joined yet, reporting what it panicked with and
    /// whether it ever asked.
    fn join(&mut self) {
        for competitor in self.competitors.drain(..) {
            let outcome = competitor.handle.join();
            if !competitor.asked.load(Ordering::Relaxed) {
                let why = if self.gate.was_opened() {
                    "never asked: the test ended before it got past the meeting point"
                } else {
                    "never asked: the test's own work never started (Racers::start was not called)"
                };
                self.failures
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .push(format!("{}: {why}", competitor.what));
            }
            if let Err(panic) = outcome {
                self.failures
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .push(format!(
                        "{}: {}",
                        competitor.what,
                        what_the_panic_said(panic)
                    ));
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

/// The meeting point of one test's competitors, and the answer to "is the test still going" -
/// one value, because those have the same answer at any moment: nothing asks before the test's
/// own work starts, everyone does while it lasts, and nobody does once it ends, whether or not
/// they ever got to the meeting point. A `Barrier` could do the first half and nothing else,
/// which is why the wait is here rather than in the tests.
struct Gate {
    meeting: Mutex<Meeting>,
    woken: Condvar,
}

/// Where one test's competitors are, and what they were told.
struct Meeting {
    /// The state of the test, which is also the answer to what a competitor may do now.
    state: GateState,
    /// Whether the meeting point was ever opened. Not the same question as `state`, which says
    /// where the test is now: a test that ended without ever starting its own work is `Over`
    /// too, and only this says that no competitor ever had anything to ask about.
    opened: bool,
}

/// One test's three steps, in order and never back: `Closed` until [`Racers::start`], `Open`
/// while the test's own work lasts, `Over` once it ends. `Over` is last on purpose -
/// [`Gate::open`] cannot leave it, so "the test is over" has one direction and one place.
#[derive(Clone, Copy, PartialEq, Eq)]
enum GateState {
    Closed,
    Open,
    Over,
}

impl Gate {
    fn new() -> Self {
        Self {
            meeting: Mutex::new(Meeting {
                state: GateState::Closed,
                opened: false,
            }),
            woken: Condvar::new(),
        }
    }

    /// Wait for the test's own work to start: `false` when it ended first, and nothing is to be
    /// asked.
    fn wait(&self) -> bool {
        let mut meeting = self.lock();
        while meeting.state == GateState::Closed {
            meeting = self
                .woken
                .wait(meeting)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
        }
        meeting.state == GateState::Open
    }

    /// Whether a competitor may ask now: true only while the test's own work lasts.
    fn is_asking(&self) -> bool {
        self.lock().state == GateState::Open
    }

    /// The test's own work starts: everyone waiting, and everyone that arrives later, asks.
    ///
    /// The end wins: a meeting point opened after the test's own work ended would tell the
    /// competitors to ask about work that is over, so this only leaves `Closed`.
    fn open(&self) {
        let mut meeting = self.lock();
        if meeting.state == GateState::Closed {
            meeting.state = GateState::Open;
            meeting.opened = true;
        }
        self.woken.notify_all();
    }

    /// The test's own work is over: everyone waiting - and everyone that arrives later - ends
    /// without asking, and everyone asking stops. Nothing leaves `Over`.
    fn abandon(&self) {
        self.lock().state = GateState::Over;
        self.woken.notify_all();
    }

    /// Whether the meeting point was ever opened: a test that never called [`Racers::start`]
    /// never had a competitor ask, which is what [`Racers::finish`] reports.
    fn was_opened(&self) -> bool {
        self.lock().opened
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Meeting> {
        self.meeting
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

    /// [`Racers::finish`] on a thread of its own: a harness whose end stops nothing parks a
    /// competitor forever, and joining it here would park the whole test binary instead of
    /// failing this test.
    fn finish_within(racers: Racers, within: Duration) -> Vec<String> {
        let (result, finished) = mpsc::channel();
        let finisher = thread::spawn(move || {
            let _ = result.send(racers.finish());
        });
        let failures = finished
            .recv_timeout(within)
            .expect("the end of a test did not stop and join its competitors");
        finisher.join().unwrap();
        failures
    }

    /// A race whose competitor asked nothing is a sequential run that looks like a race, so
    /// the harness says so where the test's result is read: this test would otherwise pass on
    /// `finish` returning nothing at all.
    #[test]
    fn finish_reports_a_competitor_that_never_asked() {
        let mut racers = Racers::new();
        racers.spawn("a competitor", || Ok(()));
        // No [`Racers::start`]: the competitor never gets past the meeting point.
        let failures = finish_within(racers, Duration::from_secs(5));
        assert_eq!(
            failures,
            vec![
                "a competitor: never asked: the test's own work never started \
                  (Racers::start was not called)"
                    .to_string()
            ],
            "a competitor that never asked was not reported"
        );
    }

    /// The end of a test is one state and it is final: opening the meeting point afterwards
    /// must not tell a competitor that there is work to ask about.
    #[test]
    fn a_meeting_point_opened_after_the_end_stays_at_the_end() {
        let gate = Gate::new();
        assert!(!gate.was_opened(), "a fresh meeting point was already open");
        gate.abandon();
        gate.open();
        assert!(
            !gate.wait(),
            "a meeting point opened after the end told a competitor to ask"
        );
        assert!(
            !gate.is_asking(),
            "the end of a test was written back to open"
        );
    }
}
