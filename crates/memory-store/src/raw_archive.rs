use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::error::StoreError;

/// Lowercase 64-character SHA-256 hex digest identifying a raw payload.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct RawContentId(String);

impl RawContentId {
    pub fn from_bytes(payload: &[u8]) -> Self {
        let digest = Sha256::digest(payload);
        let mut hex = String::with_capacity(64);
        for byte in digest {
            use std::fmt::Write as _;
            let _ = write!(&mut hex, "{byte:02x}");
        }
        Self(hex)
    }

    pub fn parse(text: &str) -> Result<Self, StoreError> {
        if text.len() == 64
            && text
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        {
            Ok(Self(text.to_owned()))
        } else {
            Err(StoreError::InvalidRawContentId(text.to_owned()))
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    fn shard_prefix(&self) -> &str {
        &self.0[..2]
    }
}

impl fmt::Display for RawContentId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl FromStr for RawContentId {
    type Err = StoreError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        Self::parse(text)
    }
}

impl TryFrom<String> for RawContentId {
    type Error = StoreError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::parse(&value)
    }
}

impl From<RawContentId> for String {
    fn from(identifier: RawContentId) -> Self {
        identifier.0
    }
}

/// Provenance sidecar stored next to each raw archive payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RawMetadata {
    pub content_id: RawContentId,
    pub source_kind: String,
    pub source_reference: String,
    pub captured_at: DateTime<Utc>,
    pub byte_length: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawStoreOutcome {
    pub metadata: RawMetadata,
    pub deduplicated: bool,
}

/// Content-addressed raw archive living outside git repositories so raw source
/// transcripts can be retained for provenance/re-extraction and purged cleanly.
pub struct RawArchive {
    root: PathBuf,
}

impl RawArchive {
    pub fn open(root: &Path) -> Result<Self, StoreError> {
        fs::create_dir_all(root)?;
        Ok(Self {
            root: root.to_owned(),
        })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn store(
        &self,
        source_kind: &str,
        source_reference: &str,
        payload: &[u8],
    ) -> Result<RawStoreOutcome, StoreError> {
        self.store_at(source_kind, source_reference, payload, Utc::now())
    }

    pub fn store_at(
        &self,
        source_kind: &str,
        source_reference: &str,
        payload: &[u8],
        captured_at: DateTime<Utc>,
    ) -> Result<RawStoreOutcome, StoreError> {
        let content_id = RawContentId::from_bytes(payload);
        let payload_path = self.payload_path(&content_id);
        let metadata_path = self.metadata_path(&content_id);

        if payload_path.exists() && metadata_path.exists() {
            let existing: RawMetadata = serde_json::from_slice(&fs::read(&metadata_path)?)?;
            return Ok(RawStoreOutcome {
                metadata: existing,
                deduplicated: true,
            });
        }

        if let Some(parent) = payload_path.parent() {
            fs::create_dir_all(parent)?;
        }

        let metadata = RawMetadata {
            content_id,
            source_kind: source_kind.to_owned(),
            source_reference: source_reference.to_owned(),
            captured_at,
            byte_length: payload.len(),
        };
        let metadata_bytes = serde_json::to_vec_pretty(&metadata)?;

        write_atomic(&payload_path, payload)?;
        write_atomic(&metadata_path, &metadata_bytes)?;

        Ok(RawStoreOutcome {
            metadata,
            deduplicated: false,
        })
    }

    pub fn exists(&self, content_id: &RawContentId) -> bool {
        self.payload_path(content_id).exists() && self.metadata_path(content_id).exists()
    }

    pub fn read(&self, content_id: &RawContentId) -> Result<(RawMetadata, Vec<u8>), StoreError> {
        let payload_path = self.payload_path(content_id);
        let metadata_path = self.metadata_path(content_id);
        if !payload_path.exists() || !metadata_path.exists() {
            return Err(StoreError::RawNotFound(content_id.to_string()));
        }
        let metadata: RawMetadata = serde_json::from_slice(&fs::read(metadata_path)?)?;
        let payload = fs::read(payload_path)?;
        Ok((metadata, payload))
    }

    /// Permanently deletes a raw payload and its provenance sidecar.
    pub fn purge(&self, content_id: &RawContentId) -> Result<bool, StoreError> {
        let payload_path = self.payload_path(content_id);
        let metadata_path = self.metadata_path(content_id);
        let mut removed = false;
        if payload_path.exists() {
            fs::remove_file(&payload_path)?;
            removed = true;
        }
        if metadata_path.exists() {
            fs::remove_file(&metadata_path)?;
            removed = true;
        }
        if let Some(shard_dir) = payload_path.parent()
            && shard_dir.exists()
            && fs::read_dir(shard_dir)?.next().is_none()
        {
            let _ = fs::remove_dir(shard_dir);
        }
        Ok(removed)
    }

    /// Purges all raw records captured strictly before `cutoff`, returning how
    /// many items were deleted.
    pub fn purge_older_than(&self, cutoff: DateTime<Utc>) -> Result<usize, StoreError> {
        let mut purged_count = 0usize;
        for shard_entry in fs::read_dir(&self.root)? {
            let shard_entry = shard_entry?;
            if !shard_entry.file_type()?.is_dir() {
                continue;
            }
            for file_entry in fs::read_dir(shard_entry.path())? {
                let file_entry = file_entry?;
                let file_name = file_entry.file_name().to_string_lossy().into_owned();
                let Some(stem) = file_name.strip_suffix(".meta.json") else {
                    continue;
                };
                let Ok(content_id) = RawContentId::parse(stem) else {
                    continue;
                };
                let metadata: RawMetadata = serde_json::from_slice(&fs::read(file_entry.path())?)?;
                if metadata.captured_at < cutoff && self.purge(&content_id)? {
                    purged_count += 1;
                }
            }
        }
        Ok(purged_count)
    }

    fn payload_path(&self, content_id: &RawContentId) -> PathBuf {
        self.root
            .join(content_id.shard_prefix())
            .join(format!("{content_id}.raw"))
    }

    fn metadata_path(&self, content_id: &RawContentId) -> PathBuf {
        self.root
            .join(content_id.shard_prefix())
            .join(format!("{content_id}.meta.json"))
    }
}

fn write_atomic(destination: &Path, bytes: &[u8]) -> Result<(), StoreError> {
    let temporary = destination.with_added_extension("tmp");
    fs::write(&temporary, bytes)?;
    fs::rename(&temporary, destination)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;

    use super::*;

    #[test]
    fn stores_deduplicates_reads_and_purges_payloads() {
        let directory = tempfile::tempdir().unwrap();
        let archive = RawArchive::open(directory.path()).unwrap();

        let first = archive
            .store("telegram", "chat-10/msg-1", b"Remember to call Anna")
            .unwrap();
        assert!(!first.deduplicated);
        assert_eq!(first.metadata.byte_length, 21);

        let second = archive
            .store("telegram", "chat-10/msg-99", b"Remember to call Anna")
            .unwrap();
        assert!(second.deduplicated);
        assert_eq!(second.metadata.content_id, first.metadata.content_id);
        assert_eq!(second.metadata.source_reference, "chat-10/msg-1");

        let (metadata, payload) = archive.read(&first.metadata.content_id).unwrap();
        assert_eq!(metadata, first.metadata);
        assert_eq!(payload, b"Remember to call Anna");

        assert!(archive.purge(&first.metadata.content_id).unwrap());
        assert!(!archive.exists(&first.metadata.content_id));
        assert!(matches!(
            archive.read(&first.metadata.content_id),
            Err(StoreError::RawNotFound(_))
        ));
    }

    #[test]
    fn retention_sweep_purges_only_expired_items() {
        let directory = tempfile::tempdir().unwrap();
        let archive = RawArchive::open(directory.path()).unwrap();
        let old_time = Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap();
        let new_time = Utc.with_ymd_and_hms(2026, 6, 1, 0, 0, 0).unwrap();
        let cutoff = Utc.with_ymd_and_hms(2026, 3, 1, 0, 0, 0).unwrap();

        let expired = archive
            .store_at("chat", "old", b"old transcript", old_time)
            .unwrap();
        let fresh = archive
            .store_at("chat", "new", b"new transcript", new_time)
            .unwrap();

        assert_eq!(archive.purge_older_than(cutoff).unwrap(), 1);
        assert!(!archive.exists(&expired.metadata.content_id));
        assert!(archive.exists(&fresh.metadata.content_id));
    }

    #[test]
    fn rejects_malformed_content_ids() {
        for invalid in ["", "../etc/passwd", "ABCDEF", &"G".repeat(64)] {
            assert!(RawContentId::parse(invalid).is_err());
        }
    }
}
