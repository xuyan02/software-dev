//! The facilities the rest of the crate is built on, one module per thing that changes for its
//! own reason.
//!
//! They are separate units because their callers and their reasons to change differ: a name
//! ([`path`]) changes when the record layout does, publishing ([`publish`]) when the fsync or
//! rename trade-off does, a lock ([`lock`]) never changes at all, and the lease protocol
//! ([`lease`]) changes when a claim, a clone marker or a staging area has to say something new
//! about who holds it. The rules of that protocol are read by
//! [`crate::lifecycle`] (claims and markers), [`crate::records`] (`Pass::begin`) and
//! [`crate::maintenance`] (staging areas), which is why it is a unit of its own rather than a
//! corner of a general "util".
//!
//! The items are re-exported here so that a caller keeps saying `crate::util::<name>`: what
//! moved is where a rule is read and changed, not the path a caller reaches it by.

mod lease;
mod lock;
mod path;
mod publish;

#[cfg(test)]
pub(crate) use lease::assert_a_held_name_is_never_read_as_gone;
pub use lease::{Lease, LeaseState};
pub(crate) use lease::{Take, UseOfADirectory, lock_lease_names, take_lock_file};
pub use lock::{FileLock, lock_file, lock_file_shared, try_lock_file};
pub use path::{fanout_path, list_files, lock_path, unique_session_id, unique_tmp_path};
/// Read outside this module by the tests that check a killed writer's file is swept.
#[cfg(test)]
pub(crate) use publish::TEMPORARY_PREFIX;
pub use publish::{Temporary, sweep_temporary, write_atomic, write_atomic_with, write_temporary};
