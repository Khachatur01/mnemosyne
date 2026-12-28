//! What the service keeps where, and the settings document stored as
//! versioned revisions in `config.turso` and changed through the admin API.
//!
//! Access is not part of the document: one owner token, in `admin.token`,
//! may do everything.

use std::collections::{BTreeMap, BTreeSet};
use std::num::{NonZeroU32, NonZeroU64};
use std::path::{Path, PathBuf};

use mnemosyne_capture::CaptureSettings;
use mnemosyne_core::{EntryType, RESERVED_TYPE_NAMES, seed_types};
use mnemosyne_llm::{LlmConfig, LlmTask, check_provider, check_route};
use mnemosyne_notify::{ChannelConfig, DeliverySettings};
use serde::{Deserialize, Serialize};

use crate::config::ServerConfig;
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
    /// The state directory.
    pub root: PathBuf,
    /// Canonical v2 ACID store (`memory.turso`).
    pub memory_db: PathBuf,
    pub config_db: PathBuf,
    pub master_key: PathBuf,
    /// Content-addressed binary attachments.
    pub attachments_dir: PathBuf,
    /// Immutable raw capture archive.
    pub raw_archive: Option<PathBuf>,
    /// The owner token, written on first start; every client uses it.
    pub admin_token: PathBuf,
}

impl StatePaths {
    /// Everything under one state directory, such as `/var/lib/mnemosyne`.
    pub fn in_directory(root: &Path) -> Self {
        Self {
            root: root.to_path_buf(),
            memory_db: root.join("memory.turso"),
            config_db: root.join("config.turso"),
            master_key: root.join("master.key"),
            attachments_dir: root.join("attachments"),
            raw_archive: Some(root.join("raw")),
            admin_token: root.join("admin.token"),
        }
    }

    /// Paths for a [`ServerConfig`].
    pub fn for_server_config(config: &ServerConfig) -> Self {
        let state_dir = config.state_dir();
        Self {
            root: state_dir.clone(),
            memory_db: config.memory_db_path.clone(),
            config_db: state_dir.join("config.turso"),
            master_key: state_dir.join("master.key"),
            attachments_dir: state_dir.join("attachments"),
            raw_archive: config.raw_archive_path.clone(),
            admin_token: state_dir.join("admin.token"),
        }
    }
}

fn default_tick_seconds() -> NonZeroU64 {
    NonZeroU64::new(300).expect("non-zero")
}

fn default_max_attempts() -> NonZeroU32 {
    NonZeroU32::new(5).expect("non-zero")
}

fn default_max_delivery_age_hours() -> NonZeroU32 {
    NonZeroU32::new(24).expect("non-zero")
}

/// Trigger scheduler timing and delivery channels.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TriggerSettings {
    #[serde(default = "default_tick_seconds")]
    pub tick_seconds: NonZeroU64,
    #[serde(default = "default_max_attempts")]
    pub max_attempts: NonZeroU32,
    #[serde(default = "default_max_delivery_age_hours")]
    pub max_delivery_age_hours: NonZeroU32,
    #[serde(default)]
    pub channels: Vec<ChannelConfig>,
}

impl Default for TriggerSettings {
    fn default() -> Self {
        Self {
            tick_seconds: default_tick_seconds(),
            max_attempts: default_max_attempts(),
            max_delivery_age_hours: default_max_delivery_age_hours(),
            channels: Vec::new(),
        }
    }
}

impl TriggerSettings {
    pub fn delivery_settings(&self) -> DeliverySettings {
        DeliverySettings {
            max_attempts: self.max_attempts.get(),
            max_delivery_age_hours: self.max_delivery_age_hours.get(),
        }
    }
}

/// The stored configuration document. Secrets are not in it: providers and
/// channels pick theirs up from the secret store by name.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServiceSettings {
    /// Names the owner goes by in sources, used to attribute statements.
    #[serde(default)]
    pub owner_names: Vec<String>,
    /// The owner's own instructions to the models.
    #[serde(default)]
    pub instructions: ModelInstructions,
    /// Every entry type on offer, in order.
    #[serde(default = "seed_types", rename = "types")]
    pub entry_types: Vec<EntryType>,
    #[serde(default)]
    pub llm: LlmConfig,
    #[serde(default)]
    pub capture: CaptureSettings,
    #[serde(default)]
    pub triggers: TriggerSettings,
}

/// The owner's own instructions, added after the built-in prompts' rules.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelInstructions {
    /// For the assistant's conversations.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assistant: Option<String>,
    /// For capture & extraction from sources.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capture: Option<String>,
}

impl Default for ServiceSettings {
    fn default() -> Self {
        Self {
            owner_names: Vec::new(),
            instructions: ModelInstructions::default(),
            entry_types: seed_types(),
            llm: LlmConfig::default(),
            capture: CaptureSettings::default(),
            triggers: TriggerSettings::default(),
        }
    }
}

impl ServiceSettings {
    /// The settings part of a [`ServerConfig`].
    pub fn from_server_config(config: &ServerConfig) -> Result<Self, ServerError> {
        let non_zero =
            |what: &str| ServerError::Config(format!("configuration `{what}` must be at least 1"));
        Ok(Self {
            owner_names: config.owner_names.clone(),
            instructions: ModelInstructions::default(),
            entry_types: seed_types(),
            llm: config.llm.clone(),
            capture: config.capture.clone(),
            triggers: TriggerSettings {
                tick_seconds: NonZeroU64::new(config.notify.tick_seconds)
                    .ok_or_else(|| non_zero("notify.tick_seconds"))?,
                max_attempts: NonZeroU32::new(config.notify.max_attempts)
                    .ok_or_else(|| non_zero("notify.max_attempts"))?,
                max_delivery_age_hours: NonZeroU32::new(config.notify.max_delivery_age_hours)
                    .ok_or_else(|| non_zero("notify.max_delivery_age_hours"))?,
                channels: config.notify.channels.clone(),
            },
        })
    }

    /// A copy with stored secrets filled in, for building models and channels.
    pub fn with_secrets(&self, secrets: &BTreeMap<String, String>) -> Self {
        let mut resolved = self.clone();
        for (name, provider) in &mut resolved.llm.providers {
            provider.api_key = secrets.get(&provider_secret_name(name)).cloned();
        }
        for channel in &mut resolved.triggers.channels {
            channel.bearer_token = secrets.get(&channel_secret_name(&channel.name)).cloned();
        }
        resolved
    }

    /// Checks what serde cannot: unique names, routes naming known providers.
    pub fn validate(&self) -> Result<(), ServerError> {
        let invalid = |message: String| Err(ServerError::BadRequest(message));
        if self.entry_types.is_empty() {
            return invalid("keep at least one entry type".to_owned());
        }
        let mut type_names = BTreeSet::new();
        for entry_type in &self.entry_types {
            if !type_names.insert(entry_type.name.as_str()) {
                return invalid(format!("entry type `{}` is defined twice", entry_type.name));
            }
            if RESERVED_TYPE_NAMES.contains(&entry_type.name.as_str()) {
                return invalid(format!(
                    "`{}` is the service's own type name; rename that type",
                    entry_type.name
                ));
            }
        }

        for (name, provider) in &self.llm.providers {
            check_provider(
                provider.adapter.descriptor(),
                provider.base_url.as_deref(),
                false,
                &provider.options,
            )
            .map_err(|reason| ServerError::BadRequest(format!("provider `{name}`: {reason}")))?;
        }
        for task in LlmTask::ALL {
            for route in self.llm.tasks.routes(task) {
                let Some(provider) = self.llm.providers.get(&route.provider) else {
                    return invalid(format!(
                        "task `{task}` uses provider `{}`, which is not defined",
                        route.provider
                    ));
                };
                check_route(task, route, provider).map_err(ServerError::BadRequest)?;
            }
        }

        let mut channel_names = BTreeSet::new();
        for channel in &self.triggers.channels {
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

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn type_names(settings: &ServiceSettings) -> Vec<&str> {
        settings
            .entry_types
            .iter()
            .map(|entry_type| entry_type.name.as_str())
            .collect()
    }

    #[test]
    fn custom_and_seed_entry_types_round_trip() {
        let defaults: ServiceSettings = serde_json::from_value(json!({})).unwrap();
        let names = type_names(&defaults);
        assert_eq!(names.len(), 11);
        assert_eq!(names[0], "person");

        let stored = serde_json::to_value(&defaults).unwrap();
        let again: ServiceSettings = serde_json::from_value(stored).unwrap();
        assert_eq!(type_names(&again), names);

        let trimmed: ServiceSettings = serde_json::from_value(json!({
            "types": [{ "name": "note", "folder": "notes", "description": "Anything" }]
        }))
        .unwrap();
        assert_eq!(type_names(&trimmed), ["note"]);
        assert!(serde_json::from_value::<ServiceSettings>(json!({ "surprise": 1 })).is_err());
        assert!(serde_json::from_value::<ServiceSettings>(json!({ "entry_types": [] })).is_err());
    }
}
