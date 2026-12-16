//! Git-backed storage for the knowledge vault (one OKF directory in one repository)
//! plus the external content-addressed raw source archive.

mod entry_path;
mod error;
mod forget;
mod raw_archive;
mod repository;

pub use entry_path::EntryPath;
pub use error::StoreError;
pub use forget::ForgetReport;
pub use raw_archive::{RawArchive, RawContentId, RawMetadata, RawStoreOutcome};
pub use repository::{BatchOperation, Committer, Vault};
