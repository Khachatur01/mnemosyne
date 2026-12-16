use std::collections::BTreeSet;
use std::fs;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use mnemosyne_ingest::IngestSettings;
use mnemosyne_llm::LlmConfig;
use mnemosyne_notify::NotifyConfig;
use mnemosyne_store::Committer;
use serde::{Deserialize, Serialize};

use crate::error::ServerError;

fn default_listen_addr() -> SocketAddr {
    "127.0.0.1:8080"
        .parse()
        .expect("valid loopback socket address")
}

fn default_committer_name() -> String {
    "mnemosyne".to_owned()
}

fn default_committer_email() -> String {
    "mnemosyne@localhost".to_owned()
}

/// A whole service described in one TOML document: a seed for tests and
/// embedding. A running server keeps its configuration in the database and
/// changes it only through the admin API.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServerConfig {
    #[serde(default = "default_listen_addr")]
    pub listen_addr: SocketAddr,
    /// The index database; the rest of the state lives next to it.
    pub index_db_path: PathBuf,
    /// The vault repository; `<state>/vault` when not given.
    #[serde(default)]
    pub vault_path: Option<PathBuf>,
    /// Content-addressed archive of raw sources, outside the vault.
    /// Required for `ingest`.
    #[serde(default)]
    pub raw_archive_path: Option<PathBuf>,
    /// The owner token, written to `admin.token` (tests and embedding);
    /// a fresh one is generated when not given.
    #[serde(default)]
    pub owner_token: Option<String>,
    /// Names the owner goes by in sources, used to attribute statements.
    #[serde(default)]
    pub owner_names: Vec<String>,
    #[serde(default = "default_committer_name")]
    pub committer_name: String,
    #[serde(default = "default_committer_email")]
    pub committer_email: String,
    #[serde(default)]
    pub llm: LlmConfig,
    #[serde(default)]
    pub ingest: IngestSettings,
    #[serde(default)]
    pub notify: NotifyConfig,
}

impl ServerConfig {
    pub fn load_from_path(path: &Path) -> Result<Self, ServerError> {
        let content = fs::read_to_string(path).map_err(|error| {
            ServerError::Config(format!(
                "unable to read config file `{}`: {error}",
                path.display()
            ))
        })?;
        Self::parse_toml(&content)
    }

    pub fn parse_toml(content: &str) -> Result<Self, ServerError> {
        let config: Self = toml::from_str(content)
            .map_err(|error| ServerError::Config(format!("invalid TOML config: {error}")))?;
        config.validate()?;
        Ok(config)
    }

    /// The directory the rest of the state lives in: the index's.
    /// A configuration with every default, keeping its state in `state_dir`.
    pub fn in_state_dir(state_dir: &Path) -> Self {
        Self {
            listen_addr: default_listen_addr(),
            index_db_path: state_dir.join("index.turso"),
            vault_path: None,
            raw_archive_path: None,
            owner_token: None,
            owner_names: Vec::new(),
            committer_name: default_committer_name(),
            committer_email: default_committer_email(),
            llm: LlmConfig::default(),
            ingest: IngestSettings::default(),
            notify: NotifyConfig::default(),
        }
    }

    pub fn state_dir(&self) -> PathBuf {
        self.index_db_path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_default()
    }

    pub fn vault(&self) -> PathBuf {
        self.vault_path
            .clone()
            .unwrap_or_else(|| self.state_dir().join("vault"))
    }

    pub fn validate(&self) -> Result<(), ServerError> {
        if let Some(notify_db_path) = &self.notify.db_path
            && notify_db_path == &self.index_db_path
        {
            return Err(ServerError::Config(
                "`notify.db_path` must be its own file, apart from the index".to_owned(),
            ));
        }
        if self.notify.tick_seconds == 0 {
            return Err(ServerError::Config(
                "`notify.tick_seconds` must be at least 1".to_owned(),
            ));
        }
        let channel_names: BTreeSet<&str> = self
            .notify
            .channels
            .iter()
            .map(|channel| channel.name.as_str())
            .collect();
        if let Some(preference) = &self.notify.preference
            && let Some(unknown) = preference
                .channels
                .iter()
                .find(|name| !channel_names.contains(name.as_str()))
        {
            return Err(ServerError::Config(format!(
                "the notification preference names unknown channel `{unknown}`"
            )));
        }
        let vault = self.vault();
        if let Some(notify_db_path) = &self.notify.db_path
            && notify_db_path.starts_with(&vault)
        {
            return Err(ServerError::Config(
                "`notify.db_path` must be outside the vault".to_owned(),
            ));
        }
        if let Some(raw_archive_path) = &self.raw_archive_path
            && raw_archive_path.starts_with(&vault)
        {
            return Err(ServerError::Config(
                "`raw_archive_path` must be outside the vault, or raw sources would be committed"
                    .to_owned(),
            ));
        }
        Ok(())
    }

    pub fn committer(&self) -> Committer {
        Committer {
            name: self.committer_name.clone(),
            email: self.committer_email.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const INGESTION_TOML: &str = r#"
index_db_path = "/var/lib/mnemosyne/index.turso"
raw_archive_path = "/var/lib/mnemosyne/raw"
owner_names = ["Khachatur", "Khach"]

[llm.providers.anthropic]
kind = "anthropic"
api_key_file = "/run/secrets/anthropic"

[llm.providers.ollama]
kind = "openai-compatible"
base_url = "http://127.0.0.1:11434/v1"

[llm.tasks.extract]
provider = "anthropic"
model = "claude-opus-5-5"
effort = "medium"

[llm.tasks.embed]
provider = "ollama"
model = "nomic-embed-text"

[ingest]
duplicate_similarity = 0.93
"#;

    #[test]
    fn parses_ingestion_settings_and_keeps_raw_archive_out_of_the_vault() {
        let parsed = ServerConfig::parse_toml(INGESTION_TOML).unwrap();
        assert_eq!(parsed.owner_names, ["Khachatur", "Khach"]);
        assert_eq!(parsed.vault(), Path::new("/var/lib/mnemosyne/vault"));
        // Saved under an old name: `extract` is `chat`.
        let chat = &parsed.llm.tasks.chat[0];
        assert_eq!(chat.model, "claude-opus-5-5");
        assert_eq!(
            chat.reasoning_effort,
            Some(mnemosyne_llm::ReasoningEffort::Medium)
        );
        assert_eq!(parsed.llm.providers.len(), 2);
        assert!(parsed.llm.providers["anthropic"].option("server_fallbacks"));
        assert_eq!(parsed.ingest.duplicate_similarity.get(), 0.93);
        assert_eq!(parsed.ingest.max_part_chars.get(), 12_000);

        let inside_vault = INGESTION_TOML.replace(
            "raw_archive_path = \"/var/lib/mnemosyne/raw\"",
            "raw_archive_path = \"/var/lib/mnemosyne/vault/raw\"",
        );
        assert!(ServerConfig::parse_toml(&inside_vault).is_err());
        assert!(ServerConfig::parse_toml(&format!("{INGESTION_TOML}\n[[spaces]]\n")).is_err());
    }

    const NOTIFY_TOML: &str = r#"
index_db_path = "/var/lib/mnemosyne/index.turso"

[notify]
db_path = "/var/lib/mnemosyne/notify.turso"
tick_seconds = 120

[[notify.channels]]
name = "journal"
kind = "log"

[notify.preference]
channels = ["journal"]
lead_days = [3, 1]
deliver_at = "08:30"
timezone = "Asia/Yerevan"
"#;

    #[test]
    fn parses_notify_settings_and_checks_channels_and_paths() {
        let parsed = ServerConfig::parse_toml(NOTIFY_TOML).unwrap();
        assert_eq!(parsed.notify.tick_seconds, 120);
        assert_eq!(
            parsed.notify.preference.as_ref().unwrap().lead_days.days(),
            [3, 1]
        );

        let unknown_channel =
            NOTIFY_TOML.replace("channels = [\"journal\"]", "channels = [\"pager\"]");
        assert!(ServerConfig::parse_toml(&unknown_channel).is_err());
        let shared_file = NOTIFY_TOML.replace("notify.turso", "index.turso");
        assert!(ServerConfig::parse_toml(&shared_file).is_err());
        let inside_vault = NOTIFY_TOML.replace(
            "/var/lib/mnemosyne/notify.turso",
            "/var/lib/mnemosyne/vault/notify.turso",
        );
        assert!(ServerConfig::parse_toml(&inside_vault).is_err());
        assert!(
            ServerConfig::parse_toml(
                &NOTIFY_TOML.replace("tick_seconds = 120", "tick_seconds = 0")
            )
            .is_err()
        );
    }
}
