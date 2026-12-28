use std::sync::Arc;

use mnemosyne_llm::EmbeddingModel;
use mnemosyne_store::{BoxFuture, StoreError, TextEmbedder};

/// Lets the store embed documents and queries with the routed `embed` model.
pub struct IndexEmbedder {
    model: Arc<dyn EmbeddingModel>,
}

impl IndexEmbedder {
    pub fn new(model: Arc<dyn EmbeddingModel>) -> Self {
        Self { model }
    }
}

impl TextEmbedder for IndexEmbedder {
    fn embed<'a>(&'a self, text: &'a str) -> BoxFuture<'a, Vec<f32>> {
        Box::pin(async move {
            let mut vectors = self
                .model
                .embed_batch(&[text.to_owned()])
                .await
                .map_err(|error| StoreError::Embedding(error.to_string()))?;
            vectors
                .pop()
                .ok_or_else(|| StoreError::Embedding("embedder returned no vector".to_owned()))
        })
    }
}
