//! Reading and writing Open Knowledge Format (OKF) documents: Markdown files
//! with a YAML frontmatter block.
//!
//! Reading is permissive, as the format asks: unknown keys are kept and
//! written back unchanged, so a document edited elsewhere (Obsidian, a text
//! editor) survives a round trip through the service.

mod document;
mod error;
mod links;

pub use document::{Document, Frontmatter};
pub use error::OkfError;
pub use links::{extract_links, rewrite_links};
