//! Arche's remote client: `clone`, `fetch`, `pull` and `push` over the transports.
//!
//! A transfer is one process talking to one other repository, and what it does is the same
//! whatever carries it: read a listing, carry the records it names, publish them, point the
//! refs. Only two steps in that sequence talk to the other end - one page of a listing and
//! one record - so those are what a transport provides and everything above them is one
//! implementation (`fetch::fetch_over`). The write direction is the mirror of it: what
//! this repository has that the remote does not, staged and then published by one push
//! ([`push`]).
//!
//! That is the boundary this crate is laid out by:
//!
//! - `transport`: what a transport is (`transport::Transport`, and what both answer with:
//!   paging, listing names, the bounds on one answer) and its two encodings
//!   (`transport::http`, `transport::ssh`);
//! - `fetch`: the read direction - the listing walk, what to carry, the staging area, and
//!   the refs a transfer points;
//! - `push`: the write direction - the bundle, the records staged one at a time, the refs
//!   asked for, and what the remote answered;
//! - `pull`: the answers a pull gives on top of a fetch;
//! - `clone`: a new repository claimed, filled, and given up whole if anything fails;
//! - `local`: what a transfer does to a local repository (copy trees, repack), and the one
//!   owner of a same-host transfer (`local::LocalCopy`) - `clone`, `fetch` and `push` whose
//!   remote is a path on this machine share its lock order and its copy instead of writing
//!   one each;
//! - `progress`: what a transfer reports while it runs.
//!
//! The public surface is small on purpose: [`clone_from`], [`fetch`], [`pull`],
//! [`pull_discard`], [`pull_onto`], [`push`] and [`PullOutcome`]. The modules are internals
//! of one client.

mod clone;
mod fetch;
mod local;
mod progress;
mod pull;
mod push;
mod transport;

#[cfg(test)]
mod tests;

pub use clone::clone_from;
pub use fetch::fetch;
pub use pull::{PullOutcome, pull, pull_discard, pull_onto};
pub use push::push;
