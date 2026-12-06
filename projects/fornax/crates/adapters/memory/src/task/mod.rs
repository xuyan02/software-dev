//! The in-memory Task store: rows, projections, dispatcher and partition runner.
//!
//! The unit is split by what each part answers, so a change to one of them is not read through
//! the others (the lock and serialization guarantee they share is described once, in `store`):
//!
//! - `dispatch` - which aggregates a tick wakes and which partitions it advances;
//! - `partition` - running one partition: the command, the pending triggers, the write-back;
//! - `repository` - the `TaskRepository` projections (`list`, `comments`, `operations`, ...);
//! - `store` - the rows and their indexes, the lock, and how a partition's results are written
//!   back;
//! - `tests` - the unit tests of the store, the projections and the partition runner;
//! - `write` - the locks and the row re-checks every write that points at a task takes.

mod dispatch;
mod partition;
mod repository;
mod store;
#[cfg(test)]
mod tests;
mod write;

pub use dispatch::InMemoryTaskDispatcher;
pub(crate) use store::MemoryTasks;
