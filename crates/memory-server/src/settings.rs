//! What the service keeps where, and the settings document stored as
//! versioned revisions in `config.turso` and changed through the admin API.
//!
//! Access (principals, memberships, tokens) is not part of the document: it
//! lives in the policy database, next to the audit log.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use memory_ingest::IngestSettings;
use memory_llm::{LlmConfig, LlmTask};
use memory_notify::{ChannelConfig, DeliverySettings};
use memory_store::Committer;
use serde::{Deserialize, Serialize};

use crate::config::{ServerConfig, SpaceConfig};
use crate::error::ServerError;

/// Name under which a provider's API key is kept in the secret store.
pub fn provider_secret_name(provider: &str) -> String {
    format!("provider:{provider}:api_key")
}

/// Name under which a channel's bearer token is kept in the secret store.
pub fn channel_secret_name(channel: &str) -> String {
    format!("channel:{channel}:bearer_token")
}

/// Files and folders of one service instance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatePaths {
    pub index_db: PathBuf,
    pub policy_db: PathBuf,
    pub config_db: PathBuf,
    pub master_key: PathBuf,
    /// Reminder state; reminders are off without it.
    pub notify_db: Option<PathBuf>,
    /// Raw source archive; `ingest` is unavailable without it.
    pub raw_archive: Option<PathBuf>,
    /// Where a new space's repository goes unless the admin names a path.
    pub spaces_dir: PathBuf,
    /// Receives the first admin's token on first start.
    pub admin_token: PathBuf,
}

impl StatePaths {
    /// Everything under one state directory, such as `/var/lib/memory`.
    pub fn in_directory(root: &Path) -> Self {
        Self {
            index_db: root.join("index.turso"),
            policy_db: root.join("policy.turso"),
            config_db: root.join("config.turso"),
            master_key: root.join("master.key"),
            notify_db: Some(root.join("notify.turso")),
            raw_archive: Some(root.join("raw")),
            spaces_dir: root.join("spaces"),
            admin_token: root.join("admin.token"),
        }
    }

    /// Paths for a [`ServerConfig`]: its own files, with the configuration
    /// database and master key next to the policy database.
    pub fn for_server_config(config: &ServerConfig) -> Self {
        let state_dir = config
            .policy_db_path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_default();
        Self {
            index_db: config.index_db_path.clone(),
            policy_db: config.policy_db_path.clone(),
            config_db: state_dir.join("config.turso"),
            master_key: state_dir.join("master.key"),
            notify_db: config.notify.db_path.clone(),
            raw_archive: config.raw_archive_path.clone(),
            spaces_dir: state_dir.join("spaces"),
            admin_token: state_dir.join("admin.token"),
        }
    }

    /// State that must never end up inside a space repository.
    fn protected(&self) -> Vec<&Path> {
        let mut paths = vec![
            self.index_db.as_path(),
            self.policy_db.as_path(),
            self.config_db.as_path(),
            self.master_key.as_path(),
            self.admin_token.as_path(),
        ];
        paths.extend(self.notify_db.as_deref());
        paths.extend(self.raw_archive.as_deref());
        paths
    }
}

fn default_committer_name() -> String {
    "memory-service".to_owned()
}

fn default_committer_email() -> String {
    "memory@localhost".to_owned()
}

fn default_tick_seconds() -> u64 {
    300
}

fn default_max_attempts() -> u32 {
    5
}

fn default_max_delivery_age_hours() -> u32 {
    24
}

/// Reminder scheduling and delivery channels.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReminderSettings {
    #[serde(default = "default_tick_seconds")]
    pub tick_seconds: u64,
    #[serde(default = "default_max_attempts")]
    pub max_attempts: u32,
    #[serde(default = "default_max_delivery_age_hours")]
    pub max_delivery_age_hours: u32,
    #[serde(default)]
    pub channels: Vec<ChannelConfig>,
}

impl Default for ReminderSettings {
    fn default() -> Self {
        Self {
            tick_seconds: default_tick_seconds(),
            max_attempts: default_max_attempts(),
            max_delivery_age_hours: default_max_delivery_age_hours(),
            channels: Vec::new(),
        }
    }
}

impl ReminderSettings {
    pub fn delivery_settings(&self) -> DeliverySettings {
        DeliverySettings {
            max_attempts: self.max_attempts,
            max_delivery_age_hours: self.max_delivery_age_hours,
        }
    }
}

/// The stored configuration document. Secrets are not in it: providers and
/// channels pick theirs up from the secret store by name.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServiceSettings {
    #[serde(default = "default_committer_name")]
    pub committer_name: String,
    #[serde(default = "default_committer_email")]
    pub committer_email: String,
    #[serde(default)]
    pub spaces: Vec<SpaceConfig>,
    #[serde(default)]
    pub llm: LlmConfig,
    #[serde(default)]
    pub ingest: IngestSettings,
    #[serde(default)]
    pub reminders: ReminderSettings,
}

impl Default for ServiceSettings {
    fn default() -> Self {
        Self {
            committer_name: default_committer_name(),
            committer_email: default_committer_email(),
            spaces: Vec::new(),
            llm: LlmConfig::default(),
            ingest: IngestSettings::default(),
            reminders: ReminderSettings::default(),
        }
    }
}

impl ServiceSettings {
    /// The settings part of a [`ServerConfig`] (everything but paths and access).
    pub fn from_server_config(config: &ServerConfig) -> Self {
        Self {
            committer_name: config.committer_name.clone(),
            committer_email: config.committer_email.clone(),
            spaces: config.spaces.clone(),
            llm: config.llm.clone(),
            ingest: config.ingest.clone(),
            reminders: ReminderSettings {
                tick_seconds: config.notify.tick_seconds,
                max_attempts: config.notify.max_attempts,
                max_delivery_age_hours: config.notify.max_delivery_age_hours,
                channels: config.notify.channels.clone(),
            },
        }
    }

    pub fn committer(&self) -> Committer {
        Committer {
            name: self.committer_name.clone(),
            email: self.committer_email.clone(),
        }
    }

    pub fn space(&self, space_id: &str) -> Option<&SpaceConfig> {
        self.spaces
            .iter()
            .find(|space| space.id.as_str() == space_id)
    }

    /// A copy with stored secrets filled in, for building models and channels.
    pub fn with_secrets(&self, secrets: &BTreeMap<String, String>) -> Self {
        let mut resolved = self.clone();
        for (name, provider) in &mut resolved.llm.providers {
            provider.api_key = secrets.get(&provider_secret_name(name)).cloned();
        }
        for channel in &mut resolved.reminders.channels {
            channel.bearer_token = secrets.get(&channel_secret_name(&channel.name)).cloned();
        }
        resolved
    }

    /// Checks what serde cannot: unique names, routes naming known
    /// providers, and space repositories clear of each other and of state.
    pub fn validate(&self, paths: &StatePaths) -> Result<(), ServerError> {
        let invalid = |message: String| Err(ServerError::BadRequest(message));
        if self.committer_name.trim().is_empty() || self.committer_email.trim().is_empty() {
            return invalid("the git committer needs a name and an email".to_owned());
        }
        if self.reminders.tick_seconds == 0 {
            return invalid("reminder `tick_seconds` must be at least 1".to_owned());
        }
        if self.reminders.max_attempts == 0 {
            return invalid("reminder `max_attempts` must be at least 1".to_owned());
        }

        let mut space_ids = BTreeSet::new();
        for space in &self.spaces {
            if !space_ids.insert(space.id.as_str()) {
                return invalid(format!("space `{}` is defined twice", space.id));
            }
            if !space.path.is_absolute() {
                return invalid(format!(
                    "space `{}`: the repository path must be absolute",
                    space.id
                ));
            }
            for protected in paths.protected() {
                if protected.starts_with(&space.path) || space.path.starts_with(protected) {
                    return invalid(format!(
                        "space `{}`: `{}` overlaps the service's own state at `{}`",
                        space.id,
                        space.path.display(),
                        protected.display()
                    ));
                }
            }
            for other in &self.spaces {
                if other.id != space.id && other.path.starts_with(&space.path) {
                    return invalid(format!("spaces `{}` and `{}` overlap", space.id, other.id));
                }
            }
        }

        for task in LlmTask::ALL {
            if let Some(route) = self.llm.tasks.get(task)
                && !self.llm.providers.contains_key(&route.provider)
            {
                return invalid(format!(
                    "task `{task}` uses provider `{}`, which is not defined",
                    route.provider
                ));
            }
        }

        let mut channel_names = BTreeSet::new();
        for channel in &self.reminders.channels {
            let name = channel.name.as_str();
            if name.trim().is_empty() || name.trim() != name {
                return invalid("channel names cannot be empty or padded".to_owned());
            }
            if !channel_names.insert(name) {
                return invalid(format!("channel `{name}` is defined twice"));
            }
        }
        Ok(())
    }
}
