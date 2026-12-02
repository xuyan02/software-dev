//! The progress one transfer reports while it runs.

use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// Emit a heartbeat line while a long fetch/pull is running.
///
/// `agentd` treats five minutes without stdout/stderr as an idle timeout.
/// Fetch and repack can be silent for longer than that.
pub(crate) struct Progress {
    phase: Arc<Mutex<String>>,
    stop: Option<mpsc::Sender<()>>,
    handle: Option<JoinHandle<()>>,
}

impl Progress {
    pub(crate) fn new(phase: &str) -> Self {
        let label = phase.to_owned();
        let phase = Arc::new(Mutex::new(label.clone()));
        let shared = Arc::clone(&phase);
        let (stop, stop_rx) = mpsc::channel();
        eprintln!("arche: {label} started");
        let handle = thread::spawn(move || {
            let started = Instant::now();
            loop {
                match stop_rx.recv_timeout(Duration::from_secs(30)) {
                    Ok(()) | Err(RecvTimeoutError::Disconnected) => break,
                    Err(RecvTimeoutError::Timeout) => {
                        let phase = shared.lock().map(|phase| phase.clone()).unwrap_or_default();
                        eprintln!(
                            "arche: {phase} still running ({}s)",
                            started.elapsed().as_secs()
                        );
                    }
                }
            }
        });
        Self {
            phase,
            stop: Some(stop),
            handle: Some(handle),
        }
    }

    pub(crate) fn set_phase(&self, phase: &str) {
        if let Ok(mut current) = self.phase.lock() {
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
