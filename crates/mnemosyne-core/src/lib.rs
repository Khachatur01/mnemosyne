//! Domain types for the memory service. No I/O lives here.

mod changeset;
mod checked;
mod claim;
mod entry_types;
mod lifecycle;
mod trigger;

pub use changeset::{
    ChangeOp, ChangeSet, ChangeSetStatus, ClarificationAnswer, ClarificationKind,
    ClarificationOption, ClarificationQuestion, ClarificationResponse, EntityTarget,
    EntryAliasSnapshot, EntryEmbeddingSnapshot, EntryLinkSnapshot, EntrySnapshot,
    EntryTermSnapshot, FieldHistorySnapshot, LinkedRowTarget, RowSnapshot, RowTarget, UndoLog,
    UndoRecord,
};
pub use checked::{
    AttachmentRef, ChangeSetId, ChannelName, CheckedValueError, ColumnName, EmailAddress,
    EntityAlias, EntryId, EntrySlug, EntryTypeName, FieldName, FolderName, Fraction, HttpUrl, Line,
    ProviderName, RowId, TableSlug, TempRef, Text, TriggerId, encode_ulid_26,
    is_sqlite_reserved_keyword, normalize_alias, normalize_ulid_26,
};
pub use claim::{ClaimAttribution, UnknownClaimAttribution};
pub use entry_types::{
    EntryType, EntryTypeCatalog, EntryTypeDefinition, RESERVED_TYPE_NAMES, StoredEntryType,
    TrackedFieldSpec, seed_types,
};
pub use lifecycle::{LifecycleError, LifecycleStatus};
pub use trigger::{
    ContextKind, DeliveryMode, LinkedRowRef, ThresholdOp, TriggerConditionKind, TriggerState,
    TriggerStateFilter,
};
