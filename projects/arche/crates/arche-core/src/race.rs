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
//!
//! The other question a race has to answer about itself is whether it covered the window it is
//! about, and that one is the harness's too. "A competitor asked" and "a competitor asked while
//! the test's own work held what it asks about" are different facts, and only the second says
//! the two sides met: a run whose asks all fell outside a hold proves nothing, and a test that
//! counted the first would pass without having raced anything. So the harness publishes the
//! test's hold ([`Racers::hold`]), each question says whether it had anything to ask about
//! ([`Asked`]), and the asks that were about what the test held and ran from end to end inside
//! one hold are counted ([`Holds`]), with what it found said in the [`Report`] - once, here,
//! rather than in every test deciding how to express "we overlapped" and why its way of reading
//! that is sound.

use std::any::Any;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Instant;

use anyhow::Result;

/// The competing threads of one test, let loose by [`Racers::start`], stopped and joined when
/// the test's own work ends - whether it returns or unwinds - and reported on either way.
///
/// A competitor that is only stopped on the success path goes on taking leases and rebuilding
/// `tmp/` under a directory the test has already thrown away, for the rest of the test binary's
/// run: the panic path is the main path of a test like these - it is what a regression looks
/// like - and the rest of the crate's tests run next to it. A competitor whose own call fails is
/// reported instead of dropped for the same reason: one that stopped asking would let the test
/// pass without a competitor at all.
///
/// The end is not optional either. [`Racers::finish`] hands the [`Report`] to the test, and a
/// test that lets its racers go instead does not get to be silent about it: the drop that stops
/// and joins them reports what `finish` would have handed out ([`Drop`]).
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
    /// What the test's own work held while the competitors asked, and the asks that ran inside
    /// one of those holds: whether this run covered its window is decided here and nowhere else
    /// (see [`Holds`]).
    holds: Arc<Holds>,
    /// One entry per competitor that reported: a question that failed, or a panic of its own.
    /// Not the same list as the competitors that never asked (see [`Report`]).
    reported: Arc<Mutex<Vec<String>>>,
    competitors: Vec<Competitor>,
    /// Whether the end has been taken. The report is handed out once, so the drop that follows
    /// [`Racers::finish`] must not stop anything again or say anything of its own.
    ended: bool,
}

/// One competing thread and the one fact only it can tell: whether it asked at all.
struct Competitor {
    what: &'static str,
    /// Set by the competitor when it is about to ask its first question. Read after its thread
    /// has been joined, and the join is what orders the two.
    asked: Arc<AtomicBool>,
    handle: JoinHandle<()>,
}

/// What one race ended with, in the three shapes a test has to tell apart.
///
/// The first is the competitors' answer about the implementation: a question that failed,
/// because the rule the test is about was seen broken - `util.rs`'s "the name of a live holder
/// was read as a name nobody holds" - or a competitor that panicked, which is that same answer
/// given harder.
///
/// The other two are the harness's answer about the test, and they are two different questions.
/// A competitor that never asked at all is a test whose own work never started, or one that
/// ended before that competitor got past the meeting point: the competitor ran none of its
/// question. A run in which every ask fell outside a hold is a test whose two sides never met
/// in the window it is about (see [`Racers::hold`]): the questions ran, and none of them about
/// what the test is about. Both mean the same thing for the result - this run is no evidence
/// about the implementation either way - and neither of them is "the competitors could not go
/// on", which is what a broken rule is.
pub(crate) struct Report {
    /// What the competitors reported: a question that failed, or a thread that panicked.
    reported: Vec<String>,
    /// The competitors that never asked a single question, and why the harness thinks so.
    silent: Vec<String>,
    /// Whether a competitor asked about what the test held from end to end inside one hold - the
    /// fact that says the two sides met in the window the test was written for.
    covered: bool,
}

impl Report {
    /// Read the end of a race where the test's result is. The three answers are said apart,
    /// because they send a reader to three different places: a broken rule to the
    /// implementation, a competitor that never asked to the test's own work, and a run that
    /// covered nothing to the window the test meant to look at.
    pub(crate) fn report(self) {
        assert!(
            self.reported.is_empty(),
            "the competitors of this race reported:\n{:#?}",
            self.reported
        );
        assert!(
            self.silent.is_empty(),
            "these competitors never asked - a competitor that asks nothing leaves a sequential \
             run that looks like a race:\n{:#?}",
            self.silent
        );
        assert!(
            self.covered,
            "no competitor asked from end to end inside one hold of what the test holds: the race \
             was not covered"
        );
    }
}

/// What one competitor's question had to ask about, which the question and not the harness says:
/// the harness sees that a question ran, and only the question knows whether it asked about the
/// thing the test holds.
///
/// The two asks a race in this crate makes that find nothing are a reader that arrives before
/// the name it reads is published, and a taker whose round was given back under it: both run,
/// both assert nothing, and counting either as "the two sides met" is the false coverage this
/// harness exists to avoid. So a `question` returns one of these, and the harness counts its ask
/// only when it says it asked about what the test held ([`Holds`]).
///
/// The half a question says is the half the harness cannot see, so it is not taken on trust: it
/// is a function of its own - of a directory, not of the race it belongs to - and the test next
/// to it asks that function what it says with nothing to ask about, with what the test holds,
/// and with the rule broken. Answering "about what the test holds" where the function says
/// `Nothing`, or swallowing what a question found instead of reporting it, fails that test -
/// which is what keeps the evidence a race is credited with from being a claim nothing checks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Asked {
    /// The question asked about what the test holds - the name being published, the claim just
    /// taken, the session's lease - so it is evidence about the window the test is about.
    AboutTheHold,
    /// The question ran and found nothing to ask about: a name that is not published yet, a
    /// round that was given back under the ask. Not evidence of anything.
    Nothing,
}

/// The test's own work holding what its competitors ask about - the claim just taken, the lease
/// whose name is being published, the session whose area is there - published from
/// [`Racers::hold`] until this is dropped.
///
/// It is dropped before the thing it stands for is given up: an ask counts as one the race
/// covered only when the same hold was in force before and after it (see [`Holds`]), so a hold
/// taken back after its claim would credit an ask that ran across the end of that claim.
pub(crate) struct Hold {
    holds: Arc<Holds>,
    number: usize,
}

impl Drop for Hold {
    fn drop(&mut self) {
        // Only this hold takes its own number back: a number another hold published is not this
        // one's to give up.
        let _ =
            self.holds
                .number
                .compare_exchange(self.number, 0, Ordering::SeqCst, Ordering::SeqCst);
    }
}

/// The holds the test's own work publishes, and the asks that ran inside one of them.
///
/// "The competitors asked" is not "the competitors asked while the test held what they ask
/// about", and only the second says a race covered its window. Which of the two a run has is
/// decided here, once: what a test says is when it holds ([`Racers::hold`]) and what each
/// competitor asks, and the reason this reading is sound is written here rather than in each
/// race's own comment.
///
/// What "inside one hold" is, is said by a number: a hold is published with the number it was
/// given (0 while none is in force), every hold has a number of its own, and each number is
/// published once. A competitor reads that number before its question and after it, and counts
/// the ask only when it reads the same non-zero number on both sides: no hold was taken back
/// and another published in between, because nothing publishes a number twice, so the test held
/// what this ask was about for its whole length. That is the one thing a flag that every round
/// sets and clears cannot say - a flag read as set before and after says only that some round
/// was held at both ends, not that the same one was.
///
/// A hold in force for the whole ask is still not enough on its own: the same interval also
/// spans the moments before the thing held exists and after it is gone, and a question asked
/// there asserts nothing. So the question also says whether it had anything to ask about
/// ([`Asked`]), and an ask counts only when it ran inside one hold and was about what the test
/// holds - "the test held what this ask was about" is both halves.
struct Holds {
    /// The number of the hold in force, 0 while the test's own work holds nothing.
    number: AtomicUsize,
    /// Asks that ran from end to end inside one hold: the overlap a race is for.
    whole: AtomicUsize,
    /// The number the next hold is published with, so that no number is published twice.
    next: AtomicUsize,
}

impl Holds {
    fn new() -> Self {
        Self {
            number: AtomicUsize::new(0),
            whole: AtomicUsize::new(0),
            next: AtomicUsize::new(0),
        }
    }

    /// The number of the hold in force, which is what says whether an ask ran inside one.
    fn held(&self) -> usize {
        self.number.load(Ordering::SeqCst)
    }

    /// Count one ask that was about what the test holds and ran from end to end inside the hold
    /// numbered `held`.
    fn asked_inside(&self, held: usize) {
        if held != 0 && self.held() == held {
            self.whole.fetch_add(1, Ordering::SeqCst);
        }
    }

    fn covered(&self) -> bool {
        self.whole.load(Ordering::SeqCst) > 0
    }
}

impl Racers {
    pub(crate) fn new() -> Self {
        Self {
            gate: Arc::new(Gate::new()),
            holds: Arc::new(Holds::new()),
            reported: Arc::new(Mutex::new(Vec::new())),
            competitors: Vec::new(),
            ended: false,
        }
    }

    /// Ask `question` in a competing thread, from [`Racers::start`] until the test's own work
    /// ends.
    ///
    /// A `question` that fails ends its competitor and is reported by [`Racers::finish`]: a
    /// competitor that cannot ask any more is not one the test can still rely on. A competitor
    /// that never asks at all - the test never opened the meeting point, or it ended before this
    /// one got there - is reported by the same call, apart from the questions that failed. Every
    /// ask that was about what the test holds and ran while one hold was in force is counted as
    /// one the run covered: the question says the first half ([`Asked`]), the harness the second
    /// ([`Racers::hold`]).
    pub(crate) fn spawn(
        &mut self,
        what: &'static str,
        question: impl Fn() -> Result<Asked> + Send + 'static,
    ) {
        let gate = Arc::clone(&self.gate);
        let holds = Arc::clone(&self.holds);
        let asked = Arc::new(AtomicBool::new(false));
        let asked_by_competitor = Arc::clone(&asked);
        let reported = Arc::clone(&self.reported);
        let handle = thread::spawn(move || {
            if !gate.wait() {
                // The test's own work was over before this competitor got to the meeting
                // point: it never had anything to ask about, and it ends without asking.
                return;
            }
            while gate.is_asking() {
                asked_by_competitor.store(true, Ordering::Relaxed);
                // The hold this ask is made in, before and after the question: the two reads
                // are what makes "the test held it for the whole ask" a fact and not an
                // assumption (see [`Holds`]).
                let held = holds.held();
                let outcome = question();
                if let Ok(Asked::AboutTheHold) = &outcome {
                    holds.asked_inside(held);
                }
                if let Err(error) = outcome {
                    reported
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

    /// The test's own work now holds what its competitors ask about, until the handle is
    /// dropped: the claim that was just taken, the lease whose name is being published, the
    /// session whose area is being filled.
    ///
    /// One hold at a time: two in force at once would leave the number saying nothing about
    /// either, and the number is the whole point ([`Holds`]) - it is what tells an ask made
    /// while this round was held from one made between two rounds.
    ///
    /// Take it back before the thing it stands for is given up.
    ///
    /// It may be published before the thing it stands for exists, because the window some of
    /// these tests are about is inside the take itself (the publication of a lease name): the
    /// asks that get there first find nothing and say so ([`Asked`]), so covering the take does
    /// not count them.
    pub(crate) fn hold(&self) -> Hold {
        let number = self.holds.next.fetch_add(1, Ordering::SeqCst) + 1;
        self.holds.number.store(number, Ordering::SeqCst);
        Hold {
            holds: Arc::clone(&self.holds),
            number,
        }
    }

    /// Wait, with a bound, until a competitor has asked about what the test holds from end to end
    /// inside one hold: call this while holding something, and a run in which the two sides never
    /// met gets `false` instead of a wait that nothing ends - the [`Report`] says the same thing
    /// at the end, and this says it while the test still has its hold.
    ///
    /// The bound is one instant, not one per call: a run that has nothing to show returns at
    /// once from every call after the first, so a race may call this in every round without
    /// paying the bound in every round.
    pub(crate) fn wait_for_a_covered_ask(&self, until: Instant) -> bool {
        while !self.holds.covered() {
            if Instant::now() >= until {
                return false;
            }
            thread::yield_now();
        }
        true
    }

    /// Stop the competitors and hand back what the race ended with: what they reported, the ones
    /// that never asked, and whether an ask about what the test holds ran inside a hold.
    #[must_use = "a race whose report is not read says nothing about the implementation"]
    pub(crate) fn finish(mut self) -> Report {
        self.end()
    }

    /// The end of the test's own work, wherever it is taken: the competitors are stopped and
    /// joined, and what they said is collected.
    fn end(&mut self) -> Report {
        // The end is one value and it is set before the join below: a competitor inside
        // `question` stops when the meeting point answers "over", and one still waiting at it
        // is let go by the same answer. Joining without that would wait for a thread that has
        // no reason to return.
        self.gate.abandon();
        self.ended = true;
        let mut silent = Vec::new();
        for competitor in self.competitors.drain(..) {
            let outcome = competitor.handle.join();
            if !competitor.asked.load(Ordering::Relaxed) {
                let why = if self.gate.was_opened() {
                    "never asked: the test ended before it got past the meeting point"
                } else {
                    "never asked: the test's own work never started (Racers::start was not called)"
                };
                silent.push(format!("{}: {why}", competitor.what));
            }
            if let Err(panic) = outcome {
                self.reported
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .push(format!(
                        "{}: {}",
                        competitor.what,
                        what_the_panic_said(panic)
                    ));
            }
        }
        let reported = {
            let mut reported = self
                .reported
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            std::mem::take(&mut *reported)
        };
        Report {
            reported,
            silent,
            covered: self.holds.covered(),
        }
    }
}

impl Drop for Racers {
    fn drop(&mut self) {
        if self.ended {
            // [`Racers::finish`] took the competitors and the report: nothing here is left to
            // stop, and nothing left to say.
            return;
        }
        // The test's own work is over, whatever it ended with: its competitors stop here
        // instead of outliving it.
        let report = self.end();
        if thread::panicking() {
            // The test is already on its way out with its own failure; a second panic here
            // would abort the test binary instead of reporting anything.
            return;
        }
        // Nothing read the report, and a run nobody reported on is the trap this harness is
        // for: a test that lets its racers go instead of calling [`Racers::finish`] fails with
        // what `finish` would have handed it.
        report.report();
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
    /// never had a competitor ask, which is what [`Report`] says apart from the questions that
    /// failed.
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
    use std::panic::AssertUnwindSafe;
    use std::sync::mpsc;
    use std::time::Duration;

    use super::*;

    /// Take the end of a test - [`Racers::finish`] or the drop that ends it - on a thread of its
    /// own, and give back what that thread ended with: a harness whose end stops nothing parks a
    /// competitor forever, and joining it here would park the whole test binary instead of
    /// failing this test. The panic of an end, if it panics, is given back to be raised where
    /// the test's own result is.
    fn end_within<T: Send + 'static>(
        within: Duration,
        end: impl FnOnce() -> T + Send + 'static,
    ) -> thread::Result<T> {
        let (ended, taken) = mpsc::channel();
        let ender = thread::spawn(move || {
            let _ = ended.send(std::panic::catch_unwind(AssertUnwindSafe(end)));
        });
        let outcome = taken
            .recv_timeout(within)
            .expect("the end of a test did not stop and join its competitors");
        ender
            .join()
            .expect("the thread taking the end of a test failed");
        outcome
    }

    /// [`Racers::finish`] under [`end_within`], with the panic it may end with raised here.
    fn finish_within(racers: Racers, within: Duration) -> Report {
        end_within(within, move || racers.finish())
            .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
    }

    /// Spin, with a bound, until `done` holds: a test that would otherwise wait for a competitor
    /// that never comes has to be able to fail instead.
    fn until(done: impl Fn() -> bool) -> bool {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !done() {
            if Instant::now() >= deadline {
                return false;
            }
            thread::yield_now();
        }
        true
    }

    /// A race whose competitor asked nothing is a sequential run that looks like a race, so the
    /// harness says so where the test's result is read - and it says it apart from what the
    /// competitors reported, since a competitor that never asked reported nothing.
    #[test]
    fn finish_reports_a_competitor_that_never_asked() {
        let mut racers = Racers::new();
        racers.spawn("a competitor", || Ok(Asked::AboutTheHold));
        // No [`Racers::start`]: the competitor never gets past the meeting point.
        let report = finish_within(racers, Duration::from_secs(5));
        assert!(
            report.reported.is_empty(),
            "a competitor that never asked reported something: {:#?}",
            report.reported
        );
        assert_eq!(
            report.silent,
            vec![
                "a competitor: never asked: the test's own work never started \
                 (Racers::start was not called)"
                    .to_string()
            ],
            "a competitor that never asked was not reported"
        );
        assert!(
            !report.covered,
            "a run in which nothing was asked was counted as covered"
        );
    }

    /// Whether the two sides met is the harness's own fact: a test can tell that it asked, not
    /// that its ask ran inside one of its holds.
    #[test]
    fn an_ask_that_ran_inside_one_hold_is_what_a_run_covered() {
        let mut racers = Racers::new();
        racers.spawn("a competitor", || Ok(Asked::AboutTheHold));
        racers.start();
        let hold = racers.hold();
        assert!(
            racers.wait_for_a_covered_ask(Instant::now() + Duration::from_secs(5)),
            "no ask ran inside a hold that was still in force after it"
        );
        drop(hold);
        let report = finish_within(racers, Duration::from_secs(5));
        assert!(
            report.covered,
            "an ask that ran from end to end inside a hold was not counted"
        );
        assert!(
            report.reported.is_empty() && report.silent.is_empty(),
            "asking inside a hold reported something: {:#?} {:#?}",
            report.reported,
            report.silent
        );
    }

    /// The other side of the same fact: every competitor asked, and none of the asks ran inside
    /// a hold, so the run covered nothing - which is not a competitor that could not go on.
    #[test]
    fn an_ask_outside_every_hold_is_not_coverage() {
        let asked = Arc::new(AtomicUsize::new(0));
        let mut racers = Racers::new();
        {
            let asked = Arc::clone(&asked);
            racers.spawn("a competitor", move || {
                asked.fetch_add(1, Ordering::Relaxed);
                Ok(Asked::AboutTheHold)
            });
        }
        racers.start();
        // No [`Racers::hold`]: the competitor asks, and never while the test held anything.
        assert!(
            until(|| asked.load(Ordering::Relaxed) > 0),
            "the competitor never asked, so this test says nothing about coverage"
        );
        let report = finish_within(racers, Duration::from_secs(5));
        assert!(
            report.reported.is_empty() && report.silent.is_empty(),
            "the competitor asked and reported nothing: {:#?} {:#?}",
            report.reported,
            report.silent
        );
        assert!(
            !report.covered,
            "an ask made outside every hold was counted as coverage"
        );
    }

    /// A hold in force is not enough either: an ask that found nothing to ask about - the reader
    /// that arrives before the name it reads is published, the taker whose round was given back
    /// under it - asserts nothing, so a run in which every ask was one of those covered nothing
    /// even though the whole run happened inside holds.
    #[test]
    fn an_ask_that_asked_nothing_is_not_coverage() {
        let mut racers = Racers::new();
        racers.spawn("a competitor", || Ok(Asked::Nothing));
        racers.start();
        let hold = racers.hold();
        assert!(
            !racers.wait_for_a_covered_ask(Instant::now() + Duration::from_millis(500)),
            "an ask that found nothing to ask about was counted as coverage"
        );
        drop(hold);
        let report = finish_within(racers, Duration::from_secs(5));
        assert!(
            report.reported.is_empty() && report.silent.is_empty(),
            "an ask that found nothing reported something: {:#?} {:#?}",
            report.reported,
            report.silent
        );
        assert!(
            !report.covered,
            "an ask that found nothing to ask about was counted as coverage"
        );
    }

    /// The ending a test gets by letting its racers go is the same ending: a race that ran is
    /// silent on that path too.
    #[test]
    fn a_race_that_ran_is_silent_when_the_test_lets_its_racers_go() {
        let mut racers = Racers::new();
        racers.spawn("a competitor", || Ok(Asked::AboutTheHold));
        racers.start();
        let hold = racers.hold();
        assert!(
            racers.wait_for_a_covered_ask(Instant::now() + Duration::from_secs(5)),
            "no ask ran inside a hold that was still in force after it"
        );
        drop(hold);
        // No [`Racers::finish`]: the report is not read, and there is nothing to report. The
        // drop is taken on a thread of its own, like every end here: an ending that stops
        // nothing fails this test instead of parking the binary in its `join`.
        end_within(Duration::from_secs(5), move || drop(racers))
            .unwrap_or_else(|panic| std::panic::resume_unwind(panic));
    }

    /// A test that lets its racers go instead of reading its report still hears what `finish`
    /// would have handed it, and the ending still ends a competitor that never got past the
    /// meeting point: a run nobody reported on is the trap this harness exists to close, and an
    /// ending that stops nothing is the other. Both are why the drop is taken on a thread of its
    /// own - a harness whose end parks a competitor fails this test in 5 s instead of parking
    /// the whole test binary in its `join`.
    #[test]
    fn the_end_of_a_test_lets_loose_a_competitor_that_never_started_asking() {
        let mut racers = Racers::new();
        racers.spawn("a competitor", || Ok(Asked::AboutTheHold));
        // Neither [`Racers::start`] nor [`Racers::finish`]: the competitor is still waiting at
        // the meeting point when the test's own work ends, and the report ends with it instead
        // of vanishing.
        let panic = end_within(Duration::from_secs(5), move || drop(racers))
            .expect_err("a test whose competitor never asked was allowed to pass");
        assert!(
            what_the_panic_said(panic).contains("never asked"),
            "the end of the test did not say which competitor never asked"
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
