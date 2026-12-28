use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

/// Where an entry is in its life: `inbox → active → contested/stale → archived`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LifecycleStatus {
    /// Proposed by ingestion or an agent, waiting for review.
    Inbox,
    /// Reviewed and trusted.
    Active,
    /// Contradicted by another claim; both are kept.
    Contested,
    /// Past its `stale_after` date; ranked lower until re-verified.
    Stale,
    /// Retired but kept for history.
    Archived,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum LifecycleError {
    #[error("unknown lifecycle status `{0}`")]
    UnknownStatus(String),
    #[error("a `{from}` entry cannot become `{to}`")]
    InvalidTransition {
        from: LifecycleStatus,
        to: LifecycleStatus,
    },
}

impl LifecycleStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Inbox => "inbox",
            Self::Active => "active",
            Self::Contested => "contested",
            Self::Stale => "stale",
            Self::Archived => "archived",
        }
    }

    /// Whether the entry may move from `self` to `target`.
    pub fn can_become(self, target: Self) -> bool {
        use LifecycleStatus::*;
        matches!(
            (self, target),
            (Inbox, Active)
                | (Inbox, Archived)
                | (Active, Contested)
                | (Active, Stale)
                | (Active, Archived)
                | (Contested, Active)
                | (Contested, Archived)
                | (Stale, Active)
                | (Stale, Archived)
                | (Archived, Active)
        )
    }

    pub fn transition(self, target: Self) -> Result<Self, LifecycleError> {
        if self.can_become(target) {
            Ok(target)
        } else {
            Err(LifecycleError::InvalidTransition {
                from: self,
                to: target,
            })
        }
    }
}

impl fmt::Display for LifecycleStatus {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

impl FromStr for LifecycleStatus {
    type Err = LifecycleError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        match text {
            "inbox" => Ok(Self::Inbox),
            "active" => Ok(Self::Active),
            "contested" => Ok(Self::Contested),
            "stale" => Ok(Self::Stale),
            "archived" => Ok(Self::Archived),
            other => Err(LifecycleError::UnknownStatus(other.to_owned())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_round_trips_through_text() {
        for status in [
            LifecycleStatus::Inbox,
            LifecycleStatus::Active,
            LifecycleStatus::Contested,
            LifecycleStatus::Stale,
            LifecycleStatus::Archived,
        ] {
            assert_eq!(status.as_str().parse::<LifecycleStatus>(), Ok(status));
        }
    }

    #[test]
    fn inbox_cannot_skip_review_to_stale() {
        assert!(
            LifecycleStatus::Inbox
                .transition(LifecycleStatus::Stale)
                .is_err()
        );
        assert_eq!(
            LifecycleStatus::Inbox.transition(LifecycleStatus::Active),
            Ok(LifecycleStatus::Active)
        );
    }

    #[test]
    fn archived_entries_can_only_be_restored_to_active() {
        assert!(LifecycleStatus::Archived.can_become(LifecycleStatus::Active));
        assert!(!LifecycleStatus::Archived.can_become(LifecycleStatus::Inbox));
    }

    #[test]
    fn unknown_status_is_rejected() {
        assert_eq!(
            "draft".parse::<LifecycleStatus>(),
            Err(LifecycleError::UnknownStatus("draft".to_owned()))
        );
    }
}
