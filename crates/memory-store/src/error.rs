use std::io;

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("`{0}` is not a valid entry path: {1}")]
    InvalidPath(String, &'static str),
    #[error("no entry at `{0}`")]
    NotFound(String),
    #[error("an entry already exists at `{0}`")]
    AlreadyExists(String),
    #[error("I/O error: {0}")]
    Io(#[from] io::Error),
    #[error("git error: {0}")]
    Git(#[from] git2::Error),
    #[error(transparent)]
    Okf(#[from] memory_okf::OkfError),
}
