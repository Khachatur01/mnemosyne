//! Domain types for the memory service. No I/O lives here.

mod checked;
mod claim;
mod entry_kind;
mod entry_types;
mod lifecycle;
mod space;

pub use checked::{
    ChannelName, CheckedValueError, EmailAddress, EntryTypeName, FolderName, Fraction, HttpUrl,
    Line, PrincipalId, ProviderName, Text, TokenId,
};
pub use claim::{ClaimAttribution, UnknownClaimAttribution};
pub use entry_kind::EntryKind;
pub use entry_types::{CustomEntryType, EntryTypeCatalog, EntryTypeDefinition, RESERVED_FOLDERS};
pub use lifecycle::{LifecycleError, LifecycleStatus};
pub use space::{SpaceId, SpaceIdError};
