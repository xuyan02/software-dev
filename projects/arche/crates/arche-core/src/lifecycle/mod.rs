//! The lifecycle of a repository directory: claim it, build it, or open it.
//!
//! `.arche` is published whole or not at all: `arche init` and `arche clone` are
//! commands a caller is told to run again, and a rerun only works in a directory
//! that holds no repository. The directory is therefore claimed by the one atomic
//! `create_dir` that makes it, and filled inside that claim; a failure takes the
//! directory back, and a process killed between the two leaves a claim nobody owns
//! that the next initialisation fills.
//!
//! The evidence for "nobody owns it" is the claim's lease - an operating-system
//! lock the kernel releases however the process ends - and the evidence for
//! "it is finished" is what the build publishes last: the bootstrap commit and
//! both snapshot tables. [`crate::lifecycle::claim::Occupancy`] is that judgement, and it is
//! here, together with the claim it is made for, so the two can be read as one rule: a
//! directory is a repository, a claim that never finished, or damage to a repository - and
//! only the middle one may be filled again.

//!
//! The three parts of that lifecycle are three modules, because they change for three
//! reasons and are read by three different edits:
//!
//! - [`claim`]: what an `.arche` that is already there is
//!   ([`crate::lifecycle::claim::Occupancy`]), and the initialisation that claims it and
//!   fills it;
//! - [`removal`]: how a removal takes a directory back - the name it moves the tree to, the
//!   marker it leaves, and the sweep that collects what a killed removal left - which is one
//!   rule, and the only place a `.arche` is destroyed;
//! - [`clone`]: the lease a clone holds for the whole of itself, and the leftover a killed
//!   clone leaves, which a rerun takes back.
//!
//! The use of a directory - the lock that says a command is working in a repository
//! ([`crate::util::UseOfADirectory`]) - is the general facility those three are built on, so
//! it lives with the other locks (`crate::util`) and not with the rules that use it.

pub(crate) mod claim;
pub(crate) mod clone;
pub(crate) mod removal;

pub use claim::is_unfinished_initialisation;
pub(crate) use claim::{ClaimOfADirectory, Initialisation, is_claim};
pub use clone::CloneLease;
pub(crate) use clone::{clone_leftover, forget_clone_leftover};
pub(crate) use removal::sweep_taken_back;
pub use removal::take_back_a_build_nobody_is_using;
