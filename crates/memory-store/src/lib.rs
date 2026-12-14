//! Git-backed storage for one knowledge space: a directory of OKF files in
//! its own repository, written only through this crate.

mod entry_path;
mod error;
mod repository;

pub use entry_path::EntryPath;
pub use error::StoreError;
pub use repository::{Committer, SpaceRepository};
