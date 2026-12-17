//! Domain types for the memory service. No I/O lives here.

mod checked;
mod claim;
mod entry_types;
mod lifecycle;

pub use checked::{
    ChannelName, CheckedValueError, EmailAddress, EntryTypeName, FolderName, Fraction, HttpUrl,
    Line, ProviderName, Text,
};
pub use claim::{ClaimAttribution, UnknownClaimAttribution};
pub use entry_types::{
    EntryType, EntryTypeCatalog, RESERVED_TYPE_NAMES, StoredEntryType, seed_types,
};
pub use lifecycle::{LifecycleError, LifecycleStatus};
