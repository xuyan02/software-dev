//! The competitors of a race in this crate's tests: threads that ask a question for as long as
//! the test's own work lasts, and are stopped and joined when it ends - whether it returns or
//! unwinds.
//!
//! A race's competitors are not the test's logic, they are the shape every race in this crate
//! has, so they live here rather than in each test's module: a test that spawns its own threads
//! has to get the ending right on its own, and the panic path - the one a regression is - is
//! the path that is easy to get wrong.

use std::any::Any;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};

use anyhow::Result;

/// The competing threads of one test, stopped and joined when the test's own work ends -
/// whether it returns or unwinds.
///
/// A competitor that is only stopped on the success path goes on taking leases and rebuilding
/// `tmp/` under a directory the test has already thrown away, for the rest of the test binary's
/// run: the panic path is the main path of a test like these - it is what a regression looks
/// like - and the rest of the crate's tests run next to it. A competitor whose own call fails is
/// reported instead of dropped for the same reason: one that stopped asking would let the test
/// pass without a competitor at all.
pub(crate) struct Racers {
    stop: Arc<AtomicBool>,
    /// One entry per competitor that could not go on.
    failures: Arc<Mutex<Vec<String>>>,
    competitors: Vec<(&'static str, JoinHandle<()>)>,
}

impl Racers {
    pub(crate) fn new() -> Self {
        Self {
            stop: Arc::new(AtomicBool::new(false)),
            failures: Arc::new(Mutex::new(Vec::new())),
            competitors: Vec::new(),
        }
    }

    /// Ask `question` in a competing thread until the test's own work ends.
    ///
    /// `start` runs once, before the first ask: it is where the competitors meet each other and
    /// the test at the barrier.
    ///
    /// A `question` that fails ends its competitor and is reported by [`Racers::finish`]: a
    /// competitor that cannot ask any more is not one the test can still rely on.
    pub(crate) fn spawn(
        &mut self,
        what: &'static str,
        start: impl FnOnce() + Send + 'static,
        question: impl Fn() -> Result<()> + Send + 'static,
    ) {
        let stop = Arc::clone(&self.stop);
        let failures = Arc::clone(&self.failures);
        let competitor = thread::spawn(move || {
            start();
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

    /// Stop the competitors and report what they could not do.
    pub(crate) fn finish(mut self) -> Vec<String> {
        self.stop.store(true, Ordering::Relaxed);
        self.join();
        self.failures
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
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
        self.stop.store(true, Ordering::Relaxed);
        self.join();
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
