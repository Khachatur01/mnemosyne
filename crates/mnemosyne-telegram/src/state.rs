//! What the bot remembers between runs: which chats are linked (with the
//! owner token the service gave for each), the pending button actions, and
//! how far it has read Telegram's updates. One JSON file, readable by the
//! bot's user only, replaced atomically on each change.
//!
//! Files written before the service became single-user stay readable: the
//! fields they carry that no longer exist (principal, token id, display
//! name, default space, the space of an action) are ignored on reading.

use std::collections::BTreeMap;
use std::fs;
use std::io::Write as _;
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

/// Button actions kept per chat; older ones expire.
const MAX_PENDING_ACTIONS: usize = 200;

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
}

/// What a button press does.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PendingAction {
    Accept {
        inbox_path: String,
    },
    Reject {
        inbox_path: String,
    },
    Complete {
        path: String,
    },
    /// Bring a sent reminder back in ten minutes.
    Snooze {
        event_id: String,
    },
    /// Mark a sent reminder done.
    Dismiss {
        event_id: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct PendingEntry {
    id: String,
    action: PendingAction,
}

/// A linked chat, with the owner token the service gave when its code was
/// redeemed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkedChat {
    pub token: String,
    #[serde(default)]
    actions: Vec<PendingEntry>,
}

impl LinkedChat {
    pub fn new(token: String) -> Self {
        Self {
            token,
            actions: Vec::new(),
        }
    }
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
}

/// A message being read in the background; its chat hears the result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingIngest {
    pub chat_id: i64,
    pub job_id: String,
}

pub struct BotState {
    path: PathBuf,
    data: Mutex<StateData>,
}

impl BotState {
    /// Opens the state file, or starts empty when there is none yet.
    pub fn open(path: &Path) -> Result<Self, StateError> {
        let data = match fs::read_to_string(path) {
            Ok(text) => serde_json::from_str(&text).map_err(|source| StateError::Corrupt {
                path: path.to_owned(),
                source,
            })?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => StateData::default(),
            Err(source) => {
                return Err(StateError::Io {
                    path: path.to_owned(),
                    source,
                });
            }
        };
        Ok(Self {
            path: path.to_owned(),
            data: Mutex::new(data),
        })
    }

    pub fn next_update_id(&self) -> i64 {
        self.lock().next_update_id
    }

    pub fn set_next_update_id(&self, next_update_id: i64) -> Result<(), StateError> {
        let mut data = self.lock();
        data.next_update_id = next_update_id;
        self.save(&data)
    }

    pub fn chat(&self, chat_id: i64) -> Option<LinkedChat> {
        self.lock().chats.get(&chat_id).cloned()
    }

    /// Every linked chat: all of them belong to the one owner.
    pub fn linked_chats(&self) -> Vec<i64> {
        self.lock().chats.keys().copied().collect()
    }

    /// Links a chat, replacing any earlier link; returns that one.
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
        if let Some(parent) = self.path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent).map_err(io_error)?;
        }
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

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;

    use super::*;

    fn owner() -> LinkedChat {
        LinkedChat::new("secret".into())
    }

    #[test]
    fn links_actions_and_progress_survive_a_restart_in_a_private_file() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("nested/state.json");
        let state = BotState::open(&path).unwrap();
        assert_eq!(state.next_update_id(), 0);
        state.link(7, owner()).unwrap();
        state.set_next_update_id(42).unwrap();
        let id = state
            .remember_action(
                7,
                PendingAction::Complete {
                    path: "commitments/x.md".into(),
                },
            )
            .unwrap();
        assert!(id.len() <= 16, "fits Telegram's 64-byte callback data");

        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);

        let reopened = BotState::open(&path).unwrap();
        assert_eq!(reopened.next_update_id(), 42);
        assert_eq!(reopened.chat(7).unwrap().token, "secret");
        assert_eq!(reopened.linked_chats(), [7]);
        assert!(reopened.pending_action(7, &id).is_some());
        reopened.forget_action(7, &id).unwrap();
        assert!(reopened.pending_action(7, &id).is_none());
        assert!(reopened.unlink(7).unwrap().is_some());
        assert!(reopened.chat(7).is_none());
    }

    #[test]
    fn a_file_from_before_the_single_user_service_still_opens() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("state.json");
        fs::write(
            &path,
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
        let state = BotState::open(&path).unwrap();
        assert_eq!(state.chat(7).unwrap().token, "secret");
        assert_eq!(
            state.pending_action(7, "ab"),
            Some(PendingAction::Complete {
                path: "commitments/x.md".into()
            })
        );
        assert_eq!(state.pending_ingests()[0].job_id, "job-1");
    }

    #[test]
    fn old_actions_expire_and_a_damaged_file_is_refused() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("state.json");
        let state = BotState::open(&path).unwrap();
        state.link(1, owner()).unwrap();
        let action = || PendingAction::Reject {
            inbox_path: "inbox/x.md".into(),
        };
        let first = state.remember_action(1, action()).unwrap();
        for _ in 0..MAX_PENDING_ACTIONS {
            state.remember_action(1, action()).unwrap();
        }
        assert!(state.pending_action(1, &first).is_none());

        fs::write(&path, "{ not json").unwrap();
        assert!(matches!(
            BotState::open(&path),
            Err(StateError::Corrupt { .. })
        ));
    }
}
