use std::io;

use mnemosyne_core::{CheckedValueError, LifecycleError};
use mnemosyne_tables::TableError;

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("turso error: {0}")]
    Turso(#[from] turso::Error),

    #[error("I/O error: {0}")]
    Io(#[from] io::Error),

    #[error("JSON serialization error: {0}")]
    Json(#[from] serde_json::Error),

    #[error(transparent)]
    Okf(#[from] mnemosyne_okf::OkfError),

    #[error(transparent)]
    Core(#[from] CheckedValueError),

    #[error(transparent)]
    Lifecycle(#[from] LifecycleError),

    #[error(transparent)]
    Table(#[from] TableError),

    #[error(transparent)]
    Notify(#[from] mnemosyne_notify::NotifyError),

    #[error("not found: {0}")]
    NotFound(String),

    #[error("already exists: {0}")]
    AlreadyExists(String),

    #[error("conflict: {0}")]
    Conflict(String),

    #[error("invalid input: {0}")]
    InvalidInput(String),

    #[error("`{0}` is not a valid raw content id")]
    InvalidRawContentId(String),

    #[error("no raw archive item `{0}`")]
    RawNotFound(String),

    #[error("corrupt vector blob byte length: {0}")]
    CorruptVectorBlob(usize),

    #[error("embedding error: {0}")]
    Embedding(String),

    #[error("random generator error: {0}")]
    Random(String),
}
