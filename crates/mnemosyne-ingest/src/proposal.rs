use std::collections::BTreeMap;

use chrono::NaiveDate;
use mnemosyne_core::{ClaimAttribution, LifecycleStatus};
use mnemosyne_llm::prompts::{ExtractedItem, OfferedEntry};
use mnemosyne_okf::{Document, Frontmatter};
use serde_yaml_ng::Value as YamlValue;
use sha2::{Digest, Sha256};

use crate::error::IngestError;
use crate::inbox::keys;
use crate::normalize::normalize_for_matching;
use crate::secrets::find_secret;

const MAX_TITLE_CHARS: usize = 200;
const MAX_BODY_CHARS: usize = 20_000;
const MAX_EXTRACTED_BODY_CHARS: usize = 4_000;
const MAX_QUOTES: usize = 5;
const MAX_QUOTE_CHARS: usize = 1_000;

/// A candidate entry on its way into a space's inbox, from an agent's
/// `remember` call or from extraction.
#[derive(Debug, Clone, PartialEq)]
pub struct Proposal {
    pub entry_type: String,
    pub title: String,
    pub body: String,
    pub attribution: ClaimAttribution,
    pub sources: Vec<String>,
    /// Verbatim supporting passages from the source.
    pub quotes: Vec<String>,
    pub speaker: Option<String>,
    pub due: Option<NaiveDate>,
    pub stale_after: Option<NaiveDate>,
    pub confidence: Option<f64>,
    pub extracted_by: Option<String>,
    /// Where the entry should live once accepted; derived from type and title when absent.
    pub target_path: Option<String>,
    /// Further frontmatter; reserved typed keys are ignored.
    pub extra: BTreeMap<String, YamlValue>,
}

impl Proposal {
    pub fn new(
        entry_type: impl Into<String>,
        title: impl Into<String>,
        body: impl Into<String>,
        attribution: ClaimAttribution,
    ) -> Self {
        Self {
            entry_type: entry_type.into(),
            title: title.into(),
            body: body.into(),
            attribution,
            sources: Vec::new(),
            quotes: Vec::new(),
            speaker: None,
            due: None,
            stale_after: None,
            confidence: None,
            extracted_by: None,
            target_path: None,
            extra: BTreeMap::new(),
        }
    }

    /// Trims fields and enforces the rules every proposal must meet.
    pub fn normalize_and_check(&mut self) -> Result<(), IngestError> {
        let invalid = |reason: String| Err(IngestError::InvalidProposal(reason));
        self.entry_type = self.entry_type.trim().to_owned();
        self.title = self.title.trim().to_owned();
        if self.entry_type.is_empty() {
            return invalid("`entry_type` cannot be empty".to_owned());
        }
        if self.title.is_empty() {
            return invalid("`title` cannot be empty".to_owned());
        }
        if self.title.chars().count() > MAX_TITLE_CHARS {
            return invalid(format!("`title` exceeds {MAX_TITLE_CHARS} characters"));
        }
        if self.body.chars().count() > MAX_BODY_CHARS {
            return invalid(format!("`body` exceeds {MAX_BODY_CHARS} characters"));
        }
        if !self.body.is_empty() && !self.body.ends_with('\n') {
            self.body.push('\n');
        }
        self.sources = self
            .sources
            .iter()
            .map(|source| source.trim().to_owned())
            .filter(|source| !source.is_empty())
            .collect();
        let searchable = [&self.title, &self.body]
            .into_iter()
            .chain(&self.quotes)
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join("\n");
        if let Some(kind) = find_secret(&searchable) {
            return invalid(format!(
                "proposal contains what looks like a {kind}; remove it before saving"
            ));
        }
        Ok(())
    }

    pub fn content_hash(&self) -> String {
        content_hash(&self.entry_type, &self.title, &self.body)
    }

    /// The text embedded for semantic search; matches what the index embeds.
    pub fn embedding_input(&self) -> String {
        format!("{}\n\n{}", self.title, self.body)
    }

    /// The proposal as the conflict judge sees it.
    pub fn offered(&self) -> OfferedEntry<'_> {
        OfferedEntry {
            entry_type: &self.entry_type,
            title: &self.title,
            body: &self.body,
        }
    }

    /// Renders the proposal as an `inbox` OKF document.
    pub fn to_inbox_document(&self, author: &str, target_path: &str) -> Document {
        let mut extra: BTreeMap<String, YamlValue> = self
            .extra
            .iter()
            .filter(|(key, _)| !crate::inbox::RESERVED_KEYS.contains(&key.as_str()))
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect();
        let text = |value: &str| YamlValue::String(value.to_owned());
        extra.insert(
            keys::ATTRIBUTION.to_owned(),
            text(self.attribution.as_str()),
        );
        extra.insert(keys::TARGET_PATH.to_owned(), text(target_path));
        if let Some(due) = self.due {
            extra.insert(keys::DUE.to_owned(), text(&due.to_string()));
        }
        if !self.quotes.is_empty() {
            extra.insert(
                keys::QUOTES.to_owned(),
                YamlValue::Sequence(self.quotes.iter().map(|quote| text(quote)).collect()),
            );
        }
        if let Some(speaker) = &self.speaker {
            extra.insert(keys::SPEAKER.to_owned(), text(speaker));
        }
        if let Some(confidence) = self.confidence {
            extra.insert(
                keys::CONFIDENCE.to_owned(),
                YamlValue::Number(((confidence * 100.0).round() / 100.0).into()),
            );
        }
        if let Some(extracted_by) = &self.extracted_by {
            extra.insert(keys::EXTRACTED_BY.to_owned(), text(extracted_by));
        }

        let frontmatter = Frontmatter {
            entry_type: self.entry_type.clone(),
            title: Some(self.title.clone()),
            status: Some(LifecycleStatus::Inbox.as_str().to_owned()),
            stale_after: self.stale_after,
            sources: self.sources.clone(),
            author: Some(author.to_owned()),
            extra,
        };
        Document::new(frontmatter, self.body.clone())
    }
}

/// Hash of an entry's meaning-bearing text, insensitive to case, spacing and
/// typography, so a re-sent or re-extracted fact is recognised.
pub fn content_hash(entry_type: &str, title: &str, body: &str) -> String {
    let canonical = format!(
        "{}\n{}\n{}",
        normalize_for_matching(entry_type),
        normalize_for_matching(title),
        normalize_for_matching(body)
    );
    let digest = Sha256::digest(canonical.as_bytes());
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

pub fn document_content_hash(document: &Document) -> String {
    content_hash(
        &document.frontmatter.entry_type,
        document.frontmatter.title.as_deref().unwrap_or_default(),
        &document.body,
    )
}

/// What extraction needs to turn a model item into a proposal.
pub struct ExtractionProvenance<'a> {
    /// The exact text of the part the item was extracted from.
    pub part_text: &'a str,
    pub owner_names: &'a [String],
    pub sources: &'a [String],
    pub extracted_by: &'a str,
    pub min_confidence: f64,
    /// Entry types the item may have.
    pub entry_types: &'a [&'a str],
    /// Of those, the ones that take a due date; other items lose theirs.
    pub dated_types: &'a [&'a str],
}

/// Validates one extracted item against its source. Returns the reason when
/// the item is dropped. Quotes that do not occur in the source are removed;
/// an item left without any is dropped.
pub fn proposal_from_extracted(
    item: ExtractedItem,
    provenance: &ExtractionProvenance<'_>,
) -> Result<Proposal, String> {
    if !provenance.entry_types.contains(&item.entry_type.as_str()) {
        return Err(format!("unknown entry type `{}`", item.entry_type));
    }
    if item.body.trim().is_empty() {
        return Err("empty body".to_owned());
    }
    if item.body.chars().count() > MAX_EXTRACTED_BODY_CHARS {
        return Err(format!(
            "body exceeds {MAX_EXTRACTED_BODY_CHARS} characters"
        ));
    }
    let confidence = item.confidence.map(|value| value.clamp(0.0, 1.0));
    if confidence.is_some_and(|value| value < provenance.min_confidence) {
        return Err(format!(
            "confidence {:.2} is below the {:.2} threshold",
            confidence.unwrap_or_default(),
            provenance.min_confidence
        ));
    }

    let searchable_source = normalize_for_matching(provenance.part_text);
    let verified_quotes: Vec<String> = item
        .quotes
        .iter()
        .map(|quote| quote.trim())
        .filter(|quote| !quote.is_empty() && quote.chars().count() <= MAX_QUOTE_CHARS)
        .filter(|quote| searchable_source.contains(&normalize_for_matching(quote)))
        .take(MAX_QUOTES)
        .map(ToOwned::to_owned)
        .collect();
    if verified_quotes.is_empty() {
        let Some(first_quote) = item
            .quotes
            .iter()
            .map(|quote| quote.trim())
            .find(|quote| !quote.is_empty())
        else {
            return Err("the model gave no quote from the source".to_owned());
        };
        let mut shown: String = first_quote.chars().take(160).collect();
        if shown.len() < first_quote.len() {
            shown.push('…');
        }
        return Err(format!(
            "no quote appears verbatim in the source; the model quoted “{shown}”"
        ));
    }

    let parse_date = |field: &str, value: Option<&str>| -> Result<Option<NaiveDate>, String> {
        match value.map(str::trim).filter(|text| !text.is_empty()) {
            None => Ok(None),
            Some(text) => NaiveDate::parse_from_str(text, "%Y-%m-%d")
                .map(Some)
                .map_err(|_| format!("`{field}` is not a YYYY-MM-DD date: `{text}`")),
        }
    };
    let due = parse_date("due", item.due.as_deref())?;
    let stale_after = parse_date("stale_after", item.stale_after.as_deref())?;

    let speaker = item
        .speaker
        .map(|name| name.trim().to_owned())
        .filter(|name| !name.is_empty());
    let attribution = resolve_attribution(
        &item.attribution,
        speaker.as_deref(),
        provenance.owner_names,
    )?;

    let mut proposal = Proposal::new(item.entry_type, item.title, item.body, attribution);
    proposal.sources = provenance.sources.to_vec();
    proposal.quotes = verified_quotes;
    proposal.speaker = speaker;
    proposal.due = due.filter(|_| {
        provenance
            .dated_types
            .contains(&proposal.entry_type.as_str())
    });
    proposal.stale_after = stale_after;
    proposal.confidence = confidence;
    proposal.extracted_by = Some(provenance.extracted_by.to_owned());
    proposal
        .normalize_and_check()
        .map_err(|error| error.to_string())?;
    Ok(proposal)
}

/// The model's attribution, corrected by the speaker when the owner's names
/// are known: a stated claim belongs to the owner only if the owner said it.
fn resolve_attribution(
    claimed: &str,
    speaker: Option<&str>,
    owner_names: &[String],
) -> Result<ClaimAttribution, String> {
    let claimed: ClaimAttribution = claimed.parse().map_err(|error| format!("{error}"))?;
    if claimed.is_inferred() || owner_names.is_empty() {
        return Ok(claimed);
    }
    let Some(speaker) = speaker else {
        return Ok(claimed);
    };
    let speaker = normalize_for_matching(speaker);
    let spoken_by_owner = owner_names.iter().any(|owner| {
        let owner = normalize_for_matching(owner);
        !owner.is_empty() && (speaker == owner || speaker.split(' ').any(|word| word == owner))
    });
    Ok(if spoken_by_owner {
        ClaimAttribution::StatedByOwner
    } else {
        ClaimAttribution::StatedByOther
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(quotes: &[&str], attribution: &str, speaker: Option<&str>) -> ExtractedItem {
        ExtractedItem {
            entry_type: "commitment".to_owned(),
            title: "Aram sends the deck".to_owned(),
            body: "Aram will send the pitch deck by Friday.".to_owned(),
            attribution: attribution.to_owned(),
            speaker: speaker.map(ToOwned::to_owned),
            quotes: quotes.iter().map(|quote| (*quote).to_owned()).collect(),
            due: Some("2026-12-18".to_owned()),
            stale_after: None,
            confidence: Some(0.9),
        }
    }

    fn provenance<'a>(owners: &'a [String], sources: &'a [String]) -> ExtractionProvenance<'a> {
        ExtractionProvenance {
            part_text: "Aram: I’ll send the  deck by Friday\nKhachatur: great",
            owner_names: owners,
            sources,
            extracted_by: "scripted/test",
            min_confidence: 0.5,
            entry_types: &["commitment", "decision", "person"],
            dated_types: &["commitment"],
        }
    }

    #[test]
    fn keeps_verified_quotes_and_drops_invented_ones() {
        let owners = vec!["Khachatur".to_owned()];
        let sources = vec!["raw:abc".to_owned()];
        let proposal = proposal_from_extracted(
            item(
                &["I'll send the deck by Friday", "I promise a demo"],
                "stated-by-owner",
                Some("Aram"),
            ),
            &provenance(&owners, &sources),
        )
        .unwrap();
        assert_eq!(proposal.quotes, ["I'll send the deck by Friday"]);
        // Aram is not the owner, so the model's attribution is corrected.
        assert_eq!(proposal.attribution, ClaimAttribution::StatedByOther);
        assert_eq!(proposal.due, NaiveDate::from_ymd_opt(2026, 12, 18));
        assert_eq!(proposal.sources, sources);

        let invented = proposal_from_extracted(
            item(&["Aram will email the deck"], "stated-by-other", None),
            &provenance(&owners, &sources),
        );
        assert!(invented.unwrap_err().contains("verbatim"));
    }

    #[test]
    fn owner_speaker_and_inferred_claims_are_respected() {
        assert_eq!(
            resolve_attribution(
                "stated-by-other",
                Some("Khachatur Y."),
                &["khachatur".to_owned()]
            ),
            Ok(ClaimAttribution::StatedByOwner)
        );
        assert_eq!(
            resolve_attribution("ai-inferred", Some("Aram"), &["Khachatur".to_owned()]),
            Ok(ClaimAttribution::AiInferred)
        );
        assert!(resolve_attribution("rumour", None, &[]).is_err());
    }

    #[test]
    fn rejects_bad_types_dates_low_confidence_and_secrets() {
        let owners = Vec::new();
        let sources = Vec::new();
        let context = provenance(&owners, &sources);
        let quote = ["I'll send the deck by Friday"];

        let mut wrong_type = item(&quote, "stated-by-other", None);
        wrong_type.entry_type = "gossip".to_owned();
        assert!(proposal_from_extracted(wrong_type, &context).is_err());

        let mut bad_date = item(&quote, "stated-by-other", None);
        bad_date.due = Some("next Friday".to_owned());
        assert!(proposal_from_extracted(bad_date, &context).is_err());

        let mut unsure = item(&quote, "stated-by-other", None);
        unsure.confidence = Some(0.2);
        assert!(proposal_from_extracted(unsure, &context).is_err());

        let mut leaky = Proposal::new(
            "reference",
            "Key",
            "token ghp_abcdefghijklmnopqrstuvwxyz0123456789",
            ClaimAttribution::StatedByOwner,
        );
        assert!(leaky.normalize_and_check().is_err());
    }

    #[test]
    fn content_hash_ignores_case_and_spacing() {
        assert_eq!(
            content_hash("decision", "Use Turso", "We  use Turso.\n"),
            content_hash("decision", "use turso", "we use turso.")
        );
        assert_ne!(
            content_hash("decision", "Use Turso", "We use Turso."),
            content_hash("decision", "Use Turso", "We use Postgres.")
        );
    }
}
