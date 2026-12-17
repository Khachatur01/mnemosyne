//! What the service keeps where, and the settings document stored as
//! versioned revisions in `config.turso` and changed through the admin API.
//!
//! Access is not part of the document: one owner token, in `admin.token`,
//! may do everything.

use std::collections::{BTreeMap, BTreeSet};
use std::num::{NonZeroU32, NonZeroU64};
use std::path::{Path, PathBuf};

use mnemosyne_core::{
    CheckedValueError, EmailAddress, EntryType, Line, RESERVED_TYPE_NAMES, StoredEntryType,
    seed_types,
};
use mnemosyne_ingest::IngestSettings;
use mnemosyne_llm::{LlmConfig, LlmTask, check_provider, check_route};
use mnemosyne_notify::{ChannelConfig, DeliverySettings};
use mnemosyne_store::Committer;
use serde::{Deserialize, Serialize};
use serde_json::Value;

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
    pub index_db: PathBuf,
    pub config_db: PathBuf,
    pub master_key: PathBuf,
    /// Reminder state; reminders are off without it.
    pub notify_db: Option<PathBuf>,
    /// Raw source archive; `ingest` is unavailable without it.
    pub raw_archive: Option<PathBuf>,
    /// The ingest queue: sources waiting for extraction.
    pub jobs_db: PathBuf,
    /// The knowledge vault: one git repository of OKF entries.
    pub vault: PathBuf,
    /// The owner token, written on first start; every client uses it.
    pub admin_token: PathBuf,
}

impl StatePaths {
    /// Everything under one state directory, such as `/var/lib/mnemosyne`.
    pub fn in_directory(root: &Path) -> Self {
        Self {
            root: root.to_path_buf(),
            index_db: root.join("index.turso"),
            config_db: root.join("config.turso"),
            master_key: root.join("master.key"),
            notify_db: Some(root.join("notify.turso")),
            raw_archive: Some(root.join("raw")),
            jobs_db: root.join("jobs.turso"),
            vault: root.join("vault"),
            admin_token: root.join("admin.token"),
        }
    }

    /// Paths for a [`ServerConfig`]: its own files, with the rest next to
    /// the index.
    pub fn for_server_config(config: &ServerConfig) -> Self {
        let state_dir = config.state_dir();
        Self {
            root: state_dir.clone(),
            index_db: config.index_db_path.clone(),
            config_db: state_dir.join("config.turso"),
            master_key: state_dir.join("master.key"),
            notify_db: config.notify.db_path.clone(),
            raw_archive: config.raw_archive_path.clone(),
            jobs_db: state_dir.join("jobs.turso"),
            vault: config.vault(),
            admin_token: state_dir.join("admin.token"),
        }
    }

    /// Where an earlier build kept one repository per space.
    pub fn retired_spaces_dir(&self) -> PathBuf {
        self.root.join("spaces")
    }

    /// State that must never end up inside the vault.
    fn protected(&self) -> Vec<&Path> {
        let mut paths = vec![
            self.index_db.as_path(),
            self.config_db.as_path(),
            self.master_key.as_path(),
            self.admin_token.as_path(),
            self.jobs_db.as_path(),
        ];
        paths.extend(self.notify_db.as_deref());
        paths.extend(self.raw_archive.as_deref());
        paths
    }
}

fn default_committer_name() -> Line {
    Line::new("mnemosyne").expect("valid name")
}

fn default_committer_email() -> EmailAddress {
    EmailAddress::new("mnemosyne@localhost").expect("valid email")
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

/// Reminder scheduling and delivery channels.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReminderSettings {
    #[serde(default = "default_tick_seconds")]
    pub tick_seconds: NonZeroU64,
    #[serde(default = "default_max_attempts")]
    pub max_attempts: NonZeroU32,
    #[serde(default = "default_max_delivery_age_hours")]
    pub max_delivery_age_hours: NonZeroU32,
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
            max_attempts: self.max_attempts.get(),
            max_delivery_age_hours: self.max_delivery_age_hours.get(),
        }
    }
}

/// The stored configuration document. Secrets are not in it: providers and
/// channels pick theirs up from the secret store by name.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(try_from = "StoredSettings")]
pub struct ServiceSettings {
    #[serde(default = "default_committer_name")]
    pub committer_name: Line,
    #[serde(default = "default_committer_email")]
    pub committer_email: EmailAddress,
    /// Names the owner goes by in sources, used to attribute statements.
    #[serde(default)]
    pub owner_names: Vec<String>,
    /// The owner's own instructions to the models.
    #[serde(default)]
    pub instructions: ModelInstructions,
    /// Every entry type on offer, in order.
    #[serde(rename = "types")]
    pub entry_types: Vec<EntryType>,
    #[serde(default)]
    pub llm: LlmConfig,
    #[serde(default)]
    pub ingest: IngestSettings,
    #[serde(default)]
    pub reminders: ReminderSettings,
}

/// The owner's own instructions, added after the built-in prompts' rules.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelInstructions {
    /// For the assistant's conversations.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assistant: Option<String>,
    /// For extraction from ingested sources.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extraction: Option<String>,
}

/// The stored document as read. Revisions before entry types became data
/// have no `types`, only the custom ones under `entry_types`; they get the
/// seed types followed by those. Revisions from before the single vault
/// list `spaces`; their owner names are kept.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredSettings {
    #[serde(default = "default_committer_name")]
    committer_name: Line,
    #[serde(default = "default_committer_email")]
    committer_email: EmailAddress,
    #[serde(default)]
    owner_names: Vec<String>,
    #[serde(default)]
    instructions: ModelInstructions,
    #[serde(default, rename = "spaces")]
    earlier_spaces: Vec<EarlierSpace>,
    types: Option<Vec<StoredEntryType>>,
    #[serde(default, rename = "entry_types")]
    earlier_custom_types: Vec<StoredEntryType>,
    #[serde(default)]
    llm: Value,
    #[serde(default)]
    ingest: IngestSettings,
    #[serde(default)]
    reminders: ReminderSettings,
}

/// A space as earlier revisions stored it; only its owner names matter now.
#[derive(Deserialize)]
struct EarlierSpace {
    #[serde(default)]
    owner_names: Vec<String>,
}

impl TryFrom<StoredSettings> for ServiceSettings {
    type Error = String;

    fn try_from(stored: StoredSettings) -> Result<Self, Self::Error> {
        let entry_types = match stored.types {
            Some(types) => types.into_iter().map(EntryType::from).collect(),
            None => {
                let mut types = seed_types();
                for custom_type in stored.earlier_custom_types.into_iter().map(EntryType::from) {
                    if !types.iter().any(|seed| seed.name == custom_type.name) {
                        types.push(custom_type);
                    }
                }
                types
            }
        };
        let llm = match without_retired_providers(stored.llm) {
            Value::Null => LlmConfig::default(),
            llm => serde_json::from_value(llm).map_err(|error| format!("llm: {error}"))?,
        };
        let mut owner_names = stored.owner_names;
        for space in stored.earlier_spaces {
            for name in space.owner_names {
                if !owner_names.contains(&name) {
                    owner_names.push(name);
                }
            }
        }
        Ok(Self {
            committer_name: stored.committer_name,
            committer_email: stored.committer_email,
            owner_names,
            instructions: stored.instructions,
            entry_types,
            llm,
            ingest: stored.ingest,
            reminders: stored.reminders,
        })
    }
}

/// Adapters earlier builds offered and this one does not.
const RETIRED_ADAPTERS: [&str; 1] = ["hashing"];

/// Leaves out providers of retired adapters, and the routes to them, so an
/// earlier revision still reads; those tasks are unrouted from then on.
fn without_retired_providers(mut llm: Value) -> Value {
    let mut retired = Vec::new();
    if let Some(providers) = llm.get_mut("providers").and_then(Value::as_object_mut) {
        providers.retain(|name, provider| {
            let adapter = provider
                .get("adapter")
                .or_else(|| provider.get("kind"))
                .and_then(Value::as_str);
            let keep = !adapter.is_some_and(|adapter| RETIRED_ADAPTERS.contains(&adapter));
            if !keep {
                retired.push(name.clone());
            }
            keep
        });
    }
    if let Some(tasks) = llm.get_mut("tasks").and_then(Value::as_object_mut) {
        tasks.retain(|_, route| {
            !route
                .get("provider")
                .and_then(Value::as_str)
                .is_some_and(|provider| retired.iter().any(|name| name == provider))
        });
    }
    llm
}

impl Default for ServiceSettings {
    fn default() -> Self {
        Self {
            committer_name: default_committer_name(),
            committer_email: default_committer_email(),
            owner_names: Vec::new(),
            instructions: ModelInstructions::default(),
            entry_types: seed_types(),
            llm: LlmConfig::default(),
            ingest: IngestSettings::default(),
            reminders: ReminderSettings::default(),
        }
    }
}

impl ServiceSettings {
    /// The settings part of a [`ServerConfig`] (everything but paths and the token).
    pub fn from_server_config(config: &ServerConfig) -> Result<Self, ServerError> {
        let checked = |what: &str, error: CheckedValueError| {
            ServerError::Config(format!("configuration `{what}`: {error}"))
        };
        let non_zero =
            |what: &str| ServerError::Config(format!("configuration `{what}` must be at least 1"));
        Ok(Self {
            committer_name: Line::new(&config.committer_name)
                .map_err(|error| checked("committer_name", error))?,
            committer_email: EmailAddress::new(&config.committer_email)
                .map_err(|error| checked("committer_email", error))?,
            owner_names: config.owner_names.clone(),
            instructions: ModelInstructions::default(),
            entry_types: seed_types(),
            llm: config.llm.clone(),
            ingest: config.ingest.clone(),
            reminders: ReminderSettings {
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

    pub fn committer(&self) -> Committer {
        Committer {
            name: self.committer_name.to_string(),
            email: self.committer_email.as_str().to_owned(),
        }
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
    /// providers, and the vault clear of the service's own state.
    pub fn validate(&self, paths: &StatePaths) -> Result<(), ServerError> {
        let invalid = |message: String| Err(ServerError::BadRequest(message));
        if self.entry_types.is_empty() {
            return invalid("keep at least one entry type".to_owned());
        }
        let mut type_names = BTreeSet::new();
        for entry_type in &self.entry_types {
            if !type_names.insert(entry_type.name.as_str()) {
                return invalid(format!("entry type `{}` is defined twice", entry_type.name));
            }
            // Stored settings are read leniently; a reserved name is
            // refused here, before it is used.
            if RESERVED_TYPE_NAMES.contains(&entry_type.name.as_str()) {
                return invalid(format!(
                    "`{}` is the service's own type name; rename that type",
                    entry_type.name
                ));
            }
        }

        for protected in paths.protected() {
            if protected.starts_with(&paths.vault) || paths.vault.starts_with(protected) {
                return invalid(format!(
                    "the vault `{}` overlaps the service's own state at `{}`",
                    paths.vault.display(),
                    protected.display()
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
    fn earlier_revisions_get_the_seed_types_and_keep_their_own() {
        let earlier: ServiceSettings = serde_json::from_value(json!({
            "entry_types": [{ "name": "howto", "folder": "howtos", "description": "Steps" }]
        }))
        .unwrap();
        let names = type_names(&earlier);
        assert_eq!(names.len(), 11);
        assert_eq!(names[0], "commitment");
        assert_eq!(names[10], "howto");

        // Stored again, the document has the whole list and reads back as is.
        let stored = serde_json::to_value(&earlier).unwrap();
        assert!(stored.get("entry_types").is_none());
        let again: ServiceSettings = serde_json::from_value(stored).unwrap();
        assert_eq!(type_names(&again), names);

        let trimmed: ServiceSettings = serde_json::from_value(json!({
            "types": [{ "name": "note", "folder": "notes", "description": "Anything" }]
        }))
        .unwrap();
        assert_eq!(type_names(&trimmed), ["note"]);
        assert!(serde_json::from_value::<ServiceSettings>(json!({ "surprise": 1 })).is_err());
    }

    #[test]
    fn providers_of_retired_adapters_are_left_out_with_their_routes() {
        let earlier: ServiceSettings = serde_json::from_value(json!({
            "llm": {
                "providers": {
                    "offline": { "kind": "hashing" },
                    "local": { "adapter": "openai-compatible", "base_url": "http://127.0.0.1:11434/v1" }
                },
                "tasks": {
                    "embed": { "provider": "offline", "model": "hashing" },
                    "extract": { "provider": "local", "model": "qwen3" }
                }
            }
        }))
        .unwrap();
        assert_eq!(earlier.llm.providers.keys().collect::<Vec<_>>(), ["local"]);
        assert!(earlier.llm.tasks.embed.is_none());
        assert_eq!(earlier.llm.tasks.chat[0].model, "qwen3");
    }

    #[test]
    fn earlier_revisions_with_spaces_keep_their_owner_names() {
        let earlier: ServiceSettings = serde_json::from_value(json!({
            "spaces": [
                { "id": "private", "path": "spaces/private", "private": true, "owner_names": ["Khachatur"] },
                { "id": "work", "path": "spaces/work", "owner_names": ["Khach", "Khachatur"] }
            ]
        }))
        .unwrap();
        assert_eq!(earlier.owner_names, ["Khachatur", "Khach"]);
        let stored = serde_json::to_value(&earlier).unwrap();
        assert!(stored.get("spaces").is_none());
    }
}
