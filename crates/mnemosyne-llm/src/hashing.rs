use std::sync::Arc;

use crate::adapter::{Adapter, AdapterDescriptor, Requirement};
use crate::config::{ProviderConfig, TaskRoute};
use crate::error::LlmError;
use crate::model::{EmbeddingModel, LlmFuture};

pub const DEFAULT_HASHING_DIMENSIONS: usize = 256;

static DESCRIPTOR: AdapterDescriptor = AdapterDescriptor {
    id: "hashing",
    label: "Offline hashing embedder",
    description: "Built in: turns words into vectors without any model or network. Basic semantic search and duplicate detection; nothing leaves the server.",
    serves_chat: false,
    serves_embeddings: true,
    base_url: Requirement::Unused,
    default_base_url: None,
    api_key: Requirement::Unused,
    networked: false,
    max_output_tokens: false,
    reasoning_effort: false,
    dimensions: true,
    options: &[],
};

/// The adapter for the built-in hashing embedder.
pub struct HashingAdapter;

impl Adapter for HashingAdapter {
    fn descriptor(&self) -> &'static AdapterDescriptor {
        &DESCRIPTOR
    }

    fn embedding_model(
        &self,
        _provider_name: &str,
        _provider: &ProviderConfig,
        route: &TaskRoute,
    ) -> Result<Arc<dyn EmbeddingModel>, LlmError> {
        Ok(Arc::new(HashingEmbedder::new(
            route.dimensions.unwrap_or(DEFAULT_HASHING_DIMENSIONS),
        )))
    }

    fn list_models<'a>(
        &'a self,
        _provider_name: &'a str,
        _provider: &'a ProviderConfig,
    ) -> LlmFuture<'a, Vec<String>> {
        Box::pin(async { Ok(vec![HASHING_MODEL.to_owned()]) })
    }
}
/// The one model name the hashing embedder answers to.
const HASHING_MODEL: &str = "hashing";

const FNV_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;

/// Feature-hashing embedder: words and adjacent word pairs are hashed into a
/// fixed number of signed buckets and the vector is L2-normalized.
///
/// It knows nothing about meaning (synonyms do not match), but it needs no
/// model or network, is deterministic, and catches reworded near-duplicates
/// well enough for small personal spaces and for tests.
pub struct HashingEmbedder {
    dimensions: usize,
}

impl HashingEmbedder {
    pub fn new(dimensions: usize) -> Self {
        Self {
            dimensions: dimensions.max(8),
        }
    }

    pub fn embed_text(&self, text: &str) -> Vec<f32> {
        let words: Vec<String> = text
            .split(|character: char| !character.is_alphanumeric())
            .filter(|word| !word.is_empty())
            .map(str::to_lowercase)
            .collect();
        let mut vector = vec![0.0f32; self.dimensions];
        for word in &words {
            self.add_feature(&mut vector, word, 1.0);
        }
        for pair in words.windows(2) {
            self.add_feature(&mut vector, &format!("{} {}", pair[0], pair[1]), 0.5);
        }
        let norm = vector
            .iter()
            .map(|component| component * component)
            .sum::<f32>()
            .sqrt();
        if norm > 0.0 {
            for component in &mut vector {
                *component /= norm;
            }
        }
        vector
    }

    fn add_feature(&self, vector: &mut [f32], feature: &str, weight: f32) {
        let hash = fnv1a(feature.as_bytes());
        let bucket = (hash % self.dimensions as u64) as usize;
        let sign = if hash >> 63 == 0 { 1.0 } else { -1.0 };
        vector[bucket] += sign * weight;
    }
}

impl EmbeddingModel for HashingEmbedder {
    fn describe(&self) -> String {
        format!("hashing/{}", self.dimensions)
    }

    fn embed_batch<'a>(&'a self, texts: &'a [String]) -> LlmFuture<'a, Vec<Vec<f32>>> {
        Box::pin(async move { Ok(texts.iter().map(|text| self.embed_text(text)).collect()) })
    }
}

fn fnv1a(bytes: &[u8]) -> u64 {
    let mut hash = FNV_OFFSET_BASIS;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    hash
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cosine(left: &[f32], right: &[f32]) -> f32 {
        left.iter().zip(right).map(|(a, b)| a * b).sum()
    }

    #[test]
    fn similar_texts_score_higher_than_unrelated_ones() {
        let embedder = HashingEmbedder::new(DEFAULT_HASHING_DIMENSIONS);
        let original = embedder.embed_text("Send the quarterly report to Sam by Friday");
        let reworded = embedder.embed_text("send quarterly report to Sam on Friday");
        let unrelated = embedder.embed_text("Espresso roast preferences for the office");
        assert!(cosine(&original, &reworded) > 0.6);
        assert!(cosine(&original, &unrelated) < 0.3);
    }

    #[test]
    fn non_latin_text_is_embedded() {
        let embedder = HashingEmbedder::new(64);
        let vector = embedder.embed_text("Հանդիպում Արամի հետ");
        assert!(vector.iter().any(|component| *component != 0.0));
        assert_eq!(embedder.embed_text("Հանդիպում Արամի հետ"), vector);
    }
}
