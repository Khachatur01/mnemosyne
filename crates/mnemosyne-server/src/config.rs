use std::collections::BTreeSet;
use std::fs;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use mnemosyne_core::SpaceId;
use mnemosyne_ingest::IngestSettings;
use mnemosyne_llm::LlmConfig;
use mnemosyne_notify::NotifyConfig;
use mnemosyne_policy::{NewToken, Operation, Principal, PrincipalKind, SpaceRole};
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

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServerConfig {
    #[serde(default = "default_listen_addr")]
    pub listen_addr: SocketAddr,
    pub index_db_path: PathBuf,
    pub policy_db_path: PathBuf,
    /// Content-addressed archive of raw sources, outside every space repository.
    /// Required for `ingest`.
    #[serde(default)]
    pub raw_archive_path: Option<PathBuf>,
    #[serde(default = "default_committer_name")]
    pub committer_name: String,
    #[serde(default = "default_committer_email")]
    pub committer_email: String,
    #[serde(default)]
    pub spaces: Vec<SpaceConfig>,
    #[serde(default)]
    pub principals: Vec<PrincipalConfig>,
    #[serde(default)]
    pub memberships: Vec<MembershipConfig>,
    #[serde(default)]
    pub tokens: Vec<TokenConfig>,
    #[serde(default)]
    pub llm: LlmConfig,
    #[serde(default)]
    pub ingest: IngestSettings,
    #[serde(default)]
    pub notify: NotifyConfig,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpaceConfig {
    pub id: SpaceId,
    pub path: PathBuf,
    /// The space's text reaches only the `private_chat` and `private_embed`
    /// model routes (typically local models). Read from `sensitive` too, its
    /// earlier name.
    #[serde(default, alias = "sensitive")]
    pub private: bool,
    /// Names the owner goes by in sources, used to attribute statements.
    #[serde(default)]
    pub owner_names: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PrincipalConfig {
    pub id: String,
    pub display_name: String,
    pub kind: PrincipalKind,
}

impl PrincipalConfig {
    pub fn to_principal(&self) -> Principal {
        Principal::new(&self.id, &self.display_name, self.kind)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MembershipConfig {
    pub space: SpaceId,
    pub principal: String,
    pub role: SpaceRole,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TokenConfig {
    pub id: String,
    pub principal: String,
    #[serde(default)]
    pub description: Option<String>,
    /// Precomputed 64-char SHA-256 hex digest (preferred for declarative Nix configs).
    #[serde(default)]
    pub token_hash: Option<String>,
    /// File containing the raw bearer secret (preferred for sops-nix / agenix secrets).
    #[serde(default)]
    pub token_file: Option<PathBuf>,
    /// Inline raw bearer secret (intended only for local development and tests).
    #[serde(default)]
    pub raw_token: Option<String>,
    pub spaces: BTreeSet<SpaceId>,
    pub operations: BTreeSet<Operation>,
}

impl TokenConfig {
    pub fn resolve_new_token(&self) -> Result<NewToken, ServerError> {
        let provided_sources = usize::from(self.token_hash.is_some())
            + usize::from(self.token_file.is_some())
            + usize::from(self.raw_token.is_some());
        if provided_sources != 1 {
            return Err(ServerError::Config(format!(
                "token `{}` must specify exactly one of `token_hash`, `token_file`, or `raw_token`",
                self.id
            )));
        }

        let mut token = if let Some(hash) = &self.token_hash {
            NewToken::from_token_hash(
                &self.id,
                hash,
                &self.principal,
                self.spaces.clone(),
                self.operations.clone(),
            )?
        } else if let Some(file_path) = &self.token_file {
            let secret = fs::read_to_string(file_path).map_err(|error| {
                ServerError::Config(format!(
                    "failed to read token_file `{}` for token `{}`: {error}",
                    file_path.display(),
                    self.id
                ))
            })?;
            NewToken::from_raw_secret(
                &self.id,
                secret.trim(),
                &self.principal,
                self.spaces.clone(),
                self.operations.clone(),
            )?
        } else if let Some(secret) = &self.raw_token {
            NewToken::from_raw_secret(
                &self.id,
                secret,
                &self.principal,
                self.spaces.clone(),
                self.operations.clone(),
            )?
        } else {
            unreachable!("checked provided_sources == 1 above");
        };

        if let Some(description) = &self.description {
            token = token.with_description(description.clone());
        }
        Ok(token)
    }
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

    pub fn validate(&self) -> Result<(), ServerError> {
        if self.index_db_path == self.policy_db_path {
            return Err(ServerError::Config(
                "`index_db_path` and `policy_db_path` must be distinct files so the index remains independently disposable".to_owned(),
            ));
        }
        if let Some(notify_db_path) = &self.notify.db_path
            && (notify_db_path == &self.index_db_path || notify_db_path == &self.policy_db_path)
        {
            return Err(ServerError::Config(
                "`notify.db_path` must be its own file, apart from the index and policy databases"
                    .to_owned(),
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
        for preference in &self.notify.preferences {
            if let Some(unknown) = preference
                .channels
                .iter()
                .find(|name| !channel_names.contains(name.as_str()))
            {
                return Err(ServerError::Config(format!(
                    "notification preference for `{}` names unknown channel `{unknown}`",
                    preference.principal_id
                )));
            }
        }
        let mut seen_spaces = BTreeSet::new();
        for space in &self.spaces {
            if !seen_spaces.insert(space.id.clone()) {
                return Err(ServerError::Config(format!(
                    "duplicate space id `{}` in configuration",
                    space.id
                )));
            }
            if let Some(notify_db_path) = &self.notify.db_path
                && notify_db_path.starts_with(&space.path)
            {
                return Err(ServerError::Config(format!(
                    "`notify.db_path` must be outside space `{}`",
                    space.id
                )));
            }
            if let Some(raw_archive_path) = &self.raw_archive_path
                && raw_archive_path.starts_with(&space.path)
            {
                return Err(ServerError::Config(format!(
                    "`raw_archive_path` must be outside space `{}`, or raw sources would be committed",
                    space.id
                )));
            }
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

    const SAMPLE_TOML: &str = r#"
listen_addr = "127.0.0.1:9191"
index_db_path = "/var/lib/mnemosyne/index.turso"
policy_db_path = "/var/lib/mnemosyne/policy.turso"

[[spaces]]
id = "private"
path = "/var/lib/mnemosyne/spaces/private"

[[principals]]
id = "alice"
display_name = "Alice"
kind = "user"

[[memberships]]
space = "private"
principal = "alice"
role = "owner"

[[tokens]]
id = "tok-alice"
principal = "alice"
token_hash = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
spaces = ["private"]
operations = ["search", "read", "list_commitments", "write_inbox", "review_inbox"]
"#;

    #[test]
    fn parses_declarative_toml_config_and_resolves_hashed_tokens() {
        let parsed = ServerConfig::parse_toml(SAMPLE_TOML).unwrap();
        assert_eq!(parsed.spaces.len(), 1);
        assert_eq!(parsed.tokens.len(), 1);
        let resolved = parsed.tokens[0].resolve_new_token().unwrap();
        assert_eq!(resolved.token_id, "tok-alice");
        assert_eq!(resolved.allowed_operations.len(), 5);
    }

    #[test]
    fn rejects_shared_index_and_policy_db_or_ambiguous_token_secrets() {
        let same_db = SAMPLE_TOML.replace("policy.turso", "index.turso");
        assert!(ServerConfig::parse_toml(&same_db).is_err());

        let mut bad_token = ServerConfig::parse_toml(SAMPLE_TOML).unwrap();
        bad_token.tokens[0].raw_token = Some("mem_extra_secret_123456".to_owned());
        assert!(bad_token.tokens[0].resolve_new_token().is_err());
    }

    const INGESTION_TOML: &str = r#"
index_db_path = "/var/lib/mnemosyne/index.turso"
policy_db_path = "/var/lib/mnemosyne/policy.turso"
raw_archive_path = "/var/lib/mnemosyne/raw"

[[spaces]]
id = "health"
path = "/var/lib/mnemosyne/spaces/health"
sensitive = true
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

[llm.tasks.sensitive]
provider = "ollama"
model = "qwen3"

[llm.tasks.embed]
provider = "ollama"
model = "nomic-embed-text"

[ingest]
duplicate_similarity = 0.93
"#;

    #[test]
    fn parses_ingestion_settings_and_keeps_raw_archive_out_of_spaces() {
        let parsed = ServerConfig::parse_toml(INGESTION_TOML).unwrap();
        assert!(parsed.spaces[0].private);
        assert_eq!(parsed.spaces[0].owner_names, ["Khachatur", "Khach"]);
        // Saved under the old names: `extract` is `chat`, `sensitive` is `private_chat`.
        let chat = &parsed.llm.tasks.chat[0];
        assert_eq!(chat.model, "claude-opus-5-5");
        assert_eq!(parsed.llm.tasks.private_chat[0].model, "qwen3");
        assert_eq!(
            chat.reasoning_effort,
            Some(mnemosyne_llm::ReasoningEffort::Medium)
        );
        assert_eq!(parsed.llm.providers.len(), 2);
        assert!(parsed.llm.providers["anthropic"].option("server_fallbacks"));
        assert_eq!(parsed.ingest.duplicate_similarity.get(), 0.93);
        assert_eq!(parsed.ingest.max_part_chars.get(), 12_000);

        let inside_space = INGESTION_TOML.replace(
            "raw_archive_path = \"/var/lib/mnemosyne/raw\"",
            "raw_archive_path = \"/var/lib/mnemosyne/spaces/health/raw\"",
        );
        assert!(ServerConfig::parse_toml(&inside_space).is_err());
    }

    const NOTIFY_TOML: &str = r#"
index_db_path = "/var/lib/mnemosyne/index.turso"
policy_db_path = "/var/lib/mnemosyne/policy.turso"

[[spaces]]
id = "private"
path = "/var/lib/mnemosyne/spaces/private"

[notify]
db_path = "/var/lib/mnemosyne/notify.turso"
tick_seconds = 120

[[notify.channels]]
name = "journal"
kind = "log"

[[notify.preferences]]
principal = "alice"
channels = ["journal"]
lead_days = [3, 1]
deliver_at = "08:30"
timezone = "Asia/Yerevan"
"#;

    #[test]
    fn parses_notify_settings_and_checks_channels_and_paths() {
        let parsed = ServerConfig::parse_toml(NOTIFY_TOML).unwrap();
        assert_eq!(parsed.notify.tick_seconds, 120);
        assert_eq!(parsed.notify.preferences[0].principal_id, "alice");
        assert_eq!(parsed.notify.preferences[0].lead_days.days(), [3, 1]);

        let unknown_channel =
            NOTIFY_TOML.replace("channels = [\"journal\"]", "channels = [\"pager\"]");
        assert!(ServerConfig::parse_toml(&unknown_channel).is_err());
        let shared_file = NOTIFY_TOML.replace("notify.turso", "policy.turso");
        assert!(ServerConfig::parse_toml(&shared_file).is_err());
        let inside_space = NOTIFY_TOML.replace(
            "/var/lib/mnemosyne/notify.turso",
            "/var/lib/mnemosyne/spaces/private/notify.turso",
        );
        assert!(ServerConfig::parse_toml(&inside_space).is_err());
        assert!(
            ServerConfig::parse_toml(
                &NOTIFY_TOML.replace("tick_seconds = 120", "tick_seconds = 0")
            )
            .is_err()
        );
    }
}
