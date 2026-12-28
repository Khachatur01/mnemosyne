use mnemosyne_core::CheckedValueError;
use mnemosyne_llm::LlmError;
use mnemosyne_okf::OkfError;
use mnemosyne_store::StoreError;
use mnemosyne_tables::TableError;

#[derive(Debug, thiserror::Error)]
pub enum IngestError {
    /// The source cannot be ingested as given (encoding, format, size, secrets).
    #[error("{0}")]
    InvalidSource(String),

    /// A proposal broke a rule (empty title, unknown field, a secret in the text).
    #[error("{0}")]
    InvalidProposal(String),

    #[error("ingestion is not configured: {0}")]
    NotConfigured(String),

    /// The ingest queue's store failed.
    #[error("ingest queue: {0}")]
    Queue(String),

    #[error("{0}")]
    Llm(#[from] LlmError),

    #[error("{0}")]
    Store(#[from] StoreError),

    #[error("{0}")]
    Okf(#[from] OkfError),
}

impl From<CheckedValueError> for IngestError {
    fn from(error: CheckedValueError) -> Self {
        Self::InvalidProposal(error.to_string())
    }
}

impl From<TableError> for IngestError {
    fn from(error: TableError) -> Self {
        Self::InvalidProposal(error.to_string())
    }
}
