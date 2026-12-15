use chrono::NaiveDate;

use crate::error::IndexError;

const BM25_K1: f64 = 1.2;
const BM25_B: f64 = 0.75;
const LEXICAL_SATURATION_PIVOT: f64 = 4.0;
const HYBRID_LEXICAL_WEIGHT: f64 = 0.55;
const HYBRID_VECTOR_WEIGHT: f64 = 0.45;

/// Detailed components explaining how a search hit's final score was computed.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScoreBreakdown {
    pub raw_bm25: f64,
    pub normalized_lexical: f64,
    pub vector_similarity: Option<f64>,
    pub lifecycle_multiplier: f64,
    pub freshness_multiplier: f64,
    pub final_score: f64,
}

/// Okapi BM25 score contribution for a single query term against one document.
pub fn bm25_term_score(
    weighted_frequency: f64,
    doc_token_count: usize,
    average_doc_tokens: f64,
    total_docs: usize,
    matching_docs: usize,
) -> f64 {
    if weighted_frequency <= 0.0 || total_docs == 0 || matching_docs == 0 {
        return 0.0;
    }
    let total = total_docs as f64;
    let doc_freq = (matching_docs as f64).min(total);
    let idf = (1.0 + (total - doc_freq + 0.5) / (doc_freq + 0.5)).ln();

    let avg_len = average_doc_tokens.max(1.0);
    let length_norm = 1.0 - BM25_B + BM25_B * (doc_token_count.max(1) as f64 / avg_len);
    let tf_component =
        (weighted_frequency * (BM25_K1 + 1.0)) / (weighted_frequency + BM25_K1 * length_norm);

    idf * tf_component
}

/// Positive cosine similarity in `[0.0, 1.0]`, or `None` when dimensions differ
/// or either vector has zero magnitude.
pub fn cosine_similarity(left: &[f32], right: &[f32]) -> Option<f64> {
    if left.len() != right.len() || left.is_empty() {
        return None;
    }
    let mut dot_product = 0.0_f64;
    let mut left_norm_sq = 0.0_f64;
    let mut right_norm_sq = 0.0_f64;

    for (&left_val, &right_val) in left.iter().zip(right.iter()) {
        let left_f64 = f64::from(left_val);
        let right_f64 = f64::from(right_val);
        dot_product += left_f64 * right_f64;
        left_norm_sq += left_f64 * left_f64;
        right_norm_sq += right_f64 * right_f64;
    }

    let denominator = (left_norm_sq * right_norm_sq).sqrt();
    if denominator <= f64::EPSILON {
        return None;
    }
    Some((dot_product / denominator).clamp(0.0, 1.0))
}

pub fn encode_vector_le(vector: &[f32]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(std::mem::size_of_val(vector));
    for &component in vector {
        bytes.extend_from_slice(&component.to_le_bytes());
    }
    bytes
}

pub fn decode_vector_le(bytes: &[u8]) -> Result<Vec<f32>, IndexError> {
    let (chunks, remainder) = bytes.as_chunks::<4>();
    if !remainder.is_empty() {
        return Err(IndexError::CorruptVectorBlob(bytes.len()));
    }
    Ok(chunks.iter().copied().map(f32::from_le_bytes).collect())
}

pub fn lifecycle_multiplier(status: &str) -> f64 {
    match status {
        "active" | "stable" => 1.00,
        "contested" => 0.80,
        "stale" => 0.60,
        "inbox" => 0.50,
        "archived" => 0.25,
        _ => 0.85,
    }
}

pub fn freshness_multiplier(stale_after: Option<NaiveDate>, as_of_date: NaiveDate) -> f64 {
    let Some(deadline) = stale_after else {
        return 1.0;
    };
    if as_of_date <= deadline {
        return 1.0;
    }
    let days_overdue = (as_of_date - deadline).num_days().max(1) as f64;
    (0.75 / (1.0 + days_overdue / 365.0)).max(0.55)
}

pub fn combine_hybrid_score(
    raw_bm25: f64,
    has_lexical_terms: bool,
    vector_similarity: Option<f64>,
    has_query_vector: bool,
    status: &str,
    stale_after: Option<NaiveDate>,
    as_of_date: NaiveDate,
) -> ScoreBreakdown {
    let normalized_lexical = if raw_bm25 > 0.0 {
        raw_bm25 / (raw_bm25 + LEXICAL_SATURATION_PIVOT)
    } else {
        0.0
    };

    let base_relevance = match (has_lexical_terms, has_query_vector) {
        (true, true) => {
            HYBRID_LEXICAL_WEIGHT * normalized_lexical
                + HYBRID_VECTOR_WEIGHT * vector_similarity.unwrap_or(0.0)
        }
        (true, false) => normalized_lexical,
        (false, true) => vector_similarity.unwrap_or(0.0),
        (false, false) => 1.0,
    };

    let status_weight = lifecycle_multiplier(status);
    let freshness_weight = freshness_multiplier(stale_after, as_of_date);
    let final_score = base_relevance * status_weight * freshness_weight;

    ScoreBreakdown {
        raw_bm25,
        normalized_lexical,
        vector_similarity,
        lifecycle_multiplier: status_weight,
        freshness_multiplier: freshness_weight,
        final_score,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vector_encoding_round_trips() {
        let original = vec![0.25_f32, -0.5, 1.0, 0.0];
        let encoded = encode_vector_le(&original);
        assert_eq!(decode_vector_le(&encoded).unwrap(), original);
        assert!(decode_vector_le(&[1, 2, 3]).is_err());
    }

    #[test]
    fn contested_and_overdue_entries_rank_lower_than_fresh_active_ones() {
        let today = NaiveDate::from_ymd_opt(2026, 12, 15).unwrap();
        let past = NaiveDate::from_ymd_opt(2026, 11, 1).unwrap();
        let future = NaiveDate::from_ymd_opt(2027, 3, 1).unwrap();

        let fresh_active =
            combine_hybrid_score(4.0, true, None, false, "active", Some(future), today);
        let contested =
            combine_hybrid_score(4.0, true, None, false, "contested", Some(future), today);
        let overdue = combine_hybrid_score(4.0, true, None, false, "active", Some(past), today);

        assert!(fresh_active.final_score > contested.final_score);
        assert!(fresh_active.final_score > overdue.final_score);
    }
}
