//! Domain types for the memory service. No I/O lives here.

mod checked;
mod claim;
mod entry_types;
mod lifecycle;

pub use checked::{
    AttachmentRef, ChannelName, CheckedValueError, EmailAddress, EntityAlias, EntryId, EntrySlug,
    EntryTypeName, FieldName, FolderName, Fraction, HttpUrl, Line, ProviderName, Text,
    encode_ulid_26, normalize_alias, normalize_ulid_26,
};
pub use claim::{ClaimAttribution, UnknownClaimAttribution};
pub use entry_types::{
    EntryType, EntryTypeCatalog, EntryTypeDefinition, RESERVED_TYPE_NAMES, StoredEntryType,
    TrackedFieldSpec, seed_types,
};
pub use lifecycle::{LifecycleError, LifecycleStatus};
