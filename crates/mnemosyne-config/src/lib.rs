//! Versioned service configuration and encrypted secrets, kept in their own
//! Turso file.
//!
//! Configuration is an append-only list of revisions; the newest is in force.
//! Every change is one transaction that writes a new revision and is checked
//! against the revision it was based on, so two concurrent edits never
//! overwrite each other silently. Secrets (API keys, webhook tokens) are
//! sealed with AES-256-GCM under a master key kept in a separate file, bound
//! to their name, and never stored or returned in plain text by the document.

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

use aes_gcm::aead::{Aead, Payload};
use aes_gcm::{Aes256Gcm, KeyInit, Nonce};
use chrono::{DateTime, Utc};
use serde::Serialize;
use serde::de::DeserializeOwned;
use tokio::sync::Mutex;
use turso::{Builder, Connection, Database, Value};

const MIGRATIONS: &[(i64, &str)] = &[(
    5,
    include_str!("../../../migrations/0005_configuration.sql"),
)];
const MASTER_KEY_BYTES: usize = 32;
const NONCE_BYTES: usize = 12;

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("turso error: {0}")]
    Turso(#[from] turso::Error),

    #[error("io error: {0}")]
    Io(#[from] std::io::Error),

    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),

    #[error(
        "configuration changed since revision {based_on:?} (now {latest:?}); reload and try again"
    )]
    Conflict {
        based_on: Option<i64>,
        latest: Option<i64>,
    },

    #[error("master key: {0}")]
    MasterKey(String),

    #[error("secret `{0}` cannot be decrypted with this master key")]
    Undecryptable(String),

    #[error("cannot generate random bytes: {0}")]
    Random(String),
}

/// The key that seals secrets. Lose it and stored secrets must be entered again.
#[derive(Clone)]
pub struct MasterKey([u8; MASTER_KEY_BYTES]);

impl MasterKey {
    pub fn generate() -> Result<Self, ConfigError> {
        let mut bytes = [0u8; MASTER_KEY_BYTES];
        getrandom::fill(&mut bytes).map_err(|error| ConfigError::Random(error.to_string()))?;
        Ok(Self(bytes))
    }

    /// Reads the key at `path`, or creates it (mode 0600) if it is missing.
    pub fn load_or_create(path: &Path) -> Result<Self, ConfigError> {
        match fs::read(path) {
            Ok(bytes) => {
                let bytes: [u8; MASTER_KEY_BYTES] = bytes.try_into().map_err(|_| {
                    ConfigError::MasterKey(format!(
                        "`{}` must hold exactly {MASTER_KEY_BYTES} bytes",
                        path.display()
                    ))
                })?;
                Ok(Self(bytes))
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                if let Some(parent) = path.parent()
                    && !parent.as_os_str().is_empty()
                {
                    fs::create_dir_all(parent)?;
                }
                let key = Self::generate()?;
                let mut file = fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .mode(0o600)
                    .open(path)?;
                file.write_all(&key.0)?;
                file.sync_all()?;
                Ok(key)
            }
            Err(error) => Err(error.into()),
        }
    }

    fn cipher(&self) -> Aes256Gcm {
        Aes256Gcm::new_from_slice(&self.0).expect("32-byte key")
    }
}

impl std::fmt::Debug for MasterKey {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("MasterKey(..)")
    }
}

/// One stored revision, without its document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, serde::Deserialize)]
pub struct Revision {
    pub revision: i64,
    pub created_at: DateTime<Utc>,
    pub created_by: String,
    pub summary: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct StoredConfiguration<T> {
    pub revision: Revision,
    pub document: T,
}

/// A change to one secret, committed with a configuration revision.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SecretChange {
    Set(String),
    Remove,
}

/// A new revision: the full document, the revision it was based on (`None`
/// for the first), secret changes, who made it and why.
pub struct ConfigChange<'a, T> {
    pub based_on: Option<i64>,
    pub document: &'a T,
    pub secrets: &'a BTreeMap<String, SecretChange>,
    pub actor: &'a str,
    pub summary: &'a str,
}

pub struct ConfigStore {
    _database: Database,
    connection: Mutex<Connection>,
    master_key: MasterKey,
}

impl ConfigStore {
    pub async fn open(path: &Path, master_key: MasterKey) -> Result<Self, ConfigError> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }
        let database = Builder::new_local(&path.to_string_lossy()).build().await?;
        Self::from_database(database, master_key)
    }

    pub async fn open_in_memory(master_key: MasterKey) -> Result<Self, ConfigError> {
        let database = Builder::new_local(":memory:").build().await?;
        Self::from_database(database, master_key)
    }

    fn from_database(database: Database, master_key: MasterKey) -> Result<Self, ConfigError> {
        let connection = database.connect()?;
        Ok(Self {
            _database: database,
            connection: Mutex::new(connection),
            master_key,
        })
    }

    pub async fn migrate(&self) -> Result<(), ConfigError> {
        let connection = self.connection.lock().await;
        connection
            .execute(
                "CREATE TABLE IF NOT EXISTS schema_migrations (
                    version INTEGER PRIMARY KEY,
                    applied_at TEXT NOT NULL
                )",
                (),
            )
            .await?;
        for &(version, script) in MIGRATIONS {
            let mut rows = connection
                .query(
                    "SELECT version FROM schema_migrations WHERE version = ?1",
                    [Value::Integer(version)],
                )
                .await?;
            if rows.next().await?.is_some() {
                continue;
            }
            drop(rows);
            for statement in script.split(';') {
                let without_comments: String = statement
                    .lines()
                    .filter(|line| !line.trim_start().starts_with("--"))
                    .collect::<Vec<_>>()
                    .join("\n");
                if !without_comments.trim().is_empty() {
                    connection.execute(&without_comments, ()).await?;
                }
            }
            connection
                .execute(
                    "INSERT INTO schema_migrations (version, applied_at) VALUES (?1, ?2)",
                    [
                        Value::Integer(version),
                        Value::Text(Utc::now().to_rfc3339()),
                    ],
                )
                .await?;
        }
        Ok(())
    }

    /// The configuration in force, if any revision was ever written.
    pub async fn latest<T: DeserializeOwned>(
        &self,
    ) -> Result<Option<StoredConfiguration<T>>, ConfigError> {
        let connection = self.connection.lock().await;
        let mut rows = connection
            .query(
                "SELECT revision, created_at, created_by, summary, document
                 FROM configuration_revisions ORDER BY revision DESC LIMIT 1",
                (),
            )
            .await?;
        let Some(row) = rows.next().await? else {
            return Ok(None);
        };
        let document: String = row.get(4)?;
        Ok(Some(StoredConfiguration {
            revision: revision_from_row(&row)?,
            document: serde_json::from_str(&document)?,
        }))
    }

    /// Writes a new revision and its secret changes in one transaction.
    /// Fails with [`ConfigError::Conflict`] if `based_on` is not the newest.
    pub async fn commit<T: Serialize>(
        &self,
        change: ConfigChange<'_, T>,
    ) -> Result<Revision, ConfigError> {
        let document = serde_json::to_string(change.document)?;
        let mut sealed = Vec::new();
        for (name, secret_change) in change.secrets {
            sealed.push((
                name.clone(),
                match secret_change {
                    SecretChange::Set(value) => Some(self.seal(name, value)?),
                    SecretChange::Remove => None,
                },
            ));
        }
        let created_at = Utc::now();
        let created_text = created_at.to_rfc3339();

        let connection = self.connection.lock().await;
        connection.execute("BEGIN", ()).await?;
        let outcome = async {
            let latest = latest_revision_number(&connection).await?;
            if latest != change.based_on {
                return Err(ConfigError::Conflict {
                    based_on: change.based_on,
                    latest,
                });
            }
            let revision = latest.unwrap_or(0) + 1;
            connection
                .execute(
                    "INSERT INTO configuration_revisions
                        (revision, document, created_at, created_by, summary)
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                    [
                        Value::Integer(revision),
                        Value::Text(document),
                        Value::Text(created_text.clone()),
                        Value::Text(change.actor.to_owned()),
                        Value::Text(change.summary.to_owned()),
                    ],
                )
                .await?;
            for (name, sealed_value) in &sealed {
                match sealed_value {
                    Some((nonce_hex, ciphertext_hex)) => {
                        connection
                            .execute(
                                "INSERT INTO secrets
                                    (name, nonce_hex, ciphertext_hex, updated_at, updated_by)
                                 VALUES (?1, ?2, ?3, ?4, ?5)
                                 ON CONFLICT(name) DO UPDATE SET
                                    nonce_hex = excluded.nonce_hex,
                                    ciphertext_hex = excluded.ciphertext_hex,
                                    updated_at = excluded.updated_at,
                                    updated_by = excluded.updated_by",
                                [
                                    Value::Text(name.clone()),
                                    Value::Text(nonce_hex.clone()),
                                    Value::Text(ciphertext_hex.clone()),
                                    Value::Text(created_text.clone()),
                                    Value::Text(change.actor.to_owned()),
                                ],
                            )
                            .await?;
                    }
                    None => {
                        connection
                            .execute(
                                "DELETE FROM secrets WHERE name = ?1",
                                [Value::Text(name.clone())],
                            )
                            .await?;
                    }
                }
            }
            Ok(revision)
        }
        .await;
        match outcome {
            Ok(revision) => {
                connection.execute("COMMIT", ()).await?;
                Ok(Revision {
                    revision,
                    created_at,
                    created_by: change.actor.to_owned(),
                    summary: change.summary.to_owned(),
                })
            }
            Err(error) => {
                connection.execute("ROLLBACK", ()).await?;
                Err(error)
            }
        }
    }

    /// Revisions, newest first.
    pub async fn history(&self, limit: usize) -> Result<Vec<Revision>, ConfigError> {
        let connection = self.connection.lock().await;
        let mut rows = connection
            .query(
                "SELECT revision, created_at, created_by, summary
                 FROM configuration_revisions ORDER BY revision DESC LIMIT ?1",
                [Value::Integer(i64::try_from(limit).unwrap_or(i64::MAX))],
            )
            .await?;
        let mut revisions = Vec::new();
        while let Some(row) = rows.next().await? {
            revisions.push(revision_from_row(&row)?);
        }
        Ok(revisions)
    }

    /// Every stored secret, decrypted, by name.
    pub async fn secrets(&self) -> Result<BTreeMap<String, String>, ConfigError> {
        let connection = self.connection.lock().await;
        let mut rows = connection
            .query(
                "SELECT name, nonce_hex, ciphertext_hex FROM secrets ORDER BY name",
                (),
            )
            .await?;
        let mut secrets = BTreeMap::new();
        while let Some(row) = rows.next().await? {
            let name: String = row.get(0)?;
            let nonce_hex: String = row.get(1)?;
            let ciphertext_hex: String = row.get(2)?;
            let value = self.open_sealed(&name, &nonce_hex, &ciphertext_hex)?;
            secrets.insert(name, value);
        }
        Ok(secrets)
    }

    fn seal(&self, name: &str, value: &str) -> Result<(String, String), ConfigError> {
        let mut nonce = [0u8; NONCE_BYTES];
        getrandom::fill(&mut nonce).map_err(|error| ConfigError::Random(error.to_string()))?;
        let ciphertext = self
            .master_key
            .cipher()
            .encrypt(
                Nonce::from_slice(&nonce),
                Payload {
                    msg: value.as_bytes(),
                    aad: name.as_bytes(),
                },
            )
            .map_err(|_| ConfigError::MasterKey("encryption failed".to_owned()))?;
        Ok((encode_hex(&nonce), encode_hex(&ciphertext)))
    }

    fn open_sealed(
        &self,
        name: &str,
        nonce_hex: &str,
        ciphertext_hex: &str,
    ) -> Result<String, ConfigError> {
        let undecryptable = || ConfigError::Undecryptable(name.to_owned());
        let nonce = decode_hex(nonce_hex).ok_or_else(undecryptable)?;
        let ciphertext = decode_hex(ciphertext_hex).ok_or_else(undecryptable)?;
        if nonce.len() != NONCE_BYTES {
            return Err(undecryptable());
        }
        let plaintext = self
            .master_key
            .cipher()
            .decrypt(
                Nonce::from_slice(&nonce),
                Payload {
                    msg: &ciphertext,
                    aad: name.as_bytes(),
                },
            )
            .map_err(|_| undecryptable())?;
        String::from_utf8(plaintext).map_err(|_| undecryptable())
    }
}

async fn latest_revision_number(connection: &Connection) -> Result<Option<i64>, ConfigError> {
    let mut rows = connection
        .query("SELECT MAX(revision) FROM configuration_revisions", ())
        .await?;
    match rows.next().await? {
        Some(row) => Ok(row.get::<Option<i64>>(0)?),
        None => Ok(None),
    }
}

fn revision_from_row(row: &turso::Row) -> Result<Revision, ConfigError> {
    let created_at: String = row.get(1)?;
    Ok(Revision {
        revision: row.get(0)?,
        created_at: DateTime::parse_from_rfc3339(&created_at)
            .map(|timestamp| timestamp.with_timezone(&Utc))
            .unwrap_or_default(),
        created_by: row.get(2)?,
        summary: row.get(3)?,
    })
}

fn encode_hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut text = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        text.push(DIGITS[usize::from(byte >> 4)] as char);
        text.push(DIGITS[usize::from(byte & 0x0f)] as char);
    }
    text
}

fn decode_hex(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) {
        return None;
    }
    (0..text.len())
        .step_by(2)
        .map(|index| u8::from_str_radix(text.get(index..index + 2)?, 16).ok())
        .collect()
}
