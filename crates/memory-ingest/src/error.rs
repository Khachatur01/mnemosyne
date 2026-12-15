use memory_index::IndexError;
use memory_llm::LlmError;
use memory_okf::OkfError;
use memory_store::StoreError;

#[derive(Debug, thiserror::Error)]
pub enum IngestError {
    /// The source cannot be ingested as given (encoding, format, size, secrets).
    #[error("{0}")]
    InvalidSource(String),

    /// A proposal broke a rule (empty title, unknown path, a secret in the text).
    #[error("{0}")]
    InvalidProposal(String),

    #[error("ingestion is not configured: {0}")]
    NotConfigured(String),

    #[error("{0}")]
    Llm(#[from] LlmError),

    #[error("{0}")]
    Store(#[from] StoreError),

    #[error("{0}")]
    Index(#[from] IndexError),

    #[error("{0}")]
    Okf(#[from] OkfError),
}
