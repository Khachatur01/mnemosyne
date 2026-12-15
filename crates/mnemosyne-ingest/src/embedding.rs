use std::sync::Arc;

use mnemosyne_index::{BoxFuture, IndexError, TextEmbedder};
use mnemosyne_llm::EmbeddingModel;

/// Lets the index embed documents and queries with the routed `embed` model.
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
                .map_err(|error| IndexError::Embedding(error.to_string()))?;
            vectors
                .pop()
                .ok_or_else(|| IndexError::Embedding("embedder returned no vector".to_owned()))
        })
    }
}
