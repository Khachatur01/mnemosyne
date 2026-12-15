#[derive(Debug, thiserror::Error)]
pub enum IndexError {
    #[error("database error: {0}")]
    Database(#[from] turso::Error),
    #[error("store error while indexing: {0}")]
    Store(#[from] mnemosyne_store::StoreError),
    #[error("space id error in stored row: {0}")]
    InvalidSpaceId(#[from] mnemosyne_core::SpaceIdError),
    #[error("JSON serialization error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("corrupt vector blob of length {0} bytes")]
    CorruptVectorBlob(usize),
    #[error("embedding failed: {0}")]
    Embedding(String),
}
