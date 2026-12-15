//! Domain types for the memory service. No I/O lives here.

mod checked;
mod claim;
mod entry_types;
mod lifecycle;
mod link_target;
mod space;

pub use checked::{
    ChannelName, CheckedValueError, EmailAddress, EntryTypeName, FolderName, Fraction, HttpUrl,
    Line, PrincipalId, ProviderName, Text, TokenId,
};
pub use claim::{ClaimAttribution, UnknownClaimAttribution};
pub use entry_types::{EntryType, EntryTypeCatalog, RESERVED_FOLDERS, seed_types};
pub use lifecycle::{LifecycleError, LifecycleStatus};
pub use link_target::{LinkTarget, resolve_link_target};
pub use space::{SpaceId, SpaceIdError};
