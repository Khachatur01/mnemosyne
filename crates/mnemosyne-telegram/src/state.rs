//! What the bot remembers between runs, in its state directory: its
//! Telegram token, the owner token it reaches the service with and its
//! reminder push secret (all sealed, see [`crate::secrets`]), which chats
//! are paired, pending pairing codes and button actions, the conversation
//! settings, and how far it has read Telegram's updates. One JSON file,
//! readable by the bot's user only, replaced atomically on each change.
//!
//! Files written before stay readable: fields that no longer exist
//! (principal, token id, display name, default space, the space of an
//! action) are ignored, and the owner token each chat used to hold becomes
//! the bot's own.

use std::collections::BTreeMap;
use std::fs;
use std::io::Write as _;
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use chrono::{DateTime, Duration, Utc};
use mnemosyne_core::ClarificationAnswer;
use mnemosyne_llm::TaskRoute;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq as _;

use crate::secrets::Sealer;

/// Button actions kept per chat; older ones expire.
const MAX_PENDING_ACTIONS: usize = 200;
/// How long a pairing code works.
pub const PAIRING_CODE_MINUTES: i64 = 15;
const PAIRING_ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
const PAIRING_DIGITS: usize = 12;
const STATE_FILE: &str = "state.json";
const KEY_FILE: &str = "master.key";

#[derive(Debug, thiserror::Error)]
pub enum StateError {
    #[error("cannot read or write the bot state `{path}`: {source}")]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },

    #[error("the bot state `{path}` is not valid: {source}")]
    Corrupt {
        path: PathBuf,
        source: serde_json::Error,
    },

    #[error("{0}")]
    Secret(String),

    #[error("{0}")]
    Invalid(String),
}

/// What a button press does.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PendingAction {
    Accept {
        inbox_path: String,
    },
    Reject {
        inbox_path: String,
    },
    /// A button from an earlier build (commitments are reminders now); it
    /// stays readable so saved state loads.
    Complete {
        path: String,
    },
    /// Mark a reminder done for good (a deadline is met).
    Finish {
        reminder_id: String,
    },
    /// Cancel a reminder.
    Cancel {
        reminder_id: String,
    },
    /// Bring a sent reminder back in ten minutes.
    Snooze {
        event_id: String,
    },
    /// Mark a sent reminder done.
    Dismiss {
        event_id: String,
    },
    /// Revert an auto-applied ChangeSet.
    ChangeSetRevert {
        changeset_id: String,
    },
    /// Commit a pending_review ChangeSet.
    ChangeSetCommit {
        changeset_id: String,
    },
    /// Reject a pending_review or needs_clarification ChangeSet.
    ChangeSetReject {
        changeset_id: String,
    },
    /// Resolve one clarification question on a ChangeSet.
    ChangeSetResolve {
        changeset_id: String,
        question_id: String,
        answer: ClarificationAnswer,
    },
    /// Mark a unified Trigger done.
    TriggerDone {
        trigger_id: String,
    },
    /// Snooze a unified Trigger.
    TriggerSnooze {
        trigger_id: String,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct PendingEntry {
    id: String,
    action: PendingAction,
}

/// A paired chat.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LinkedChat {
    /// `@username` or the name Telegram gave, for the bot's page.
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub linked_at: Option<DateTime<Utc>>,
    /// The owner token a chat held before the bot had its own; read once.
    #[serde(default, skip_serializing)]
    token: Option<String>,
    #[serde(default)]
    actions: Vec<PendingEntry>,
}

impl LinkedChat {
    pub fn new(label: Option<String>) -> Self {
        Self {
            label,
            linked_at: Some(Utc::now()),
            token: None,
            actions: Vec::new(),
        }
    }
}

/// How the assistant's conversations are kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChatSettings {
    /// Recent messages (the owner's and the answers) sent with each new one.
    pub conversation_turns: usize,
    /// A conversation left alone this long starts over.
    pub idle_hours: u64,
}

impl Default for ChatSettings {
    fn default() -> Self {
        Self {
            conversation_turns: 30,
            idle_hours: 6,
        }
    }
}

impl ChatSettings {
    pub fn check(&self) -> Result<(), StateError> {
        if !(2..=60).contains(&self.conversation_turns) {
            return Err(StateError::Invalid(
                "`conversation_turns` is from 2 to 60".to_owned(),
            ));
        }
        if !(1..=168).contains(&self.idle_hours) {
            return Err(StateError::Invalid(
                "`idle_hours` is from 1 to 168 (a week)".to_owned(),
            ));
        }
        Ok(())
    }
}

/// The longest instructions for the bot's model, as the service allows.
pub const MAX_INSTRUCTION_CHARS: usize = 8000;

/// A model provider of the bot's own; its API key is sealed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredProvider {
    pub adapter: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    #[serde(default)]
    pub allow_sensitive: bool,
    /// Sealed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key: Option<String>,
    /// `None`: wait as long as the model needs.
    #[serde(default)]
    pub timeout_seconds: Option<u64>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub options: BTreeMap<String, bool>,
}

/// A pairing code waiting for `/link`: only its digest is kept.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct PairingCode {
    digest: String,
    expires_at: DateTime<Utc>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct StateData {
    #[serde(default)]
    next_update_id: i64,
    #[serde(default)]
    chats: BTreeMap<i64, LinkedChat>,
    /// Ingest jobs whose result a chat is waiting for.
    #[serde(default)]
    pending_ingests: Vec<PendingIngest>,
    /// Sealed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    telegram_token: Option<String>,
    /// The bot's Telegram name, as Telegram gave it for the token.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    bot_username: Option<String>,
    /// Sealed: the owner token, set when the owner signs in to the bot's page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    server_token: Option<String>,
    /// Sealed: what the service's webhook channel sends as its bearer token.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    push_secret: Option<String>,
    #[serde(default)]
    pairing_codes: Vec<PairingCode>,
    #[serde(default)]
    settings: ChatSettings,
    /// The bot's own model providers and, in fallback order, the models
    /// that answer; none means the service's assistant answers.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    model_providers: BTreeMap<String, StoredProvider>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    model_routes: Vec<TaskRoute>,
    /// The owner's instructions for the bot's own model; none uses the
    /// service's assistant instructions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    instructions: Option<String>,
}

/// A message being read in the background; its chat hears the result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingIngest {
    pub chat_id: i64,
    pub job_id: String,
}

pub struct BotState {
    path: PathBuf,
    sealer: Sealer,
    data: Mutex<StateData>,
}

impl BotState {
    /// Opens the state in `directory`, or starts empty when there is none yet.
    pub fn open(directory: &Path) -> Result<Self, StateError> {
        fs::create_dir_all(directory).map_err(|source| StateError::Io {
            path: directory.to_owned(),
            source,
        })?;
        let path = directory.join(STATE_FILE);
        let sealer = Sealer::load_or_create(&directory.join(KEY_FILE))?;
        let mut data: StateData = match fs::read_to_string(&path) {
            Ok(text) => serde_json::from_str(&text).map_err(|source| StateError::Corrupt {
                path: path.clone(),
                source,
            })?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => StateData::default(),
            Err(source) => {
                return Err(StateError::Io {
                    path: path.clone(),
                    source,
                });
            }
        };
        // Chats linked before each held the owner token; it becomes the bot's.
        let legacy_token = data
            .chats
            .values_mut()
            .filter_map(|chat| chat.token.take())
            .next_back();
        let state = Self {
            path,
            sealer,
            data: Mutex::new(StateData::default()),
        };
        if let Some(token) = legacy_token
            && data.server_token.is_none()
        {
            data.server_token = Some(state.sealer.seal(&token));
            state.save(&data)?;
        }
        *state.lock() = data;
        Ok(state)
    }

    pub fn next_update_id(&self) -> i64 {
        self.lock().next_update_id
    }

    pub fn set_next_update_id(&self, next_update_id: i64) -> Result<(), StateError> {
        let mut data = self.lock();
        data.next_update_id = next_update_id;
        self.save(&data)
    }

    /// The bot's Telegram token, if it has one.
    pub fn telegram_token(&self) -> Result<Option<String>, StateError> {
        let sealed = self.lock().telegram_token.clone();
        sealed.map(|sealed| self.sealer.open(&sealed)).transpose()
    }

    pub fn bot_username(&self) -> Option<String> {
        self.lock().bot_username.clone()
    }

    /// Sets the Telegram token and the bot's name. Another bot has other
    /// updates, so reading starts over.
    pub fn set_telegram_token(
        &self,
        token: &str,
        username: Option<String>,
    ) -> Result<(), StateError> {
        let mut data = self.lock();
        data.telegram_token = Some(self.sealer.seal(token));
        data.bot_username = username;
        data.next_update_id = 0;
        self.save(&data)
    }

    /// Notes the bot's name once Telegram has told it.
    pub fn set_bot_username(&self, username: Option<String>) -> Result<(), StateError> {
        let mut data = self.lock();
        if data.bot_username == username {
            return Ok(());
        }
        data.bot_username = username;
        self.save(&data)
    }

    pub fn clear_telegram_token(&self) -> Result<(), StateError> {
        let mut data = self.lock();
        data.telegram_token = None;
        data.bot_username = None;
        data.next_update_id = 0;
        self.save(&data)
    }

    /// The owner token the bot reaches the service with.
    pub fn server_token(&self) -> Result<Option<String>, StateError> {
        let sealed = self.lock().server_token.clone();
        sealed.map(|sealed| self.sealer.open(&sealed)).transpose()
    }

    pub fn set_server_token(&self, token: &str) -> Result<(), StateError> {
        let mut data = self.lock();
        data.server_token = Some(self.sealer.seal(token));
        self.save(&data)
    }

    /// Whether `token` is the one the bot holds, compared in constant time.
    pub fn is_server_token(&self, token: &str) -> bool {
        matches!(self.server_token(), Ok(Some(held)) if bool::from(held.as_bytes().ct_eq(token.as_bytes())))
    }

    /// The push secret, made on first use.
    pub fn push_secret(&self) -> Result<String, StateError> {
        let mut data = self.lock();
        if let Some(sealed) = &data.push_secret {
            return self.sealer.open(sealed);
        }
        let mut bytes = [0u8; 32];
        getrandom::fill(&mut bytes).expect("the system has a source of randomness");
        let secret: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
        data.push_secret = Some(self.sealer.seal(&secret));
        self.save(&data)?;
        Ok(secret)
    }

    /// Takes over secrets the deployment still passes when the bot has none
    /// of its own yet: the Telegram token and push secret it was started
    /// with before it kept them itself.
    pub fn import(
        &self,
        telegram_token: Option<&str>,
        push_secret: Option<&str>,
    ) -> Result<(), StateError> {
        let mut data = self.lock();
        let mut changed = false;
        if let Some(token) = telegram_token
            && data.telegram_token.is_none()
        {
            data.telegram_token = Some(self.sealer.seal(token));
            changed = true;
        }
        if let Some(secret) = push_secret
            && data.push_secret.is_none()
        {
            data.push_secret = Some(self.sealer.seal(secret));
            changed = true;
        }
        if changed {
            self.save(&data)?;
        }
        Ok(())
    }

    /// A new one-time pairing code, `XXXX-XXXX-XXXX`, and when it expires.
    pub fn new_pairing_code(&self) -> Result<(String, DateTime<Utc>), StateError> {
        let mut bytes = [0u8; PAIRING_DIGITS];
        getrandom::fill(&mut bytes).expect("the system has a source of randomness");
        let digits: String = bytes
            .iter()
            .map(|byte| PAIRING_ALPHABET[usize::from(byte & 0x1f)] as char)
            .collect();
        let now = Utc::now();
        let expires_at = now + Duration::minutes(PAIRING_CODE_MINUTES);
        let mut data = self.lock();
        data.pairing_codes.retain(|code| code.expires_at > now);
        data.pairing_codes.push(PairingCode {
            digest: digest(&digits),
            expires_at,
        });
        self.save(&data)?;
        let display = format!("{}-{}-{}", &digits[..4], &digits[4..8], &digits[8..]);
        Ok((display, expires_at))
    }

    /// Uses up a pairing code: whether it was a valid one. Case, dashes,
    /// spaces and the look-alikes O, I and L do not matter.
    pub fn redeem_pairing_code(&self, raw: &str) -> Result<bool, StateError> {
        let Some(digits) = normalize_code(raw) else {
            return Ok(false);
        };
        let wanted = digest(&digits);
        let now = Utc::now();
        let mut data = self.lock();
        let found = data.pairing_codes.iter().any(|code| {
            code.expires_at > now && bool::from(code.digest.as_bytes().ct_eq(wanted.as_bytes()))
        });
        data.pairing_codes
            .retain(|code| code.expires_at > now && code.digest != wanted);
        self.save(&data)?;
        Ok(found)
    }

    pub fn chat(&self, chat_id: i64) -> Option<LinkedChat> {
        self.lock().chats.get(&chat_id).cloned()
    }

    /// Every paired chat: all of them belong to the one owner.
    pub fn linked_chats(&self) -> Vec<(i64, LinkedChat)> {
        self.lock()
            .chats
            .iter()
            .map(|(id, chat)| (*id, chat.clone()))
            .collect()
    }

    /// Pairs a chat, replacing any earlier pairing; returns that one.
    pub fn link(&self, chat_id: i64, chat: LinkedChat) -> Result<Option<LinkedChat>, StateError> {
        let mut data = self.lock();
        let previous = data.chats.insert(chat_id, chat);
        self.save(&data)?;
        Ok(previous)
    }

    pub fn unlink(&self, chat_id: i64) -> Result<Option<LinkedChat>, StateError> {
        let mut data = self.lock();
        let removed = data.chats.remove(&chat_id);
        self.save(&data)?;
        Ok(removed)
    }

    pub fn model_providers(&self) -> BTreeMap<String, StoredProvider> {
        self.lock().model_providers.clone()
    }

    pub fn model_routes(&self) -> Vec<TaskRoute> {
        self.lock().model_routes.clone()
    }

    /// Saves the model settings as a whole (checked by the caller).
    pub fn set_model(
        &self,
        providers: BTreeMap<String, StoredProvider>,
        routes: Vec<TaskRoute>,
    ) -> Result<(), StateError> {
        let mut data = self.lock();
        data.model_providers = providers;
        data.model_routes = routes;
        self.save(&data)
    }

    pub fn seal(&self, secret: &str) -> String {
        self.sealer.seal(secret)
    }

    pub fn open_sealed(&self, sealed: &str) -> Result<String, StateError> {
        self.sealer.open(sealed)
    }

    pub fn settings(&self) -> ChatSettings {
        self.lock().settings
    }

    pub fn instructions(&self) -> Option<String> {
        self.lock().instructions.clone()
    }

    /// Sets (trimmed, at most [`MAX_INSTRUCTION_CHARS`]) or clears the
    /// instructions for the bot's own model.
    pub fn set_instructions(&self, instructions: Option<&str>) -> Result<(), StateError> {
        let instructions = instructions
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(str::to_owned);
        if instructions
            .as_ref()
            .is_some_and(|text| text.chars().count() > MAX_INSTRUCTION_CHARS)
        {
            return Err(StateError::Invalid(format!(
                "instructions are at most {MAX_INSTRUCTION_CHARS} characters"
            )));
        }
        let mut data = self.lock();
        data.instructions = instructions;
        self.save(&data)
    }

    pub fn set_settings(&self, settings: ChatSettings) -> Result<(), StateError> {
        settings.check()?;
        let mut data = self.lock();
        data.settings = settings;
        self.save(&data)
    }

    /// Keeps an action for a button and returns the id to put in its data.
    pub fn remember_action(
        &self,
        chat_id: i64,
        action: PendingAction,
    ) -> Result<String, StateError> {
        let mut data = self.lock();
        let mut bytes = [0u8; 8];
        getrandom::fill(&mut bytes).expect("the system has a source of randomness");
        let id: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
        if let Some(chat) = data.chats.get_mut(&chat_id) {
            chat.actions.push(PendingEntry {
                id: id.clone(),
                action,
            });
            if chat.actions.len() > MAX_PENDING_ACTIONS {
                let excess = chat.actions.len() - MAX_PENDING_ACTIONS;
                chat.actions.drain(..excess);
            }
        }
        self.save(&data)?;
        Ok(id)
    }

    pub fn pending_action(&self, chat_id: i64, id: &str) -> Option<PendingAction> {
        self.lock()
            .chats
            .get(&chat_id)?
            .actions
            .iter()
            .find(|entry| entry.id == id)
            .map(|entry| entry.action.clone())
    }

    pub fn forget_action(&self, chat_id: i64, id: &str) -> Result<(), StateError> {
        let mut data = self.lock();
        if let Some(chat) = data.chats.get_mut(&chat_id) {
            chat.actions.retain(|entry| entry.id != id);
        }
        self.save(&data)
    }

    pub fn add_pending_ingest(&self, pending: PendingIngest) -> Result<(), StateError> {
        let mut data = self.lock();
        data.pending_ingests.push(pending);
        self.save(&data)
    }

    pub fn pending_ingests(&self) -> Vec<PendingIngest> {
        self.lock().pending_ingests.clone()
    }

    pub fn forget_pending_ingest(&self, job_id: &str) -> Result<(), StateError> {
        let mut data = self.lock();
        data.pending_ingests
            .retain(|pending| pending.job_id != job_id);
        self.save(&data)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, StateData> {
        self.data.lock().expect("bot state lock")
    }

    fn save(&self, data: &StateData) -> Result<(), StateError> {
        let io_error = |source| StateError::Io {
            path: self.path.clone(),
            source,
        };
        let temporary = self.path.with_extension("tmp");
        let text = serde_json::to_string_pretty(data).expect("serializable bot state");
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&temporary)
            .map_err(io_error)?;
        file.write_all(text.as_bytes()).map_err(io_error)?;
        file.sync_all().map_err(io_error)?;
        fs::rename(&temporary, &self.path).map_err(io_error)
    }
}

/// A code's twelve digits, read leniently.
fn normalize_code(raw: &str) -> Option<String> {
    let digits: String = raw
        .chars()
        .filter(|character| !matches!(character, '-' | ' '))
        .map(|character| match character.to_ascii_uppercase() {
            'O' => '0',
            'I' | 'L' => '1',
            other => other,
        })
        .collect();
    (digits.len() == PAIRING_DIGITS && digits.bytes().all(|byte| PAIRING_ALPHABET.contains(&byte)))
        .then_some(digits)
}

fn digest(digits: &str) -> String {
    Sha256::digest(digits.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;

    use super::*;

    #[test]
    fn chats_secrets_and_progress_survive_a_restart_in_private_files() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("nested");
        let state = BotState::open(&path).unwrap();
        assert_eq!(state.next_update_id(), 0);
        state.link(7, LinkedChat::new(Some("@me".into()))).unwrap();
        state.set_next_update_id(42).unwrap();
        state.set_server_token("owner-token").unwrap();
        state
            .set_telegram_token("123:ABC", Some("my_bot".into()))
            .unwrap();
        let secret = state.push_secret().unwrap();
        let id = state
            .remember_action(
                7,
                PendingAction::Finish {
                    reminder_id: "0123456789abcdef".into(),
                },
            )
            .unwrap();
        assert!(id.len() <= 16, "fits Telegram's 64-byte callback data");

        for file in ["state.json", "master.key"] {
            let mode = fs::metadata(path.join(file)).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "{file}");
        }
        let written = fs::read_to_string(path.join("state.json")).unwrap();
        assert!(!written.contains("owner-token") && !written.contains("123:ABC"));
        assert!(!written.contains(&secret));

        let reopened = BotState::open(&path).unwrap();
        assert_eq!(
            reopened.next_update_id(),
            0,
            "a new token reads from the start"
        );
        assert_eq!(
            reopened.server_token().unwrap().as_deref(),
            Some("owner-token")
        );
        assert!(reopened.is_server_token("owner-token"));
        assert!(!reopened.is_server_token("owner-tokem"));
        assert_eq!(
            reopened.telegram_token().unwrap().as_deref(),
            Some("123:ABC")
        );
        assert_eq!(reopened.bot_username().as_deref(), Some("my_bot"));
        assert_eq!(reopened.push_secret().unwrap(), secret);
        assert_eq!(reopened.linked_chats()[0].1.label.as_deref(), Some("@me"));
        assert!(reopened.pending_action(7, &id).is_some());
        reopened.forget_action(7, &id).unwrap();
        assert!(reopened.pending_action(7, &id).is_none());
        reopened.clear_telegram_token().unwrap();
        assert_eq!(reopened.telegram_token().unwrap(), None);
        assert!(reopened.unlink(7).unwrap().is_some());
        assert!(reopened.chat(7).is_none());
    }

    #[test]
    fn pairing_codes_work_once_and_leniently() {
        let directory = tempfile::tempdir().unwrap();
        let state = BotState::open(directory.path()).unwrap();
        let (code, expires_at) = state.new_pairing_code().unwrap();
        assert_eq!(code.len(), 14);
        assert!(expires_at > Utc::now());
        assert!(!state.redeem_pairing_code("0000-0000-0000").unwrap());
        assert!(!state.redeem_pairing_code("nonsense").unwrap());
        let typed = code.to_lowercase().replace('-', " ");
        assert!(state.redeem_pairing_code(&typed).unwrap());
        assert!(!state.redeem_pairing_code(&code).unwrap(), "used up");
        let written = fs::read_to_string(directory.path().join("state.json")).unwrap();
        let (second, _) = state.new_pairing_code().unwrap();
        assert!(
            !fs::read_to_string(directory.path().join("state.json"))
                .unwrap()
                .contains(&second.replace('-', ""))
        );
        assert!(!written.contains(&code.replace('-', "")));
    }

    #[test]
    fn a_file_from_before_keeps_its_chats_and_gives_the_bot_their_token() {
        let directory = tempfile::tempdir().unwrap();
        fs::write(
            directory.path().join("state.json"),
            r#"{
              "next_update_id": 3,
              "chats": { "7": {
                "principal_id": "alice", "display_name": "Alice",
                "token_id": "tok", "token": "secret", "default_space": "private",
                "actions": [{ "id": "ab", "action":
                  { "kind": "complete", "space": "private", "path": "commitments/x.md" } }]
              } },
              "pending_ingests": [{ "chat_id": 7, "space": "private", "job_id": "job-1" }]
            }"#,
        )
        .unwrap();
        let state = BotState::open(directory.path()).unwrap();
        assert!(state.chat(7).is_some());
        assert_eq!(state.server_token().unwrap().as_deref(), Some("secret"));
        assert!(
            !fs::read_to_string(directory.path().join("state.json"))
                .unwrap()
                .contains("\"secret\""),
            "the chat no longer holds it in the clear"
        );
        assert_eq!(
            state.pending_action(7, "ab"),
            Some(PendingAction::Complete {
                path: "commitments/x.md".into()
            }),
            "a button from an earlier build still loads"
        );
        assert_eq!(state.pending_ingests()[0].job_id, "job-1");
        state.import(Some("123:OLD"), Some("push")).unwrap();
        state.import(Some("123:NEWER"), None).unwrap();
        assert_eq!(state.telegram_token().unwrap().as_deref(), Some("123:OLD"));
        assert_eq!(state.push_secret().unwrap(), "push");
    }

    #[test]
    fn old_actions_expire_bad_settings_and_a_damaged_file_are_refused() {
        let directory = tempfile::tempdir().unwrap();
        let state = BotState::open(directory.path()).unwrap();
        state.link(1, LinkedChat::new(None)).unwrap();
        let action = || PendingAction::Reject {
            inbox_path: "inbox/x.md".into(),
        };
        let first = state.remember_action(1, action()).unwrap();
        for _ in 0..MAX_PENDING_ACTIONS {
            state.remember_action(1, action()).unwrap();
        }
        assert!(state.pending_action(1, &first).is_none());

        assert!(
            state
                .set_settings(ChatSettings {
                    conversation_turns: 1,
                    idle_hours: 6
                })
                .is_err()
        );
        let wanted = ChatSettings {
            conversation_turns: 10,
            idle_hours: 24,
        };
        state.set_settings(wanted).unwrap();
        assert_eq!(state.settings(), wanted);

        fs::write(directory.path().join("state.json"), "{ not json").unwrap();
        assert!(matches!(
            BotState::open(directory.path()),
            Err(StateError::Corrupt { .. })
        ));
    }
}
