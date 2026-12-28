use mnemosyne_core::CheckedValueError;
use mnemosyne_llm::LlmError;
use mnemosyne_okf::OkfError;
use mnemosyne_store::StoreError;
use mnemosyne_tables::TableError;

#[derive(Debug, thiserror::Error)]
pub enum CaptureError {
    /// The source cannot be captured as given (encoding, format, size, secrets).
    #[error("{0}")]
    InvalidSource(String),

    /// A candidate operation broke a rule (empty title, unverified quote, unknown field).
    #[error("{0}")]
    InvalidProposal(String),

    #[error("capture is not configured: {0}")]
    NotConfigured(String),

    /// The capture job store failed.
    #[error("capture job store: {0}")]
    Queue(String),

    #[error("{0}")]
    Llm(#[from] LlmError),

    #[error("{0}")]
    Store(#[from] StoreError),

    #[error("{0}")]
    Okf(#[from] OkfError),
}

impl From<CheckedValueError> for CaptureError {
    fn from(error: CheckedValueError) -> Self {
        Self::InvalidProposal(error.to_string())
    }
}

impl From<TableError> for CaptureError {
    fn from(error: TableError) -> Self {
        Self::InvalidProposal(error.to_string())
    }
}
