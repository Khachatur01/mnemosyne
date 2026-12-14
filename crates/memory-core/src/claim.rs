use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

/// How a claim originated, so AI-inferred facts are never silently confused
/// with direct statements.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ClaimAttribution {
    /// Explicitly stated or written by the space owner.
    StatedByOwner,
    /// Explicitly stated by another person (colleague, family member, contact).
    StatedByOther,
    /// Inferred or synthesized by an AI model from surrounding context.
    AiInferred,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
#[error("unknown claim attribution `{0}`")]
pub struct UnknownClaimAttribution(pub String);

impl ClaimAttribution {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::StatedByOwner => "stated-by-owner",
            Self::StatedByOther => "stated-by-other",
            Self::AiInferred => "ai-inferred",
        }
    }

    pub fn is_inferred(self) -> bool {
        matches!(self, Self::AiInferred)
    }
}

impl fmt::Display for ClaimAttribution {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

impl FromStr for ClaimAttribution {
    type Err = UnknownClaimAttribution;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        match text {
            "stated-by-owner" => Ok(Self::StatedByOwner),
            "stated-by-other" => Ok(Self::StatedByOther),
            "ai-inferred" => Ok(Self::AiInferred),
            other => Err(UnknownClaimAttribution(other.to_owned())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attribution_round_trips() {
        for attribution in [
            ClaimAttribution::StatedByOwner,
            ClaimAttribution::StatedByOther,
            ClaimAttribution::AiInferred,
        ] {
            assert_eq!(
                attribution.as_str().parse::<ClaimAttribution>(),
                Ok(attribution)
            );
        }
        assert!(ClaimAttribution::AiInferred.is_inferred());
        assert!(!ClaimAttribution::StatedByOwner.is_inferred());
    }
}
