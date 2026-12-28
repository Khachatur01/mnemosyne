use std::fs;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use mnemosyne_core::AttachmentRef;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::error::StoreError;

/// Metadata stored alongside a content-addressed binary attachment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttachmentMeta {
    pub attachment_ref: AttachmentRef,
    pub sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filename: Option<String>,
    pub mime: String,
    pub extension: String,
    pub byte_length: usize,
    pub created_at: DateTime<Utc>,
}

/// Content-addressed attachment store at
/// `<state-dir>/attachments/<sha256[0..2]>/<sha256>.<ext>`.
pub struct AttachmentStore {
    root: PathBuf,
}

impl AttachmentStore {
    pub fn open(root: &Path) -> Result<Self, StoreError> {
        fs::create_dir_all(root)?;
        Ok(Self {
            root: root.to_owned(),
        })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn put_attachment(
        &self,
        bytes: &[u8],
        filename: Option<&str>,
        mime: Option<&str>,
    ) -> Result<AttachmentMeta, StoreError> {
        let sha256 = sha256_hex(bytes);
        let attachment_ref = AttachmentRef::new(&format!("attachment:{sha256}"))?;
        let shard_dir = self.shard_dir(&sha256);
        let meta_path = self.meta_path(&sha256);

        if meta_path.exists() {
            let existing: AttachmentMeta = serde_json::from_slice(&fs::read(&meta_path)?)?;
            let blob_path = self.blob_path(&sha256, &existing.extension);
            if blob_path.exists() {
                return Ok(existing);
            }
        }

        fs::create_dir_all(&shard_dir)?;

        let clean_filename = filename.and_then(sanitize_filename);
        let clean_mime = mime
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| infer_mime(clean_filename.as_deref()).to_owned());
        let extension = choose_extension(clean_filename.as_deref(), &clean_mime);

        let blob_path = self.blob_path(&sha256, &extension);
        let meta = AttachmentMeta {
            attachment_ref,
            sha256,
            filename: clean_filename,
            mime: clean_mime,
            extension,
            byte_length: bytes.len(),
            created_at: Utc::now(),
        };
        let meta_bytes = serde_json::to_vec_pretty(&meta)?;

        write_atomic(&blob_path, bytes)?;
        write_atomic(&meta_path, &meta_bytes)?;

        Ok(meta)
    }

    pub fn get_attachment(
        &self,
        sha256: &str,
    ) -> Result<Option<(Vec<u8>, AttachmentMeta)>, StoreError> {
        let normalized = normalize_sha256(sha256)?;
        let meta_path = self.meta_path(&normalized);
        if !meta_path.exists() {
            return Ok(None);
        }
        let meta: AttachmentMeta = serde_json::from_slice(&fs::read(&meta_path)?)?;
        let blob_path = self.blob_path(&normalized, &meta.extension);
        if !blob_path.exists() {
            return Ok(None);
        }
        let bytes = fs::read(blob_path)?;
        Ok(Some((bytes, meta)))
    }

    fn shard_dir(&self, sha256: &str) -> PathBuf {
        self.root.join(&sha256[..2])
    }

    fn meta_path(&self, sha256: &str) -> PathBuf {
        self.shard_dir(sha256).join(format!("{sha256}.meta.json"))
    }

    fn blob_path(&self, sha256: &str, extension: &str) -> PathBuf {
        self.shard_dir(sha256).join(format!("{sha256}.{extension}"))
    }
}

pub fn normalize_sha256(raw: &str) -> Result<String, StoreError> {
    let trimmed = raw.trim();
    let hex = trimmed.strip_prefix("attachment:").unwrap_or(trimmed);
    if hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        Ok(hex.to_ascii_lowercase())
    } else {
        Err(StoreError::InvalidInput(format!(
            "`{raw}` is not a valid 64-character SHA-256 digest"
        )))
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut hex = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    hex
}

fn sanitize_filename(raw: &str) -> Option<String> {
    let file_name = Path::new(raw.trim()).file_name()?.to_str()?.trim();
    if file_name.is_empty() || file_name == "." || file_name == ".." {
        return None;
    }
    let cleaned: String = file_name
        .chars()
        .filter(|ch| !ch.is_control() && !matches!(ch, '/' | '\\'))
        .take(180)
        .collect();
    (!cleaned.is_empty()).then_some(cleaned)
}

fn choose_extension(filename: Option<&str>, mime: &str) -> String {
    if let Some(name) = filename
        && let Some(ext) = Path::new(name).extension().and_then(|e| e.to_str())
    {
        let lower = ext.to_ascii_lowercase();
        if (1..=16).contains(&lower.len()) && lower.bytes().all(|b| b.is_ascii_alphanumeric()) {
            return lower;
        }
    }
    let mime_base = mime.split(';').next().unwrap_or("").trim();
    match mime_base {
        "image/png" => "png",
        "image/jpeg" => "jpg",
        "image/webp" => "webp",
        "image/gif" => "gif",
        "application/pdf" => "pdf",
        "text/plain" => "txt",
        "text/markdown" => "md",
        "application/json" => "json",
        "audio/mpeg" => "mp3",
        "audio/wav" | "audio/x-wav" => "wav",
        "audio/ogg" => "ogg",
        "audio/mp4" => "m4a",
        _ => "bin",
    }
    .to_owned()
}

fn infer_mime(filename: Option<&str>) -> &'static str {
    let Some(ext) = filename
        .and_then(|name| Path::new(name).extension())
        .and_then(|ext| ext.to_str())
    else {
        return "application/octet-stream";
    };
    match ext.to_ascii_lowercase().as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "gif" => "image/gif",
        "pdf" => "application/pdf",
        "txt" => "text/plain",
        "md" => "text/markdown",
        "json" => "application/json",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "ogg" => "audio/ogg",
        "m4a" => "audio/mp4",
        _ => "application/octet-stream",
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
    use super::*;

    #[test]
    fn put_and_get_attachment_round_trips_and_deduplicates() {
        let dir = tempfile::tempdir().unwrap();
        let store = AttachmentStore::open(dir.path()).unwrap();

        let payload = b"%PDF-1.4\nfake-receipt-bytes";
        let meta = store
            .put_attachment(
                payload,
                Some("../receipts/hardware.PDF"),
                Some("application/pdf"),
            )
            .unwrap();
        assert_eq!(meta.extension, "pdf");
        assert_eq!(meta.filename.as_deref(), Some("hardware.PDF"));
        assert_eq!(meta.mime, "application/pdf");
        assert_eq!(meta.byte_length, payload.len());
        assert_eq!(meta.attachment_ref.sha256_hex(), meta.sha256);

        let expected_path = dir
            .path()
            .join(&meta.sha256[..2])
            .join(format!("{}.pdf", meta.sha256));
        assert!(expected_path.exists());

        let dup = store
            .put_attachment(payload, Some("other.pdf"), None)
            .unwrap();
        assert_eq!(dup.sha256, meta.sha256);

        let (read_bytes, read_meta) = store.get_attachment(&meta.sha256).unwrap().unwrap();
        assert_eq!(read_bytes, payload);
        assert_eq!(read_meta, meta);

        assert!(store.get_attachment(&"0".repeat(64)).unwrap().is_none());
        assert!(store.get_attachment("../etc/passwd").is_err());
    }
}
