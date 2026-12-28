use std::collections::BTreeSet;
use std::fs;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use mnemosyne_ingest::IngestSettings;
use mnemosyne_llm::LlmConfig;
use mnemosyne_notify::NotifyConfig;
use serde::{Deserialize, Serialize};

use crate::error::ServerError;

fn default_listen_addr() -> SocketAddr {
    "127.0.0.1:8080"
        .parse()
        .expect("valid loopback socket address")
}

/// A whole service described in one TOML document: a seed for tests and
/// embedding. A running server keeps its configuration in the database and
/// changes it only through the admin API.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServerConfig {
    #[serde(default = "default_listen_addr")]
    pub listen_addr: SocketAddr,
    /// The canonical memory database (`memory.turso`); the rest of the state lives next to it.
    pub memory_db_path: PathBuf,
    /// Content-addressed archive of raw sources.
    #[serde(default)]
    pub raw_archive_path: Option<PathBuf>,
    /// The owner token, written to `admin.token` (tests and embedding);
    /// a fresh one is generated when not given.
    #[serde(default)]
    pub owner_token: Option<String>,
    /// Names the owner goes by in sources, used to attribute statements.
    #[serde(default)]
    pub owner_names: Vec<String>,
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

    /// A configuration with every default, keeping its state in `state_dir`.
    pub fn in_state_dir(state_dir: &Path) -> Self {
        Self {
            listen_addr: default_listen_addr(),
            memory_db_path: state_dir.join("memory.turso"),
            raw_archive_path: None,
            owner_token: None,
            owner_names: Vec::new(),
            llm: LlmConfig::default(),
            ingest: IngestSettings::default(),
            notify: NotifyConfig::default(),
        }
    }

    pub fn state_dir(&self) -> PathBuf {
        self.memory_db_path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_default()
    }

    pub fn validate(&self) -> Result<(), ServerError> {
        if let Some(notify_db_path) = &self.notify.db_path
            && notify_db_path == &self.memory_db_path
        {
            return Err(ServerError::Config(
                "`notify.db_path` must be its own file, apart from `memory.turso`".to_owned(),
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
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const INGESTION_TOML: &str = r#"
memory_db_path = "/var/lib/mnemosyne/memory.turso"
raw_archive_path = "/var/lib/mnemosyne/raw"
owner_names = ["Khachatur", "Khach"]

[llm.providers.anthropic]
kind = "anthropic"
api_key_file = "/run/secrets/anthropic"

[llm.providers.ollama]
kind = "openai-compatible"
base_url = "http://127.0.0.1:11434/v1"

[llm.tasks.capture]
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
    fn parses_ingestion_settings() {
        let parsed = ServerConfig::parse_toml(INGESTION_TOML).unwrap();
        assert_eq!(parsed.owner_names, ["Khachatur", "Khach"]);
        let capture = &parsed.llm.tasks.capture[0];
        assert_eq!(capture.model, "claude-opus-5-5");
        assert_eq!(
            capture.reasoning_effort,
            Some(mnemosyne_llm::ReasoningEffort::Medium)
        );
        assert_eq!(parsed.llm.providers.len(), 2);
        assert!(parsed.llm.providers["anthropic"].option("server_fallbacks"));
        assert_eq!(parsed.ingest.duplicate_similarity.get(), 0.93);
        assert_eq!(parsed.ingest.max_part_chars.get(), 12_000);

        assert!(ServerConfig::parse_toml(&format!("{INGESTION_TOML}\n[[spaces]]\n")).is_err());
    }

    const NOTIFY_TOML: &str = r#"
memory_db_path = "/var/lib/mnemosyne/memory.turso"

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
        let shared_file = NOTIFY_TOML.replace("notify.turso", "memory.turso");
        assert!(ServerConfig::parse_toml(&shared_file).is_err());
        assert!(
            ServerConfig::parse_toml(
                &NOTIFY_TOML.replace("tick_seconds = 120", "tick_seconds = 0")
            )
            .is_err()
        );
    }
}
