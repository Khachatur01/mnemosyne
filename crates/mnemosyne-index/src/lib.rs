//! Rebuildable Turso-backed search, vector, and link-graph index over OKF
//! space repositories, isolated behind the [`IndexStorage`] trait.

mod error;
mod model;
mod ranking;
mod tokenizer;
mod turso_backend;

pub use error::IndexError;
pub use model::{
    BoxFuture, GraphEntry, GraphLink, IncomingLink, IndexStorage, LinkNeighborhood, SearchHit,
    SearchQuery, SpaceGraph, SpaceWatermark, TextEmbedder,
};
pub use ranking::ScoreBreakdown;
pub use tokenizer::{normalize_link_target, tokenize};
pub use turso_backend::TursoIndex;
