//! The in-memory Task store: rows, projections, dispatcher and partition runner.
//!
//! The store holds the aggregate, its projections and the event log under one lock, which gives
//! the same serialization guarantee the Postgres adapter gets from the consumer cursor row.
//!
//! The unit is split by what each part answers, so a change to one of them is not read through
//! the others:
//!
//! - `store` - the rows and their indexes, and how one partition's results are written back;
//! - `repository` - the `TaskRepository` projections (`list`, `comments`, `operations`, ...);
//! - `dispatch` - which aggregates a tick wakes and which partitions it advances;
//! - `partition` - running one partition: the command, the pending triggers, the write-back;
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
