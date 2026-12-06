//! Arche HTTP and stdio server.
//!
//! The server is a library so Foundry can host it in-process. The `arche`
//! binary exposes the same code as `arche serve`.
//!
//! - HTTP: every repository under `root` is reachable at `/<repo>/...` (`http`).
//! - Stdio: one repository, used by the SSH transport (`stdio`).
//!
//! A transport is an encoding, and only an encoding: a request becomes a push, a listing
//! request becomes a listing answer, and what a ref may move to, what a push publishes and
//! what a listing names are decided once, for both. That is the boundary this crate is laid
//! out by:
//!
//! - `options`: what a server is configured with ([`ServerOptions`]);
//! - `session`: the staging areas a client's uploads wait in;
//! - `routes`: what a request asks for, decided once for both transports - the routes, the
//!   answers, and the policy that tells a request's mistake from a busy server;
//! - `push`: one push, committed once - the branch rule and the refs it moves;
//! - `answers`: the ref listing, the record listing and one record, for either transport;
//! - `body`: the bodies a request may carry, and what the process holds of them;
//! - `http`: the connection loop, request parsing and the status line an answer becomes;
//! - `stdio`: the same answers over one pair of streams.
//!
//! [`serve`], [`serve_with_listener`] and [`serve_stdio`] are the whole public surface: the
//! modules are internals of one server, not a toolkit.

mod answers;
mod body;
mod http;
mod options;
mod push;
mod routes;
mod session;
mod stdio;

// Test fixtures shared by more than one module's tests live here; each module keeps its
// own tests next to the rule they pin.
#[cfg(test)]
mod tests;

pub use http::{serve, serve_with_listener};
pub use options::ServerOptions;
pub use stdio::{StdioIdentity, serve_stdio};

/// How one of the server's threads is started: [`spawn_thread`], or the failure of that
/// call.
///
/// The type is named (and the call is a parameter rather than a `thread::spawn` inside the
/// code that needs a thread) so the answer to "the process has no thread to spare" can be
/// driven by a test - see [`http::serve_with_listener`] and [`session::PushSessions`].
pub(crate) type SpawnThread = dyn FnMut(Box<dyn FnOnce() + Send>, &str) -> std::io::Result<()>;

/// Start `work` on a thread of its own, named `name`, or say why no thread could be made.
///
/// `thread::spawn` is `Builder::new().spawn(..).expect(..)`: it panics when the process
/// cannot start a thread (the `ulimit -u` or cgroup pid limit is reached, the kernel answers
/// `EAGAIN`), and a panic on either of the server's own threads - the accept loop and the
/// push-session reaper - would end the server and every repository under its root because one
/// thread was not available. A caller that gets the error back can refuse the one connection
/// or go on without the timer; see [`http::serve_with_listener`] and
/// [`session::PushSessions::with_idle`].
pub(crate) fn spawn_thread(work: Box<dyn FnOnce() + Send>, name: &str) -> std::io::Result<()> {
    std::thread::Builder::new()
        .name(name.to_owned())
        .spawn(work)
        .map(drop)
}
