use std::io;

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("`{0}` is not a valid entry path: {1}")]
    InvalidPath(String, &'static str),
    #[error("`{0}` is not a valid raw content id")]
    InvalidRawContentId(String),
    #[error("no entry at `{0}`")]
    NotFound(String),
    #[error("no raw archive item `{0}`")]
    RawNotFound(String),
    #[error("an entry already exists at `{0}`")]
    AlreadyExists(String),
    #[error("I/O error: {0}")]
    Io(#[from] io::Error),
    #[error("git error: {0}")]
    Git(#[from] git2::Error),
    #[error("JSON serialization error: {0}")]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Okf(#[from] mnemosyne_okf::OkfError),
}
