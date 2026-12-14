//! Domain types for the memory service. No I/O lives here.

mod claim;
mod entry_kind;
mod lifecycle;
mod space;

pub use claim::{ClaimAttribution, UnknownClaimAttribution};
pub use entry_kind::EntryKind;
pub use lifecycle::{LifecycleError, LifecycleStatus};
pub use space::{SpaceId, SpaceIdError};
