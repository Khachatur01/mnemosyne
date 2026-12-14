//! Domain types for the memory service. No I/O lives here.

mod lifecycle;

pub use lifecycle::{LifecycleError, LifecycleStatus};
