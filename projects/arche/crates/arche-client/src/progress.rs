//! The progress one transfer reports while it runs.

use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// Emit a heartbeat line while a long transfer runs.
///
/// `agentd` treats five minutes without stdout/stderr as an idle timeout, and a transfer or
/// a `repack_quiet` can be silent for longer than that. The rule is therefore about the shape
/// of the command, not about two of them: every public entry point that runs a transfer or a
/// repack reports one (`fetch`, `pull`, `pull_discard`, `pull_onto`, `push`, `clone`),
/// because the entry a caller reaches is picked by its task, not by how quiet it happens to
/// be. `arche clone` is the worst case - it carries the whole repository and is what Foundry
/// runs for every new workspace.
pub(crate) struct Progress {
    /// The phase name the heartbeat prints; `set_phase` replaces it as the transfer moves on.
    current: Arc<Mutex<String>>,
    stop: Option<mpsc::Sender<()>>,
    handle: Option<JoinHandle<()>>,
}

impl Progress {
    pub(crate) fn new(phase: &str) -> Self {
        let label = phase.to_owned();
        let current = Arc::new(Mutex::new(label.clone()));
        let heartbeat = Arc::clone(&current);
        let (stop, stop_rx) = mpsc::channel();
        eprintln!("arche: {label} started");
        let handle = thread::spawn(move || {
            let started = Instant::now();
            loop {
                match stop_rx.recv_timeout(Duration::from_secs(30)) {
                    Ok(()) | Err(RecvTimeoutError::Disconnected) => break,
                    Err(RecvTimeoutError::Timeout) => {
                        let phase = heartbeat
                            .lock()
                            .map(|current| current.clone())
                            .unwrap_or_default();
                        eprintln!(
                            "arche: {phase} still running ({}s)",
                            started.elapsed().as_secs()
                        );
                    }
                }
            }
        });
        Self {
            current,
            stop: Some(stop),
            handle: Some(handle),
        }
    }

    pub(crate) fn set_phase(&self, phase: &str) {
        if let Ok(mut current) = self.current.lock() {
            *current = phase.to_owned();
        }
    }
}

impl Drop for Progress {
    fn drop(&mut self) {
        drop(self.stop.take());
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}
