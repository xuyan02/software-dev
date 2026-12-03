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
//! round the test's own work is in ([`Racers::round`]), each question says what it was asked
//! about ([`Asked`]), and a round counts as covered when one ask was about what it held
//! ([`Rounds`]) - per round, because a round is a window of its own and a run that met in one of
//! them says nothing about the rest ([`Round::wait_for_a_covered_ask`]) - with what the run came
//! to said in the [`Report`]: once, here, rather than in every test deciding how to express "we
//! overlapped" and why its way of reading that is sound. A round's answer is decided once and
//! read by both ([`Coverage`]): a wait that ran out says the round is over as evidence about its
//! window, and an ask still inside that round cannot say otherwise afterwards.

use std::any::Any;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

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
    /// The rounds the test's own work holds, and the asks that were about them: whether this run
    /// covered its window is decided here and nowhere else (see [`Rounds`]).
    rounds: Arc<Rounds>,
    /// One entry per competitor that reported: a question that failed, or a panic of its own.
    /// Not the same list as the competitors that never asked (see [`Report`]).
    reported: Arc<Mutex<Vec<String>>>,
    /// The asks that could not be made at all: not a rule broken and not a round that held
    /// nothing, which is why they are told apart from both (see [`Asked`]).
    unobservable: Arc<Mutex<Vec<String>>>,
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
/// question. A run in which a round was given back without an ask about it is a test whose two
/// sides never met in the window it is about (see [`Racers::round`]): a round is a window of its
/// own, so every one of them has to have been looked at for this run to say anything. Both mean
/// the same thing for the result - this run is no evidence about the implementation either way -
/// and neither of them is "the competitors could not go on", which is what a broken rule is.
///
/// An ask that could not be made is none of the three: the question was there to ask, the round
/// held it, and the observation itself refused ([`Asked::CouldNotAsk`]). It is said apart from
/// a broken rule because it sends a reader somewhere else - at the directory, not at the
/// implementation - and apart from "nothing to ask about" because a run whose asks were all of
/// this kind is no evidence at all, while one that had nothing to ask about is a run that did
/// not meet.
pub(crate) struct Report {
    /// What the competitors reported: a question that failed, or a thread that panicked.
    reported: Vec<String>,
    /// The asks that could not be made at all, and what refused them.
    unobservable: Vec<String>,
    /// The competitors that never asked a single question, and why the harness thinks so.
    silent: Vec<String>,
    /// Whether a competitor asked about every round the test held - the fact that says the two
    /// sides met in the window the test was written for, once for each window it held.
    covered: bool,
}

impl Report {
    /// Read the end of a race where the test's result is. The answers are said apart, because
    /// they send a reader to four different places: a broken rule to the implementation, an ask
    /// that could not be made to the directory, a competitor that never asked to the test's own
    /// work, and a run that covered nothing to the window the test meant to look at.
    pub(crate) fn report(self) {
        assert!(
            self.reported.is_empty(),
            "the competitors of this race reported:\n{:#?}",
            self.reported
        );
        assert!(
            self.unobservable.is_empty(),
            "these asks of this race could not be made, so this run says nothing about the \
             implementation:\n{:#?}",
            self.unobservable
        );
        assert!(
            self.silent.is_empty(),
            "these competitors never asked - a competitor that asks nothing leaves a sequential \
             run that looks like a race:\n{:#?}",
            self.silent
        );
        assert!(
            self.covered,
            "no competitor asked about what every round of the test held: the race was not covered"
        );
    }
}

/// What one competitor's question had to ask about, which the question and not the harness says:
/// the harness sees that a question ran, and only the question knows what it was asked of.
///
/// The asks a race in this crate makes that find nothing are a reader that arrives before the
/// name it reads is published, and a taker that meets a name its own round has not published
/// yet: both run, both assert nothing, and counting either as "the two sides met" is the false
/// coverage this harness exists to avoid. So a `question` returns one of these, and the harness
/// counts its ask only when it says it asked about what its round held ([`Rounds`]).
///
/// The half a question says is the half the harness cannot see, so it is not taken on trust: it
/// is a function of its own - of the path its round publishes, not of the race around it - and
/// the test next to it asks that function what it says with nothing to ask about, with what the
/// test holds, and with the rule broken. Answering "about what the round held" where the
/// function says `Nothing`, or swallowing what a question found instead of reporting it, fails
/// that test - which is what keeps the evidence a race is credited with from being a claim
/// nothing checks.
///
/// The fourth answer is the one that is neither: an observation that could not be made is not
/// the rule broken and not a round that held nothing, so it is a shape of its own rather than
/// an error, and every question maps "I could not look" here instead of deciding on its own
/// whether that is a failure or a silent lack of coverage.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Asked {
    /// The question asked about what its round held - the name being published, the claim just
    /// taken, the session's lease - so it is evidence about the window the test is about.
    AboutTheHold,
    /// The question ran and found nothing to ask about: a name that is not published yet.
    /// Not evidence of anything.
    Nothing,
    /// The question could not be asked at all: the directory, a name or its lock refused, so
    /// neither of the other two answers can be given. Not evidence either way, and said apart
    /// from a rule that was seen broken.
    CouldNotAsk(String),
}

/// The round of a race the test's own work is in - the claim just taken, the lease whose name
/// is being published, the session whose area is there - published from [`Racers::round`] until
/// [`Round::end`] takes it back.
///
/// A round is ended rather than dropped, and [`Self::end`] is the only way to do it, because the
/// end has to happen under the lock the competitors ask under (see [`Rounds`]) and before what
/// the round stands for is given up - together with the give-back, which is why it takes the
/// give-back as a closure instead of leaving it to the caller's next line.
pub(crate) struct Round {
    rounds: Arc<Rounds>,
    /// This round itself, as the competitors ask about it: what it holds, and what it came to.
    /// Held here as well, so a round can be waited on without the lock its asks hold.
    in_force: Arc<InForce>,
}

impl Round {
    /// End this round: take back what it held, and give back the thing it stood for, with no ask
    /// about this round in progress.
    ///
    /// The order is what makes the second half of the coverage evidence sound - a round is taken
    /// back before the claim, name or lease it stands for is given up - and the lock is what
    /// makes it one step with respect to the asks: a competitor asking about this round is
    /// finished before `given_back` runs, and one that arrives after finds no round in force.
    pub(crate) fn end(self, given_back: impl FnOnce()) {
        let mut state = self.rounds.lock();
        state.take_back(&self.in_force);
        given_back();
    }

    /// Wait, with a bound, until a competitor has asked about this round: `false` when nothing
    /// did within the bound, and this run is then over as evidence about the window it holds.
    ///
    /// The bound is this round's. A race calls this in every round it holds - a round is a window
    /// of its own, so a run that met in one of them says nothing about the next - and it is the
    /// reads that follow the call which the covering ask makes sound: an answer that came back at
    /// once because some earlier round was covered would leave them saying nothing about this
    /// one. A race leaves its loop on `false`, so a run that stopped racing pays the bound once.
    ///
    /// `false` is the answer this round keeps: running out of the bound decides the round here
    /// and not in the report, because an ask still inside this round while the bound ran out -
    /// one the end of the round waits for under the lock, see [`Rounds`] - would otherwise mark
    /// it covered after the test has already stopped holding it, and the `break` a race takes on
    /// `false` would come to nothing. The first of the two answers is the round's, and both
    /// readers of a round read that one ([`Coverage`]).
    ///
    /// `false` is not the same as "the two sides never met": an ask that saw the rule broken is
    /// not an ask about the round either ([`Asked`]), so a round like that is uncovered and the
    /// reason is the [`Report`]'s to say. That is why this answers instead of failing the test
    /// itself - a panic here would take the report down with it ([`Drop`] raises nothing over a
    /// test that is already unwinding), and the report is where a competitor that saw the rule
    /// broken is heard.
    pub(crate) fn wait_for_a_covered_ask(&self, within: Duration) -> bool {
        let deadline = Instant::now() + within;
        loop {
            match self.in_force.coverage() {
                Coverage::Covered => return true,
                Coverage::NotCovered => return false,
                Coverage::Undecided => {}
            }
            if Instant::now() >= deadline {
                // The bound is what decided this round: recorded where it was reached, so the
                // report reads this answer instead of taking its own at the end of the round.
                return self.in_force.decide(Coverage::NotCovered) == Coverage::Covered;
            }
            thread::yield_now();
        }
    }
}

impl Drop for Round {
    fn drop(&mut self) {
        // `end` took the round back already, and a test on its way out with its own failure has
        // a reason to be here. Anything else is a round nobody ended: what it held went back
        // without the lock that keeps an ask out, which is the state every question's two
        // observations rest on not happening.
        let still_in_force = {
            let mut state = self.rounds.lock();
            state.take_back(&self.in_force)
        };
        assert!(
            !still_in_force || thread::panicking(),
            "the round of a race was never ended: what it held was given back without taking the \
             round back first (`Round::end`)"
        );
    }
}

/// The round a race's test is in, and what each round it held came to.
///
/// "The competitors asked" is not "the competitors asked while the test held what they ask
/// about", and only the second says a race covered its window. Which of the two a run has is
/// decided here, once: what a test says is when it holds ([`Racers::round`]) and what each
/// competitor asks, and the reason this reading is sound is written here rather than in each
/// race's own comment.
///
/// The reading is per round. A round is the window a race is about - the publication of one name,
/// the take of one claim - so the answer this keeps is "how many of the rounds the test held an
/// ask was about", and not "was there ever one": a run that met in its first round and never
/// again has one window of evidence and four thousand of nothing. The two halves of one round's
/// reading are the round in force and the answer of the question asked of it: what the round
/// holds says there is something to ask about, and a question that says it asked about that thing
/// ([`Asked`]) marks the round covered. What makes those two halves one fact is the lock: a
/// competitor holds it for its whole question and [`Round::end`] takes it to give a round back,
/// so a round cannot end in the middle of an ask about it. "The two observations a question makes
/// belong to one round" is therefore the harness's, and not a convention every race has to
/// re-derive and no one checks - a test that never ends its round has nothing to end it under,
/// and a test that ended one while an ask was inside it cannot be written.
///
/// What this counts is each round's own answer and not a second read of it: a round is covered
/// when an ask was about it and not when one ran past the end of the wait on it ([`Coverage`]),
/// so the count a test may `break` on and the count the [`Report`] is read as have one source.
///
/// Every round the test gives back is counted ([`RoundsState::take_back`]), and a run covers its
/// window only when an ask was about every one of them ([`Rounds::covered`]), so the moment a
/// race publishes its round in is bound to this bookkeeping and not free: a round published
/// before the thing it stands for exists - the window inside a take - is a round the test has to
/// end up holding that thing in (retrying inside the round until it does), because an ask that
/// arrives before the hold finds nothing to ask about ([`Asked::Nothing`]) and cannot make the
/// round covered. A round given back holding nothing therefore fails the run as a window the two
/// sides never met in, whatever the reason it was published empty; [`Racers::round`] is where a
/// race chooses the timing, and it says the same from its side.
struct Rounds {
    state: Mutex<RoundsState>,
}

/// What the rounds are up to: the one in force, and what every round the test held came to.
struct RoundsState {
    /// The round in force - what its questions are asked of - and nothing between two rounds.
    /// The lock is also the exclusion between an ask and the end of the round it is about (see
    /// [`Racers::spawn`] and [`Round::end`]).
    in_force: Option<Arc<InForce>>,
    /// The rounds the test gave back, and how many of them an ask was about: a run covered its
    /// window when the two are equal and there was a round at all.
    ended: usize,
    covered: usize,
}

/// One round in force: the path it published, and what it came to.
struct InForce {
    /// What this round holds, as the one path a question is asked of ([`Racers::round`]).
    subject: PathBuf,
    /// What this round came to: what an ask about it says, or what the wait on it gave up on,
    /// whichever came first (see [`Coverage`]).
    coverage: AtomicU8,
}

impl InForce {
    fn new(subject: &Path) -> Self {
        Self {
            subject: subject.to_path_buf(),
            coverage: AtomicU8::new(Coverage::Undecided as u8),
        }
    }

    /// What this round came to, as the answer stands now.
    fn coverage(&self) -> Coverage {
        Coverage::of(self.coverage.load(Ordering::SeqCst))
    }

    /// Say what this round came to unless that is said already, and answer what it stands at now:
    /// the first answer wins, so the wait on a round and the report of it cannot give two.
    fn decide(&self, answer: Coverage) -> Coverage {
        match self.coverage.compare_exchange(
            Coverage::Undecided as u8,
            answer as u8,
            Ordering::SeqCst,
            Ordering::SeqCst,
        ) {
            Ok(_) => answer,
            Err(decided) => Coverage::of(decided),
        }
    }
}

/// What one round came to, decided once and read by both the wait on the round and the report of
/// the run: "an ask was about this round" and "the wait on this round ran out" are the same
/// question asked at two moments, and two answers to it would let a race `break` on an uncovered
/// round while the report still called the run covered.
///
/// An ask is about a round for as long as it holds the round's lock ([`Rounds`]), and the end of
/// the round waits for that lock too - so an ask that was still inside a round when its bound ran
/// out finishes *after* the test has decided the round did not cover it. Recorded as one answer
/// where each of the two is reached, that ask no longer changes what the round came to: the
/// window is over as evidence at the moment the test stopped holding it, and the report says so.
#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
enum Coverage {
    /// Nobody has said yet: an ask about this round can still make it covered.
    Undecided = 0,
    /// An ask was about this round while the test held it: the two sides met in its window.
    Covered = 1,
    /// The wait on this round ran out first: a round whose two sides did not meet in the window
    /// it holds, whatever an ask still inside it goes on to observe.
    NotCovered = 2,
}

impl Coverage {
    fn of(decided: u8) -> Self {
        match decided {
            value if value == Self::Covered as u8 => Self::Covered,
            value if value == Self::NotCovered as u8 => Self::NotCovered,
            _ => Self::Undecided,
        }
    }
}

impl RoundsState {
    /// Take the round in force back, and count what it came to. Called with the lock held, so no
    /// ask about this round is in progress; answers `false` for a round that was not the one in
    /// force, which is how a `Round` that already ended says nothing twice when it is dropped.
    fn take_back(&mut self, round: &InForce) -> bool {
        match self.in_force.as_deref() {
            Some(in_force) if std::ptr::eq(in_force, round) => {
                self.in_force = None;
                self.ended += 1;
                // The round's own answer, not one taken again here: a round the wait gave up on
                // is over as evidence even if an ask inside it finished first (see [`Coverage`]).
                if round.coverage() == Coverage::Covered {
                    self.covered += 1;
                }
                true
            }
            _ => false,
        }
    }
}

impl Rounds {
    fn new() -> Self {
        Self {
            state: Mutex::new(RoundsState {
                in_force: None,
                ended: 0,
                covered: 0,
            }),
        }
    }

    /// The round in force, with the lock that keeps it in force for as long as this is held.
    fn lock(&self) -> MutexGuard<'_, RoundsState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Whether an ask was about every round the test held - the answer a run gives to whether it
    /// covered its window, and `false` for a test that held no round at all.
    fn covered(&self) -> bool {
        let state = self.lock();
        state.ended > 0 && state.covered == state.ended
    }
}

impl Racers {
    pub(crate) fn new() -> Self {
        Self {
            gate: Arc::new(Gate::new()),
            rounds: Arc::new(Rounds::new()),
            reported: Arc::new(Mutex::new(Vec::new())),
            unobservable: Arc::new(Mutex::new(Vec::new())),
            competitors: Vec::new(),
            ended: false,
        }
    }

    /// Ask `question` in a competing thread, from [`Racers::start`] until the test's own work
    /// ends.
    ///
    /// `question` is asked of the path the round in force published ([`Racers::round`]), and only
    /// while one is in force: a competitor that finds no round has nothing to ask about, which is
    /// the state before a test's first round and between two of them. That path is the whole of
    /// what a question is given, so "what this ask was about" is a function of one path and not
    /// of a cell the test keeps private - and the same function can be asked of a directory by a
    /// test of its own.
    ///
    /// A `question` that fails ends its competitor and is reported by [`Racers::finish`]: a
    /// competitor that cannot ask any more is not one the test can still rely on. A question that
    /// could not be asked ([`Asked::CouldNotAsk`]) is said apart from that, and the competitor
    /// goes on asking: the next look may well be answered. A competitor that never asks at all -
    /// the test never opened the meeting point, or it ended before this one got there - is
    /// reported by the same call, apart from the questions that failed. Every ask that was about
    /// what the round in force held marks that round covered: the question says that half
    /// ([`Asked`]), the harness the other ([`Rounds`]) - and a run covered its window only when
    /// that happened in every round it held.
    pub(crate) fn spawn(
        &mut self,
        what: &'static str,
        question: impl Fn(&Path) -> Result<Asked> + Send + 'static,
    ) {
        let gate = Arc::clone(&self.gate);
        let rounds = Arc::clone(&self.rounds);
        let asked = Arc::new(AtomicBool::new(false));
        let asked_by_competitor = Arc::clone(&asked);
        let reported = Arc::clone(&self.reported);
        let unobservable = Arc::clone(&self.unobservable);
        let handle = thread::spawn(move || {
            if !gate.wait() {
                // The test's own work was over before this competitor got to the meeting
                // point: it never had anything to ask about, and it ends without asking.
                return;
            }
            while gate.is_asking() {
                // The round this ask is about, and the lock that keeps its end out of this ask:
                // one guard, because asking about a round and ending it are the two sides that
                // must not overlap ([`Rounds`]).
                let state = rounds.lock();
                let Some(in_force) = state.in_force.clone() else {
                    // No round is in force: there is nothing to ask about, and nothing is being
                    // ended under anything.
                    drop(state);
                    thread::yield_now();
                    continue;
                };
                asked_by_competitor.store(true, Ordering::Relaxed);
                let outcome = question(&in_force.subject);
                // Written on the round it was about, while that round is still in force, which is
                // what makes it "the two sides met" and not "a question ran at some point" - and
                // as the round's answer rather than a value taken again at its end ([`Coverage`]).
                if matches!(outcome, Ok(Asked::AboutTheHold)) {
                    in_force.decide(Coverage::Covered);
                }
                drop(state);
                match outcome {
                    Ok(Asked::AboutTheHold | Asked::Nothing) => {}
                    Ok(Asked::CouldNotAsk(why)) => {
                        // A question that could not look says so here and keeps asking: this is
                        // not the implementation breaking, and it is not coverage either.
                        let said = format!("{what}: {why}");
                        let mut unobservable = unobservable
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        if !unobservable.contains(&said) {
                            unobservable.push(said);
                        }
                    }
                    Err(error) => {
                        reported
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner())
                            .push(format!("{what}: {error:#}"));
                        // Nothing is being asked any more: the test reports it instead.
                        return;
                    }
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

    /// The round the test's own work is in now, until [`Round::end`]: what its competitors ask
    /// about - the claim that was just taken, the lease whose name is being published, the
    /// session whose area is being filled - said as the one path a question is asked of.
    ///
    /// One round at a time: two in force at once would leave a competitor asking about one of
    /// them, and the end of a round takes the whole of it back ([`Rounds`]).
    ///
    /// It may be published before the thing it stands for exists - some of these tests publish
    /// the round for the window inside the take itself (the publication of a lease name) - and an
    /// ask that gets there first finds nothing and says so ([`Asked`]), so such an ask is not
    /// counted as covering the take. It may equally be published once the thing is the test's
    /// own. Which of the two a race is about is the race's to say, and its questions say what
    /// they were asked about either way - but the two timings are not interchangeable with the
    /// bookkeeping: every round the test gives back is counted and a run covers its window only
    /// when an ask was about every one of them ([`Rounds`]), so a round published before the hold
    /// has to be one the test ends up holding its thing in. A race whose take can be refused
    /// either retries inside the round until it holds what the round stands for, or publishes the
    /// round once it does; a round given back holding nothing is a round no ask could be about
    /// ([`Asked::Nothing`]), and the run then fails as not covered instead of as a race. Ending
    /// it takes back what it held before the thing itself is given up, which [`Round::end`] does
    /// in one step.
    pub(crate) fn round(&self, subject: &Path) -> Round {
        let mut state = self.rounds.lock();
        assert!(
            state.in_force.is_none(),
            "a round was published while one was still in force: a race has one round at a time"
        );
        let in_force = Arc::new(InForce::new(subject));
        state.in_force = Some(Arc::clone(&in_force));
        Round {
            rounds: Arc::clone(&self.rounds),
            in_force,
        }
    }

    /// Stop the competitors and hand back what the race ended with: what they reported, the asks
    /// that could not be made, the ones that never asked, and whether an ask was about every round
    /// of the test.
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
                    "never asked: the test ended before this competitor found a round to ask about"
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
        let unobservable = {
            let mut unobservable = self
                .unobservable
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            std::mem::take(&mut *unobservable)
        };
        Report {
            reported,
            unobservable,
            silent,
            covered: self.rounds.covered(),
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
        racers.spawn("a competitor", |_| Ok(Asked::AboutTheHold));
        // No [`Racers::start`]: the competitor never gets past the meeting point.
        let report = finish_within(racers, Duration::from_secs(5));
        assert!(
            report.reported.is_empty() && report.unobservable.is_empty(),
            "a competitor that never asked reported something: {:#?} {:#?}",
            report.reported,
            report.unobservable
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

    /// A competitor asks about the round in force and about nothing else: a race that started
    /// and never published a round is a competitor with nothing to ask about, and that is said as
    /// a competitor that never asked rather than counted as coverage of a window nobody held.
    #[test]
    fn a_competitor_that_finds_no_round_does_not_ask() {
        let asked = Arc::new(AtomicUsize::new(0));
        let mut racers = Racers::new();
        {
            let asked = Arc::clone(&asked);
            racers.spawn("a competitor", move |_| {
                asked.fetch_add(1, Ordering::Relaxed);
                Ok(Asked::AboutTheHold)
            });
        }
        racers.start();
        // No [`Racers::round`]: there is nothing to ask about, so the competitor is not asked,
        // rather than asked about nothing and counted.
        let report = finish_within(racers, Duration::from_secs(5));
        assert_eq!(
            asked.load(Ordering::Relaxed),
            0,
            "a competitor was asked about a race that published no round"
        );
        assert!(
            report.reported.is_empty() && report.unobservable.is_empty(),
            "the competitor reported something: {:#?} {:#?}",
            report.reported,
            report.unobservable
        );
        assert_eq!(
            report.silent,
            vec![
                "a competitor: never asked: the test ended before this competitor found a round \
                 to ask about"
                    .to_string()
            ],
            "a run in which no round was ever in force was not reported as one that asked nothing"
        );
        assert!(
            !report.covered,
            "an ask about no round at all was counted as coverage"
        );
    }

    /// Whether the two sides met is the harness's own fact: a test can tell that it asked, not
    /// that its ask was about the round it published.
    #[test]
    fn an_ask_about_a_round_is_what_a_run_covered() {
        let mut racers = Racers::new();
        racers.spawn("a competitor", |_| Ok(Asked::AboutTheHold));
        racers.start();
        let round = racers.round(Path::new("a-name"));
        // The round's own answer: the ask was about it, so this says so and the reads that follow
        // would be the state that ask saw.
        assert!(
            round.wait_for_a_covered_ask(Duration::from_secs(5)),
            "no ask about the round in force was counted"
        );
        round.end(|| {});
        let report = finish_within(racers, Duration::from_secs(5));
        assert!(
            report.covered,
            "an ask about the round in force was not counted"
        );
        assert!(
            report.reported.is_empty() && report.silent.is_empty(),
            "asking about a round reported something: {:#?} {:#?}",
            report.reported,
            report.silent
        );
    }

    /// Coverage is per round: a run that met in its first round and never again has one window of
    /// evidence and the rest of its rounds saying nothing, so the round no ask was about fails the
    /// wait - and the report says the run did not cover what it held.
    #[test]
    fn a_round_after_a_covered_one_is_not_covered_by_it() {
        let mut racers = Racers::new();
        racers.spawn("a competitor", |subject| {
            // Only the first round is one this ask is about: the second is a round the two sides
            // never met in, with an ask that ran and found nothing.
            Ok(if subject == Path::new("the-first-round") {
                Asked::AboutTheHold
            } else {
                Asked::Nothing
            })
        });
        racers.start();
        let first = racers.round(Path::new("the-first-round"));
        assert!(
            first.wait_for_a_covered_ask(Duration::from_secs(5)),
            "no ask about the first round was counted"
        );
        first.end(|| {});
        let second = racers.round(Path::new("the-second-round"));
        assert!(
            !second.wait_for_a_covered_ask(Duration::from_millis(500)),
            "a round was covered by an ask that was about an earlier round"
        );
        second.end(|| {});
        let report = finish_within(racers, Duration::from_secs(5));
        assert!(
            report.reported.is_empty() && report.silent.is_empty(),
            "a run of two rounds reported something: {:#?} {:#?}",
            report.reported,
            report.silent
        );
        assert!(
            !report.covered,
            "a round no ask was about was counted as covered because an earlier round was"
        );
    }

    /// The wait and the report answer one question and have to give one answer: an ask still
    /// inside a round when that round's bound runs out finishes - the end of the round waits for
    /// the lock the ask holds - and would otherwise mark the round covered *after* the test was
    /// told the round was not. A race breaks its loop on that `false`, so a report that took the
    /// late ask would let a race stop racing on its first round and still pass as covered.
    #[test]
    fn a_round_a_wait_gave_up_on_is_not_covered_by_an_ask_that_ran_past_it() {
        let asking = Arc::new(AtomicBool::new(false));
        let release = Arc::new(AtomicBool::new(false));
        let mut racers = Racers::new();
        {
            let asking = Arc::clone(&asking);
            let release = Arc::clone(&release);
            racers.spawn("a slow ask", move |_| {
                asking.store(true, Ordering::SeqCst);
                // Bounded, like every wait here: a harness that never ended its round under this
                // ask fails the test below instead of parking the binary.
                let deadline = Instant::now() + Duration::from_secs(5);
                while !release.load(Ordering::SeqCst) && Instant::now() < deadline {
                    thread::yield_now();
                }
                Ok(Asked::AboutTheHold)
            });
        }
        racers.start();
        let round = racers.round(Path::new("a-name"));
        assert!(
            until(|| asking.load(Ordering::SeqCst)),
            "the competitor never asked, so this test says nothing about a wait that ran out"
        );
        // The wait runs out while the ask is still inside the round: this round is over as
        // evidence about its window, and `false` is the answer it keeps.
        assert!(
            !round.wait_for_a_covered_ask(Duration::from_millis(200)),
            "the wait answered for a round no ask had been about yet"
        );
        // The ask finishes now - after the bound, and before the round is given back - and says
        // it was about this round. That answer cannot take the round back to covered.
        release.store(true, Ordering::SeqCst);
        round.end(|| {});
        let report = finish_within(racers, Duration::from_secs(5));
        assert!(
            report.reported.is_empty() && report.silent.is_empty(),
            "a run of one round reported something: {:#?} {:#?}",
            report.reported,
            report.silent
        );
        assert!(
            !report.covered,
            "a round the wait gave up on was counted as covered by the ask it ran out waiting for"
        );
    }

    /// The round a question is asked about cannot end under it: the ask holds the lock the end
    /// of a round takes, so "the two observations of one ask belong to one round" is the
    /// harness's and not each race's own. A round that could be ended under an ask would let a
    /// correct implementation look broken - the question's second read would be about a round
    /// that is already given back.
    #[test]
    fn a_round_is_not_ended_under_an_ask_about_it() {
        let asking = Arc::new(AtomicBool::new(false));
        let release = Arc::new(AtomicBool::new(false));
        let mut racers = Racers::new();
        {
            let asking = Arc::clone(&asking);
            let release = Arc::clone(&release);
            racers.spawn("a competitor", move |_| {
                asking.store(true, Ordering::SeqCst);
                // Bounded, like every wait here: a harness that let this round end under this
                // ask fails the test below instead of parking the binary in a spin that only a
                // release nobody sends would end.
                let deadline = Instant::now() + Duration::from_secs(5);
                while !release.load(Ordering::SeqCst) && Instant::now() < deadline {
                    thread::yield_now();
                }
                Ok(Asked::AboutTheHold)
            });
        }
        racers.start();
        let round = racers.round(Path::new("a-name"));
        assert!(
            until(|| asking.load(Ordering::SeqCst)),
            "the competitor never asked, so this test says nothing about the end of a round"
        );
        let given_back = Arc::new(AtomicBool::new(false));
        let ender = {
            let given_back = Arc::clone(&given_back);
            thread::spawn(move || round.end(move || given_back.store(true, Ordering::SeqCst)))
        };
        // The ask is still inside its question: the round cannot be given back under it.
        thread::sleep(Duration::from_millis(50));
        let given_back_under_the_ask = given_back.load(Ordering::SeqCst);
        // Released before the result is read, so a harness that gave the round back too early
        // fails here rather than leaving an ask nobody releases behind it.
        release.store(true, Ordering::SeqCst);
        ender.join().expect("the thread ending the round failed");
        assert!(
            !given_back_under_the_ask,
            "a round was given back in the middle of an ask about it"
        );
        assert!(
            given_back.load(Ordering::SeqCst),
            "the round was never given back"
        );
        let report = finish_within(racers, Duration::from_secs(5));
        assert!(
            report.covered,
            "the ask that ran inside the round before it ended was not counted"
        );
    }

    /// A round that nobody ends is a round whose thing went back without the lock an ask needs:
    /// the harness says so where the test's result is, like every other half of its protocol
    /// that a test could otherwise drop silently.
    #[test]
    fn a_round_that_is_not_ended_fails_the_test() {
        let mut racers = Racers::new();
        racers.spawn("a competitor", |_| Ok(Asked::AboutTheHold));
        racers.start();
        let round = racers.round(Path::new("a-name"));
        assert!(
            round.wait_for_a_covered_ask(Duration::from_secs(5)),
            "no ask about the round in force was counted"
        );
        let panic = end_within(Duration::from_secs(5), move || drop(round))
            .expect_err("a round dropped without being ended was allowed to pass");
        assert!(
            what_the_panic_said(panic).contains("never ended"),
            "the harness did not say that the round was never ended"
        );
        let report = racers.finish();
        assert!(
            report.covered,
            "the ask made inside the round was not counted"
        );
    }

    /// A round in force is not enough either: an ask that found nothing to ask about - the reader
    /// that arrives before the name it reads is published - asserts nothing, so its round is
    /// never covered and the wait on that round is what fails the test.
    #[test]
    fn an_ask_that_asked_nothing_is_not_coverage() {
        let asked = Arc::new(AtomicUsize::new(0));
        let mut racers = Racers::new();
        {
            let asked = Arc::clone(&asked);
            racers.spawn("a competitor", move |_| {
                asked.fetch_add(1, Ordering::Relaxed);
                Ok(Asked::Nothing)
            });
        }
        racers.start();
        let round = racers.round(Path::new("a-name"));
        assert!(
            until(|| asked.load(Ordering::Relaxed) > 0),
            "the competitor never asked, so this test says nothing about coverage"
        );
        // The ask ran and said it had nothing to ask about: this round is never covered, and the
        // wait on it says so instead of counting the ask as the evidence it is not.
        assert!(
            !round.wait_for_a_covered_ask(Duration::from_millis(500)),
            "an ask that found nothing to ask about was counted as coverage"
        );
        round.end(|| {});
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

    /// An ask that could not be made is neither a broken rule nor an ask about nothing, and the
    /// harness says it apart from both: a run whose asks were all of this kind is no evidence
    /// about the implementation, and the reader is sent to the directory rather than to the code.
    #[test]
    fn an_ask_that_could_not_be_made_is_not_a_broken_rule() {
        let mut racers = Racers::new();
        racers.spawn("a competitor", |_| {
            Ok(Asked::CouldNotAsk("the directory refused".to_string()))
        });
        racers.start();
        let round = racers.round(Path::new("a-name"));
        assert!(
            until(|| !racers
                .unobservable
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .is_empty()),
            "the competitor never said that its ask could not be made"
        );
        round.end(|| {});
        let report = finish_within(racers, Duration::from_secs(5));
        assert!(
            report.reported.is_empty(),
            "an ask that could not be made was reported as a rule that was seen broken: {:#?}",
            report.reported
        );
        assert_eq!(
            report.unobservable,
            vec!["a competitor: the directory refused".to_string()],
            "an ask that could not be made was not said apart from a broken rule"
        );
        assert!(
            !report.covered,
            "an ask that could not be made was counted as coverage"
        );
        let panic = end_within(Duration::from_secs(5), move || report.report())
            .expect_err("a run whose asks could not be made was allowed to pass");
        assert!(
            what_the_panic_said(panic).contains("could not be made"),
            "the end of the race did not say that its asks could not be made"
        );
    }

    /// The ending a test gets by letting its racers go is the same ending: a race that ran is
    /// silent on that path too.
    #[test]
    fn a_race_that_ran_is_silent_when_the_test_lets_its_racers_go() {
        let mut racers = Racers::new();
        racers.spawn("a competitor", |_| Ok(Asked::AboutTheHold));
        racers.start();
        let round = racers.round(Path::new("a-name"));
        assert!(
            round.wait_for_a_covered_ask(Duration::from_secs(5)),
            "no ask about the round in force was counted"
        );
        round.end(|| {});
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
        racers.spawn("a competitor", |_| Ok(Asked::AboutTheHold));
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

/// The races of the lifecycle's two leases: a claim's `init.lock`
/// ([`crate::lifecycle::Initialisation`]) and a clone's `clone.lock`
/// ([`crate::lifecycle::CloneLease`]).
///
/// Each asks its question of a directory through a function of its own, and the test beside the
/// question checks the answers that function has to tell apart - so the coverage evidence a race
/// rests on is evidence here, of a function asked of a directory, and not of a report that
/// happened to count. That is why the question, the ask and the race that uses it are one file:
/// what a race may claim to have covered is decided by the ask, which is why it is written next
/// to the harness that trusts it ([`crate::race`]) rather than next to the rules it is about
/// (`crate::lifecycle`).
mod lifecycle {
    use std::fs;
    use std::path::Path;
    use std::time::Duration;

    use tempfile::TempDir;

    use super::*;
    use crate::lifecycle::claim::{INITIALISATION_LEASE, Initialisation};
    use crate::lifecycle::clone::{CLONE_LEASE, CloneLease};
    use crate::lifecycle::{ClaimOfADirectory, clone_leftover, forget_clone_leftover};
    use crate::lifecycle_tests::a_clone_lease_of;
    use crate::object::repo::ARCHE_DIR;
    use crate::util::{Lease, LeaseState, Take, assert_a_held_name_is_never_read_as_gone};

    /// What one ask of a claim's name observed: the name as the ask found it, and what the take
    /// answered - one value, built in one place ([`Self::ask`]), because the second only means
    /// something next to the first.
    ///
    /// The claim a take was handed, if it was handed one, belongs to this value and goes back when
    /// it is dropped: what an observation is worth is read from it ([`Self::said`]), and reading is
    /// not the owner's job here - a caller that wants the claim to stay keeps it, instead of finding
    /// that the reading took it away.
    struct TakeOfAClaim {
        /// What the name said about its holder as this ask found it.
        state: LeaseState,
        /// What the take answered, and the claim it was handed if it answered with one.
        taken: Take<Lease>,
    }

    impl TakeOfAClaim {
        /// Ask as a second initialisation does: read the name, then take it, in that order and in
        /// one call.
        ///
        /// The two reads are one call so that no caller can take a name first and ask what was there
        /// after it, which would read every take of a held name as a name nobody held. Both are
        /// under the round this ask belongs to, which is what keeps the two about one round rather
        /// than about the two sides of a take that a competing round ended. What the take answered
        /// is the take's own, with the two answers that are not a claim said apart ([`Take`]), so
        /// "another initialisation holds it" and "the name could not be asked about" are not told
        /// apart by a second look at the name.
        fn ask(name: &Path, tmp: &Path) -> Result<Self> {
            let state = Lease::state(name);
            Ok(Self {
                state,
                taken: Lease::take_said_apart(name, tmp)?,
            })
        }

        /// What this observation is worth: whether it was an ask about the claim the test held, an
        /// ask about nothing, an ask that could not be made, or the rule this race is about seen
        /// broken.
        ///
        /// A name that has a holder and a take that says it is nobody's is a second initialisation
        /// being handed the claim of a live one - it would fill the directory the first one is
        /// filling, and the name the first one holds would be gone. Every later reader of that
        /// answer acts on it, so the ask that saw it reports it: a `Report` in which the run is
        /// covered by the very ask that saw the rule broken would say the opposite of what happened.
        fn said(&self) -> Result<Asked> {
            match (self.state, &self.taken) {
                // The name could not be asked about - as this ask looked, or as its take met it:
                // neither a rule broken nor an ask about anything, and the reader of the report is
                // sent to the directory rather than here.
                (LeaseState::Unknown, _) | (_, Take::CouldNotAsk) => Ok(Asked::CouldNotAsk(
                    "the claim of an initialisation could not be asked about".to_string(),
                )),
                // The name is somebody's, and its take was told so: the answer a second
                // initialisation has to be given while the claim is held, and the one this race
                // counts.
                (LeaseState::Held, Take::HeldByAnotherHolder) => Ok(Asked::AboutTheHold),
                // The name has a holder and the take says it is nobody's.
                (LeaseState::Held, Take::Taken(_)) => Err(anyhow::anyhow!(
                    "the claim of a live initialisation was handed out again"
                )),
                // Nothing to ask about: this round's name was not published yet, and what the take
                // was handed or told is about a name no round of this test holds.
                (_, _) => Ok(Asked::Nothing),
            }
        }
    }

    /// What a second initialisation asks of the claim this round holds: [`Lease::take`] of the
    /// claim's name - the question `Initialisation::claim` asks - and what its answer means
    /// ([`TakeOfAClaim::said`]).
    ///
    /// The harness sees that an ask ran and that a round of this test was in force ([`Racers::round`]
    /// and `crate::race::Rounds`), and this says what the ask was about ([`Asked`]), so the answer is
    /// not a formality: a take of a name that is held here and says it is nobody's is the claim of a
    /// live initialisation handed out again, and the ask that saw it reports it instead of counting
    /// itself as the coverage that says the two sides met.
    ///
    /// A function of the directory rather than a closure inside the race below, because the half of
    /// the coverage evidence the harness cannot see is this one: asked of a directory, and of a take
    /// that answers wrongly ([`TakeOfAClaim`]), it is a test of its own - one that fails when it
    /// stops telling "nothing to ask about" from "the claim of a live initialisation was handed out
    /// again".
    fn a_second_initialisation_of_a_claim(dir: &Path) -> Result<Asked> {
        let observed = match TakeOfAClaim::ask(&dir.join(INITIALISATION_LEASE), &dir.join("tmp")) {
            Ok(observed) => observed,
            // The name could not be looked at or taken at all: not a rule seen broken.
            Err(error) => return Ok(Asked::CouldNotAsk(format!("{error:#}"))),
        };
        observed.said()
    }

    /// The question of a second initialisation, asked of a directory instead of a race: the answers
    /// it has to tell apart, and the one it reports rather than counts. Swallowing the take that was
    /// told "nobody's" about a held claim - the `drop(claim)` this replaced - or answering "about
    /// what the test holds" to a name nothing held makes this test fail, which is what keeps the
    /// race's coverage evidence from being a claim nothing checks.
    #[test]
    fn the_question_of_a_second_initialisation_says_what_it_asked_about() {
        let temp = TempDir::new().unwrap();
        let dir = temp.path().join(ARCHE_DIR);
        fs::create_dir_all(&dir).unwrap();
        let tmp = dir.join("tmp");
        let name = dir.join(INITIALISATION_LEASE);

        // Nothing published yet: a second initialisation asking before this round's claim is taken
        // has nothing to ask about, and a race that counted it would have covered nothing.
        assert_eq!(
            a_second_initialisation_of_a_claim(&dir).unwrap(),
            Asked::Nothing,
            "an ask about a claim no round held was counted as an ask about a held claim"
        );

        let claim = Lease::take(&name, &tmp)
            .unwrap()
            .expect("the claim was free");
        assert_eq!(
            a_second_initialisation_of_a_claim(&dir).unwrap(),
            Asked::AboutTheHold,
            "an ask that was told a held claim was somebody's was not counted as an ask about it"
        );
        drop(claim);
        // The name a holder that is gone left behind: a take of it is a claim of this ask's own, not
        // an ask about the claim of a round.
        assert_eq!(
            a_second_initialisation_of_a_claim(&dir).unwrap(),
            Asked::Nothing,
            "a claim taken from a name no round held was counted as an ask about a held one"
        );

        // What the answers that no correct take gives are worth, built by hand: a held name handed
        // out again is the regression this race fails on, and the ask that meets it reports it.
        let handed_out = TakeOfAClaim {
            state: LeaseState::Held,
            taken: Lease::take_said_apart(&name, &tmp).unwrap(),
        };
        let error = handed_out.said().expect_err(
            "the claim of a live initialisation was handed out again and reported as coverage",
        );
        assert!(
            format!("{error:#}").contains("handed out again"),
            "the ask failed for another reason: {error:#}"
        );
        // The claim it was handed went back with the observation, and not by reading it.
        drop(handed_out);
        assert!(
            !name.exists(),
            "the claim handed to an ask outlived the observation it was part of"
        );
        // A name that cannot be asked about is neither of the two answers above.
        assert_eq!(
            TakeOfAClaim {
                state: LeaseState::Unknown,
                taken: Take::CouldNotAsk,
            }
            .said()
            .unwrap(),
            Asked::CouldNotAsk(
                "the claim of an initialisation could not be asked about".to_string()
            ),
            "a name that could not be asked about was reported as a rule that was seen broken"
        );
    }

    /// The claim's `init.lock` is published the way every other lease name is - built and locked
    /// under `tmp/` and renamed onto the name - so a second initialisation asking in the middle of
    /// that publication is never told the claim is nobody's. It would fill a directory the first
    /// one is filling, and the name the first one holds would be gone.
    ///
    /// Each round claims a directory of its own: giving a claim back removes the directory, and a
    /// directory that comes back carries a new `tmp/leases.lock`, so a shared one would let the two
    /// sides publish on behalf of two different lock files.
    ///
    /// The two sides are serialised by that lock - a take looks at the name and publishes it under
    /// it - so the regression this race fails on is a taker that checks and publishes without it.
    /// The evidence that they met is a competitor's take made while this thread said the claim's
    /// name was what its round held ([`Racers::round`]), and the round is given back by
    /// `Round::end`: a take published by one competitor never outlives its own ask, so "the name was
    /// held" and "the take was told nobody's" are two observations of one round
    /// ([`a_second_initialisation_of_a_claim`]). The window *inside* one take is what
    /// `util::tests::a_name_being_published_is_never_read_as_a_name_nobody_holds` asks about: a
    /// state-only reader is the only one that can meet it.
    #[test]
    fn a_claim_being_published_is_never_read_as_a_claim_nobody_owns() {
        let temp = TempDir::new().unwrap();
        let rounds = 200;
        let contenders = 3;
        let mut racers = Racers::new();
        for _ in 0..contenders {
            racers.spawn(
                "a second initialisation",
                a_second_initialisation_of_a_claim,
            );
        }
        racers.start();
        // The overlap is what this test is for: every round's claim is held until a competitor has
        // asked about it, so a run which scheduled the two sides apart fails as "not covered" at the
        // round it missed instead of passing without ever having raced anything. The bound is that
        // round's, not the test's: an earlier round's ask cannot cut the wait on a later one short.
        let waited_for = Duration::from_secs(5);
        for round in 0..rounds {
            let root = temp.path().join(format!("round-{round}"));
            let dir = root.join(ARCHE_DIR);
            fs::create_dir_all(&dir).unwrap();
            let name = dir.join(INITIALISATION_LEASE);
            // The claim this round is about, taken before the round is published: a round is the
            // window in which this thread holds the claim, and an ask about it is evidence only
            // while it is in force, so a round published for a claim that is not taken yet would
            // stand for a hold the test does not have - and would have to be given back holding
            // nothing whenever a competitor took the claim first, which the harness reads as a round
            // no ask was about. The window inside the take itself is not what this race is about (see
            // the doc above), so there is nothing here for the round to be published early for.
            let mut attempts = 0;
            let claim = loop {
                attempts += 1;
                assert!(
                    attempts <= 10_000,
                    "no claim got past the competitors in round {round}"
                );
                match Initialisation::claim(&root) {
                    Ok(ClaimOfADirectory::Taken(claim)) => break claim,
                    // A competitor holds the claim: the answer a second initialisation is given
                    // while the claim is held, and the one case this round retries.
                    Ok(ClaimOfADirectory::HeldByAnotherInitialisation) => continue,
                    // A directory that stopped being a claim: this round made its own directory and
                    // only leases are published in it, so the answer cannot be this round's - a
                    // competitor that gave the directory up as a repository while this round waited
                    // is a finding of its own rather than one more attempt.
                    Ok(ClaimOfADirectory::NotAClaim) => panic!(
                        "the directory of round {round} stopped being a claim, so no claim of this \
                     round could be taken"
                    ),
                    // A name that could not be asked about is no competitor - the take says so
                    // itself ([`Take`]) instead of the name being read back after it - and
                    // reporting it as one would send the reader of this failure at the scheduler
                    // instead of at the directory.
                    Ok(ClaimOfADirectory::CouldNotAsk) => panic!(
                        "the claim at {} could not be asked about, so no claim of round {round} was \
                     refused by a competitor",
                        name.display()
                    ),
                    Err(error) => panic!("claiming a free directory failed: {error:#}"),
                }
            };
            // The round this test is about, published once the claim is this thread's: every ask
            // counted for it is one about a claim the test holds.
            let held_by_round = racers.round(&dir);
            let covered = held_by_round.wait_for_a_covered_ask(waited_for);
            // Read while this round is still in force, so this is the state the asks of this round
            // saw: a claim handed out again leaves the name of the claim this thread holds elsewhere.
            assert_a_held_name_is_never_read_as_gone(&name, "a claim");
            // The claim is given back inside the end of the round: an ask counted there was one about
            // a claim this thread still had.
            held_by_round.end(|| drop(claim));
            if !covered {
                break;
            }
        }
        racers.finish().report();
    }

    /// The marker of a clone in `dir` as one look found it: `None` when there was no marker to ask
    /// about, and what it says about its holder when there was one.
    ///
    /// [`Lease::state`] alone tells neither: it answers `Free` both for a name nobody published and
    /// for one that is there with nobody holding it. Only the second is a marker this race can ask
    /// about, and a name is published with its lock already on it ([`take_lock_file`]), so a marker
    /// that is there with nobody holding it is the leftover of a clone that is gone - never a clone
    /// that is still filling the directory.
    fn a_clone_marker(dir: &Path) -> Option<LeaseState> {
        let name = dir.join(CLONE_LEASE);
        name.is_file().then(|| Lease::state(&name))
    }

    /// What one command opening a clone's directory observed: the marker as the call found it, and
    /// the marker after it - one value, because the second only means something next to the first.
    struct OpeningOfACloneDirectory {
        /// The marker as this ask found it, or `None` when there was none to ask about.
        found: Option<LeaseState>,
        /// The marker after the call, or `None` when it was taken down.
        left: Option<LeaseState>,
    }

    impl OpeningOfACloneDirectory {
        /// Open the directory as every command does: look at the marker, then forget a marker nobody
        /// holds ([`forget_clone_leftover`]). One call, so that both looks belong to the call this
        /// ask is about and not one to a look before it and one to a look after.
        fn open(dir: &Path) -> Self {
            let found = a_clone_marker(dir);
            forget_clone_leftover(dir);
            Self {
                found,
                left: a_clone_marker(dir),
            }
        }

        /// What this observation is worth: whether it was an ask about a marker the test held, an ask
        /// about nothing, an ask that could not be made, or the rule this race is about seen broken.
        ///
        /// The rule is one direction: a marker that was held as this call looked, and that is not held
        /// after it, was taken away from a clone that is still filling the directory. The other
        /// direction - a marker that was there with nobody holding it, and that the call left held - is
        /// not that rule: a name is published with its lock on it ([`take_lock_file`]), so the only
        /// marker a look can find with nobody holding it is the leftover of a clone that is gone, and
        /// a clone that starts in that directory takes that leftover over ([`CloneLease::take`]). The
        /// call was right either way, and the ask counts as nothing rather than as the coverage that
        /// says the two sides met. The ask that saw the rule broken reports it instead.
        fn said(&self) -> Result<Asked> {
            match (self.found, self.left) {
                // A look that could not be answered is neither of the answers below: not the
                // implementation breaking, and not this run's coverage.
                (Some(LeaseState::Unknown), _) | (_, Some(LeaseState::Unknown)) => {
                    Ok(Asked::CouldNotAsk(
                        "the marker of a clone could not be asked about".to_string(),
                    ))
                }
                // Nothing to ask about: no clone had a marker here as this ask looked, and a marker
                // published after that look is not what this ask was about.
                (None, _) => Ok(Asked::Nothing),
                // The marker of the clone this round is being filled for, left alone: the ask this
                // race counts.
                (Some(LeaseState::Held), Some(LeaseState::Held)) => Ok(Asked::AboutTheHold),
                // A marker whose holder was there as this ask looked, and is not any more: taken away
                // from a clone that is still filling the directory.
                (Some(LeaseState::Held), _) => Err(anyhow::anyhow!(
                    "the marker of a running clone was taken away"
                )),
                // A marker nobody held: the leftover of a clone that was killed. The call takes it
                // down, or a clone starting in this directory takes it over and holds it - what the
                // call is for either way, and no evidence about the rule this race is about. A name
                // published by a running clone cannot be what this look found: it appears with its
                // lock on it ([`take_lock_file`]).
                (Some(LeaseState::Free), _) => Ok(Asked::Nothing),
            }
        }
    }

    /// What a command opening a clone's directory asks: is the marker of a clone that is still
    /// running read as one nobody holds, and taken away? The two reads are one observation
    /// ([`OpeningOfACloneDirectory`]), and what it is worth is [`OpeningOfACloneDirectory::said`].
    ///
    /// A function of the directory rather than a closure inside the race below, because the half of
    /// the coverage evidence the harness cannot see is this one: asked of a directory, and of a call
    /// that answers wrongly, it is a test of its own - one that fails when it stops telling "nothing
    /// to ask about" from "the marker of a running clone was taken away".
    fn a_command_opening_the_directory(dir: &Path) -> Result<Asked> {
        OpeningOfACloneDirectory::open(dir).said()
    }

    /// The question of a command opening the directory, asked of a directory instead of a race: the
    /// answers it has to tell apart, and the one it reports rather than counts. Counting the ask that
    /// had nothing to ask about - or letting the call take a marker it found held - makes this test
    /// fail, which is what keeps the race's coverage evidence from being a claim nothing checks.
    #[test]
    fn the_question_of_a_command_opening_a_clone_directory_says_what_it_asked_about() {
        let temp = TempDir::new().unwrap();
        let dir = temp.path().join(ARCHE_DIR);
        fs::create_dir_all(&dir).unwrap();
        let name = dir.join(CLONE_LEASE);

        // A directory no clone is filling: there is no marker, so there is nothing to ask about.
        assert_eq!(
            a_command_opening_the_directory(&dir).unwrap(),
            Asked::Nothing,
            "an ask about a directory with no marker was counted as an ask about a held one"
        );

        let lease = a_clone_lease_of(&dir);
        assert_eq!(
            a_command_opening_the_directory(&dir).unwrap(),
            Asked::AboutTheHold,
            "an ask that found the marker of a running clone was not counted as an ask about it"
        );
        assert!(
            name.is_file(),
            "the marker of a running clone was taken away"
        );
        lease.finish();

        // The marker of a clone that was killed: the call takes it down, which is the other half of
        // the rule and no evidence about the window this race is about.
        fs::write(&name, b"").unwrap();
        assert_eq!(
            a_command_opening_the_directory(&dir).unwrap(),
            Asked::Nothing,
            "a leftover marker the call was right to take down was counted as an ask about a held one"
        );
        assert!(!name.exists(), "a leftover marker was left behind");

        // And the answers no correct call gives, built by hand: a marker of a running clone that the
        // call took away, and a marker that cannot be asked about at all. A call that found a marker
        // with nobody holding it and left it held is not one of them - that is a clone starting in a
        // directory a killed clone left, taking the leftover over, and a name published by a running
        // clone never looks like that ([`take_lock_file`] puts the lock on it first).
        assert_eq!(
            OpeningOfACloneDirectory {
                found: Some(LeaseState::Free),
                left: Some(LeaseState::Held),
            }
            .said()
            .unwrap(),
            Asked::Nothing,
            "a clone taking over the leftover of a killed clone was reported as a rule seen broken"
        );
        let error = OpeningOfACloneDirectory {
            found: Some(LeaseState::Held),
            left: None,
        }
        .said()
        .expect_err("a marker of a running clone taken away was reported as coverage");
        assert!(
            format!("{error:#}").contains("running clone"),
            "the ask failed for another reason: {error:#}"
        );
        assert_eq!(
            OpeningOfACloneDirectory {
                found: Some(LeaseState::Unknown),
                left: Some(LeaseState::Held),
            }
            .said()
            .unwrap(),
            Asked::CouldNotAsk("the marker of a clone could not be asked about".to_string()),
            "a marker that could not be asked about was reported as a rule that was seen broken"
        );
    }

    /// A clone's `clone.lock` is published the same way, and the same window is what
    /// [`forget_clone_leftover`] - what every command that opens a directory does to a marker nobody
    /// holds - asks about: a marker that is there with nobody holding it is the marker of a clone
    /// that is gone, and the call takes it down. On the marker of a clone that is still filling the
    /// directory, that removes a live clone's marker, and a rerun then takes the branches, commits,
    /// index and worktree built since with it.
    ///
    /// The round is published once the marker is taken, not before it: a round is the window in
    /// which this thread holds the marker, and an ask is evidence about it only while it is in force,
    /// so a round published for a take that has not happened yet would stand for a hold the test does
    /// not have - and would have to be given back holding nothing whenever the take is refused, which
    /// the harness reads as a round no ask was about. The window between the marker's appearance and
    /// its lock is inside `CloneLease::take`, and no ask of this race can be about it (below), so
    /// there is nothing here for the round to be published early for.
    ///
    /// What an ask can see of that window is the look, not the removal: the two sides publish and
    /// collect under `tmp/leases.lock`, so a call that looks while the marker is being published
    /// waits for the take to finish and then finds the marker held. A marker found with nobody
    /// holding it is therefore not the name of a clone that is still filling the directory - a name
    /// appears with its lock on it - but the leftover of a clone that is gone, which the call takes
    /// down or a clone starting here takes over, and the ask counts that as nothing
    /// ([`OpeningOfACloneDirectory::said`]). What the look does report is the other direction: a
    /// marker that was held as the call looked and is gone after it, the marker of a running clone
    /// taken away - reported, not counted as the coverage this race is for.
    ///
    /// A marker an ask found held is the marker of this round: the only other holder here is the
    /// competitor itself, which takes a marker nobody holds inside the call it asks with and finishes
    /// it there ([`forget_clone_leftover`]), so the read that ask makes before the call and the one
    /// it makes after are on the two sides of its own hold. That is why the round is published only
    /// once the marker is this thread's and given back before the marker is finished: a take the
    /// competitor refuses is retried outside any round, so no round of this test ever stands for a
    /// hold it does not have.
    ///
    /// The competitor asks for as long as the markers are published, not for a budget of its own:
    /// one that runs out before this loop ends leaves the rest of the rounds to a sequential take,
    /// which is the shape this test replaced. The clone finishes inside `Round::end`
    /// ([`CloneLease::finish`]), so an ask counted in a round was one about a marker this thread
    /// still held, and no marker of a clone that looks killed is left for the rounds after it.
    #[test]
    fn a_clone_marker_being_published_is_never_taken_away() {
        let temp = TempDir::new().unwrap();
        let dir = temp.path().join(ARCHE_DIR);
        fs::create_dir_all(&dir).unwrap();
        let name = dir.join(CLONE_LEASE);
        let rounds = 400;
        let mut racers = Racers::new();
        racers.spawn(
            "a command opening the directory",
            a_command_opening_the_directory,
        );
        racers.start();
        // The overlap is what this test is for: the marker of every round is held until the
        // competitor has opened the directory in that round, so a run which scheduled the two sides
        // apart fails as "not covered" at the round it missed. The bound is that round's, not the
        // test's: an earlier round's ask cannot cut the wait on a later one short.
        let waited_for = Duration::from_secs(5);
        let mut taken = 0;
        while taken < rounds {
            // The marker this round is about, taken before the round is published: a round is the
            // window in which this thread holds the marker, so it is published only once a take has
            // answered with it - a round published for a take that has not happened yet would stand
            // for a hold the test does not have. The stretch before the marker exists is not what
            // this test is for: the window between its appearance and its lock is inside the take,
            // and the state-only reader of
            // `util::tests::a_name_being_published_is_never_read_as_a_name_nobody_holds` is the one
            // that can meet it, while an ask of this race that gets there first finds nothing to ask
            // about ([`Asked`]).
            let mut attempts = 0;
            let lease = loop {
                attempts += 1;
                assert!(
                    attempts <= 10_000,
                    "no clone of {attempts} got the marker past the competitor in round {taken}"
                );
                match CloneLease::take(&dir) {
                    Ok(Take::Taken(lease)) => break lease,
                    // A competitor holds the marker: the answer a clone racing one is given, and
                    // the one case this round retries.
                    Ok(Take::HeldByAnotherHolder) => continue,
                    // A marker that could not be asked about is no competitor - the take says so
                    // itself ([`Take`]) - and reporting it as one would send the reader of this
                    // failure at the scheduler instead of at the directory, after 10,000 takes that
                    // could never be answered.
                    Ok(Take::CouldNotAsk) => panic!(
                        "the clone marker at {} could not be asked about, so no take of round {taken} \
                     was refused by a competitor",
                        name.display()
                    ),
                    Err(error) => panic!("taking a free clone marker failed: {error:#}"),
                }
            };
            // The round this test is about, published once the marker is this thread's: every ask
            // counted for it is one about a marker the test holds.
            let held_by_round = racers.round(&dir);
            let covered = held_by_round.wait_for_a_covered_ask(waited_for);
            // Read while this round is still in force, so this is the state the asks of this round
            // saw.
            assert_a_held_name_is_never_read_as_gone(&name, "a clone's marker");
            // The marker is given back inside the end of the round: an ask counted there was one
            // about a marker this thread still held. A clone finishes by taking its marker down
            // ([`CloneLease::finish`]); one that is dropped leaves the marker of a clone that looks
            // killed, and that leftover - not this clone - would be what the asks of the next round
            // find in the directory.
            held_by_round.end(|| lease.finish());
            if !covered {
                break;
            }
            taken += 1;
        }
        racers.finish().report();
    }

    /// What a clone reading a directory as its killed predecessor's leftover observed: what the
    /// directory's claim said about its holder as this ask found it, and what [`clone_leftover`]
    /// answered.
    struct AskOfALeftover {
        /// The claim as this ask found it.
        claim: LeaseState,
        /// Whether the directory was handed over as a leftover. The takeover is dropped with this
        /// value, so an ask that took one gives the directory back before its round ends.
        handed_over: bool,
    }

    impl AskOfALeftover {
        /// Ask as a clone's rerun does: read the claim, then ask whether the directory is a
        /// leftover, in that order and in one call.
        fn ask(dir: &Path) -> Result<Self> {
            let claim = Lease::state(&dir.join(INITIALISATION_LEASE));
            Ok(Self {
                claim,
                handed_over: clone_leftover(dir)?.is_some(),
            })
        }

        /// What this observation is worth: whether it was an ask about the claim the test held, an
        /// ask about nothing, an ask that could not be made, or the rule this race is about seen
        /// broken.
        ///
        /// The rule is one direction: a directory whose claim has a holder is somebody's build, and
        /// an answer that hands it over as a leftover is a removal of what that build is writing.
        /// The other direction - nobody holding the claim, and the directory handed over - is the
        /// leftover the call is for; it is an ask about no round's hold, and counts as nothing. The
        /// ask that saw the rule broken reports it rather than counting itself as the coverage that
        /// says the two sides met.
        fn said(&self) -> Result<Asked> {
            match (self.claim, self.handed_over) {
                // The claim could not be asked about: neither a rule broken nor an ask about
                // anything, and the reader of the report is sent to the directory rather than here.
                (LeaseState::Unknown, _) => Ok(Asked::CouldNotAsk(
                    "the claim of an initialisation could not be asked about".to_string(),
                )),
                // A directory an initialisation is filling, handed to a clone as its leftover: the
                // removal the answer is for deletes the `.arche` that initialisation is building.
                (LeaseState::Held, true) => Err(anyhow::anyhow!(
                    "the directory of a live initialisation was handed to a clone as its leftover"
                )),
                // The claim held as this ask looked, and nothing handed over: the answer a clone is
                // given about a directory somebody is filling, and the one this race counts.
                (LeaseState::Held, false) => Ok(Asked::AboutTheHold),
                // Nothing to ask about: this round's claim was not taken yet, or no directory is
                // there to ask about - and a takeover of a directory nobody holds is what this
                // call is for, not evidence about a round.
                (_, _) => Ok(Asked::Nothing),
            }
        }
    }

    /// What a clone's rerun asks of the directory it is about to build in: is this the leftover of
    /// a killed clone, or somebody's build? The two reads are one observation
    /// ([`AskOfALeftover`]), and what it is worth is [`AskOfALeftover::said`].
    fn a_clone_reading_the_directory_as_its_leftover(dir: &Path) -> Result<Asked> {
        let observed = match AskOfALeftover::ask(dir) {
            Ok(observed) => observed,
            // The directory could not be looked at or written at all: not a rule seen broken.
            Err(error) => return Ok(Asked::CouldNotAsk(format!("{error:#}"))),
        };
        observed.said()
    }

    /// The question of a clone reading a directory as its leftover, asked of a directory instead of
    /// a race: the answers it has to tell apart, and the one it reports rather than counts.
    /// Counting the ask that had nothing to ask about - or swallowing the takeover of a directory an
    /// initialisation is filling - makes this test fail, which is what keeps the race's coverage
    /// evidence from being a claim nothing checks.
    #[test]
    fn the_question_of_a_clone_reading_a_leftover_says_what_it_asked_about() {
        let error = AskOfALeftover {
            claim: LeaseState::Held,
            handed_over: true,
        }
        .said()
        .expect_err("a directory an initialisation is filling was reported as coverage");
        assert!(
            format!("{error:#}").contains("handed to a clone as its leftover"),
            "the ask failed for another reason: {error:#}"
        );
        assert_eq!(
            AskOfALeftover {
                claim: LeaseState::Held,
                handed_over: false,
            }
            .said()
            .unwrap(),
            Asked::AboutTheHold,
            "an ask that was refused a directory somebody is filling was not counted as one about it"
        );
        assert_eq!(
            AskOfALeftover {
                claim: LeaseState::Free,
                handed_over: true,
            }
            .said()
            .unwrap(),
            Asked::Nothing,
            "a takeover of a directory nobody holds was counted as an ask about a held claim"
        );
        assert_eq!(
            AskOfALeftover {
                claim: LeaseState::Unknown,
                handed_over: false,
            }
            .said()
            .unwrap(),
            Asked::CouldNotAsk(
                "the claim of an initialisation could not be asked about".to_string()
            ),
            "a claim that could not be asked about was reported as a rule that was seen broken"
        );
    }

    /// A directory's claim is what says somebody is filling it, so it is what a clone's leftover has
    /// to be taken back with: the marker a killed clone leaves is free for as long as the build that
    /// took the directory over runs, and a [`clone_leftover`] that answered on the marker alone
    /// handed that directory to a removal - the build went on writing into an `.arche` that was
    /// being emptied, and the claim its owner held was deleted by the same removal.
    ///
    /// Each round claims a directory of its own: giving a claim back removes the directory, and a
    /// directory that comes back carries a new `tmp/leases.lock`, so a shared one would let the two
    /// sides publish on behalf of two different lock files.
    ///
    /// The two sides are serialised by that lock - both take the directory's claim under it - so the
    /// regression this race fails on is a takeover that reads the marker and never takes the claim.
    /// The evidence that they met is a competitor's call made while this thread said the claim was
    /// what its round held ([`Racers::round`]), and the round is given back by `Round::end`: a
    /// takeover one competitor reads is dropped with the observation that read it, so "the claim was
    /// held" and "the directory was handed over as a leftover" are two observations of one round
    /// ([`a_clone_reading_the_directory_as_its_leftover`]).
    ///
    /// A takeover takes the directory's use, then the names of the directory (the marker among
    /// them), and then the claim, all as one question ([`clone_leftover`]), so one competitor can be
    /// refused by another before either of them asks the claim. That answer is the one a held claim
    /// earns - nothing is handed over, and the claim was held as this ask read it - which is why the
    /// ask reads the claim beside the answer: the round's hold is what the reading is about, and the
    /// removal a broken rule would do is what the answer would show.
    #[test]
    fn a_directory_being_filled_is_never_read_as_a_leftover() {
        let temp = TempDir::new().unwrap();
        let rounds = 200;
        let contenders = 3;
        let mut racers = Racers::new();
        for _ in 0..contenders {
            racers.spawn(
                "a clone reading a directory as its leftover",
                a_clone_reading_the_directory_as_its_leftover,
            );
        }
        racers.start();
        // The overlap is what this test is for: every round's claim is held until a competitor has
        // asked about it, so a run which scheduled the two sides apart fails as "not covered" at the
        // round it missed instead of passing without ever having raced anything.
        let waited_for = Duration::from_secs(5);
        for round in 0..rounds {
            let root = temp.path().join(format!("round-{round}"));
            let dir = root.join(ARCHE_DIR);
            fs::create_dir_all(&dir).unwrap();
            // What a kill between a clone's claim and its build leaves: the marker, with nobody
            // holding it, in the directory this round's build fills.
            fs::write(dir.join(CLONE_LEASE), b"").unwrap();
            let name = dir.join(INITIALISATION_LEASE);
            // The claim this round is about, taken before the round is published: a round is the
            // window in which this thread holds the claim, and an ask about it is evidence only
            // while it is in force, so a round published for a claim that is not taken yet would
            // stand for a hold the test does not have - a competitor that took the claim first is
            // why the take is retried here rather than inside the round.
            let mut attempts = 0;
            let claim = loop {
                attempts += 1;
                assert!(
                    attempts <= 10_000,
                    "no claim got past the competitors in round {round}"
                );
                match Lease::take_said_apart(&name, &dir.join("tmp")) {
                    Ok(Take::Taken(claim)) => break claim,
                    // A competitor holds the claim: the answer a second take is given while it is
                    // held, and the one case this loop retries.
                    Ok(Take::HeldByAnotherHolder) => continue,
                    // A claim that could not be asked about is no competitor - the take says so
                    // itself ([`Take`]) - and reporting it as one would send the reader of this
                    // failure at the scheduler instead of at the directory.
                    Ok(Take::CouldNotAsk) => panic!(
                        "the claim at {} could not be asked about, so no take of round {round} was \
                     refused by a competitor",
                        name.display()
                    ),
                    Err(error) => panic!("taking a free claim failed: {error:#}"),
                }
            };
            // The round this test is about, published once the claim is this thread's: every ask
            // counted for it is one about a claim the test holds.
            let held_by_round = racers.round(&dir);
            let covered = held_by_round.wait_for_a_covered_ask(waited_for);
            // Read while this round is still in force, so this is the state the asks of this round
            // saw: a claim handed out again leaves the name of the claim this thread holds
            // elsewhere.
            assert_a_held_name_is_never_read_as_gone(&name, "a claim");
            // The claim is given back inside the end of the round: an ask counted there was one
            // about a claim this thread still had.
            held_by_round.end(|| drop(claim));
            if !covered {
                break;
            }
        }
        racers.finish().report();
    }
}
