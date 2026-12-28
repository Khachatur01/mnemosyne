//! The assistant for the web UI, the CLI and MCP clients: the shared loop
//! ([`mnemosyne_llm::agent`]) on the `agent` model route, with the tools run
//! in-process through the same service calls (and checks) as an MCP
//! client's.

use std::collections::BTreeSet;

use chrono::Utc;
use mnemosyne_core::EntryId;
use mnemosyne_llm::ConversationMessage;
use mnemosyne_llm::agent::{
    AssistantContext, PromptEntryType, RoutedToolFuture, RoutedToolOutcome, RoutedToolRunner,
    assistant_tools, run_assistant_routed,
};
use serde_json::Value;

use super::{MnemosyneService, Runtime};
use crate::api_types::{AgentActionView, ConverseRequest, ConverseResponse, ConverseRole};
use crate::error::ServerError;

/// Runs tools with the caller's token and detects when any returned record is sensitive.
struct ServiceTools<'a> {
    service: &'a MnemosyneService,
    raw_token: Option<&'a str>,
}

impl RoutedToolRunner for ServiceTools<'_> {
    fn run<'a>(&'a self, name: &'a str, input: Value) -> RoutedToolFuture<'a> {
        Box::pin(async move {
            let value = crate::mcp::call_tool(self.service, self.raw_token, name, input).await;
            let sensitive_touched = match &value {
                Ok(payload) => tool_payload_is_sensitive(self.service, payload).await,
                Err(_) => false,
            };
            RoutedToolOutcome {
                value,
                sensitive_touched,
            }
        })
    }
}

async fn tool_payload_is_sensitive(service: &MnemosyneService, payload: &Value) -> bool {
    let mut entry_ids = BTreeSet::new();
    if scan_value_for_sensitivity(payload, &mut entry_ids) {
        return true;
    }
    for raw_id in entry_ids {
        if let Ok(entry_id) = EntryId::new(&raw_id)
            && let Ok(entry) = service.memory.get_entry(&entry_id).await
            && (entry.sensitive || entry.entry_type.as_str() == "sensitive")
        {
            return true;
        }
    }
    false
}

fn scan_value_for_sensitivity(value: &Value, entry_ids: &mut BTreeSet<String>) -> bool {
    match value {
        Value::Object(map) => {
            if map.get("sensitive").and_then(Value::as_bool) == Some(true)
                || map.get("entry_type").and_then(Value::as_str) == Some("sensitive")
            {
                return true;
            }
            for child in map.values() {
                if scan_value_for_sensitivity(child, entry_ids) {
                    return true;
                }
            }
            false
        }
        Value::Array(items) => items
            .iter()
            .any(|item| scan_value_for_sensitivity(item, entry_ids)),
        Value::String(text) => {
            if text.starts_with("ent_") && text.len() <= 40 {
                entry_ids.insert(text.clone());
            }
            false
        }
        _ => false,
    }
}

impl MnemosyneService {
    /// The assistant's answer to the conversation so far.
    pub async fn converse(
        &self,
        raw_token: Option<&str>,
        request: ConverseRequest,
    ) -> Result<ConverseResponse, ServerError> {
        self.authenticate(raw_token)?;
        let runtime = self.runtime();
        let context = self.assistant_context(&runtime).await;
        let answer = run_assistant_routed(
            &runtime.router,
            false,
            &context,
            conversation_of(&request),
            assistant_tools(&crate::mcp::tool_definitions()),
            &ServiceTools {
                service: self,
                raw_token,
            },
        )
        .await?;
        Ok(ConverseResponse {
            reply: answer.reply,
            actions: answer
                .actions
                .into_iter()
                .map(|action| AgentActionView {
                    tool: action.tool,
                    ok: action.ok,
                    error: action.error,
                })
                .collect(),
        })
    }

    /// The built-in prompts as they read now, for the owner to see what
    /// their instructions are added to.
    pub(crate) async fn builtin_prompts(&self, runtime: &Runtime) -> crate::admin::BuiltinPrompts {
        let context = self.assistant_context(runtime).await;
        let catalog = &runtime.catalog;
        let tracked_field_lists: Vec<Vec<&str>> = catalog
            .extractable()
            .map(|t| {
                t.tracked_fields
                    .iter()
                    .map(|spec| spec.name.as_str())
                    .collect()
            })
            .collect();
        let prompt_types: Vec<mnemosyne_llm::capture::CaptureEntityType<'_>> = catalog
            .extractable()
            .zip(tracked_field_lists.iter())
            .map(|(t, tracked)| mnemosyne_llm::capture::CaptureEntityType {
                name: t.name.as_str(),
                description: t.description.as_str(),
                identifiable: t.identifiable,
                tracked_fields: tracked.as_slice(),
            })
            .collect();
        let table_records = self.memory.list_tables(false).await.unwrap_or_default();
        let col_type_strings: Vec<Vec<String>> = table_records
            .iter()
            .map(|rec| {
                rec.schema
                    .columns
                    .iter()
                    .map(|col| format!("{:?}", col.column_type))
                    .collect()
            })
            .collect();
        let prompt_tables: Vec<mnemosyne_llm::capture::CaptureTable<'_>> = table_records
            .iter()
            .zip(col_type_strings.iter())
            .map(|(rec, type_strs)| mnemosyne_llm::capture::CaptureTable {
                slug: rec.schema.slug.as_str(),
                title: rec.schema.title.as_str(),
                description: rec.schema.description.as_str(),
                columns: rec
                    .schema
                    .columns
                    .iter()
                    .zip(type_strs.iter())
                    .map(|(col, ty)| mnemosyne_llm::capture::CaptureTableColumn {
                        name: col.name.as_str(),
                        column_type: ty.clone(),
                        required: col.required,
                        description: col.description.as_deref(),
                    })
                    .collect(),
            })
            .collect();
        crate::admin::BuiltinPrompts {
            assistant: mnemosyne_llm::agent::builtin_assistant_prompt(&context),
            capture: mnemosyne_llm::capture::capture_system_prompt(&prompt_types, &prompt_tables),
        }
    }

    async fn assistant_context(&self, runtime: &Runtime) -> AssistantContext {
        let timezone = self
            .memory
            .get_owner_preference()
            .await
            .ok()
            .flatten()
            .map(|stored| stored.preference.timezone)
            .unwrap_or(chrono_tz::Tz::UTC);
        AssistantContext {
            owner_names: runtime.settings.owner_names.clone(),
            instructions: runtime.settings.instructions.assistant.clone(),
            now: Utc::now()
                .with_timezone(&timezone)
                .format("%A %Y-%m-%d %H:%M")
                .to_string(),
            timezone: timezone.to_string(),
            entry_types: runtime
                .catalog
                .types()
                .iter()
                .map(|entry_type| PromptEntryType {
                    name: entry_type.name.to_string(),
                    folder: entry_type.folder.to_string(),
                    description: entry_type.description.to_string(),
                })
                .collect(),
        }
    }
}

/// The client's turns as model messages. Turns of the same speaker in a row
/// are joined, and the conversation starts with the owner.
fn conversation_of(request: &ConverseRequest) -> Vec<ConversationMessage> {
    let mut joined: Vec<(ConverseRole, String)> = Vec::new();
    for turn in request.messages() {
        match joined.last_mut() {
            Some((role, text)) if *role == turn.role => {
                text.push_str("\n\n");
                text.push_str(turn.text.as_str());
            }
            None if turn.role == ConverseRole::Assistant => {}
            _ => joined.push((turn.role, turn.text.as_str().to_owned())),
        }
    }
    joined
        .into_iter()
        .map(|(role, text)| match role {
            ConverseRole::User => ConversationMessage::User(text),
            ConverseRole::Assistant => ConversationMessage::Assistant {
                text,
                tool_calls: Vec::new(),
            },
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_assistant_tool_is_an_mcp_tool() {
        let tools = assistant_tools(&crate::mcp::tool_definitions());
        assert_eq!(tools.len(), mnemosyne_llm::agent::ASSISTANT_TOOLS.len());
        assert!(
            tools
                .iter()
                .all(|tool| tool.input_schema["type"] == "object")
        );
    }

    #[test]
    fn turns_of_one_speaker_are_joined_and_the_owner_speaks_first() {
        let request: ConverseRequest = serde_json::from_value(serde_json::json!({
            "messages": [
                { "role": "assistant", "text": "Hello." },
                { "role": "user", "text": "one" },
                { "role": "user", "text": "two" },
                { "role": "assistant", "text": "Yes." },
                { "role": "user", "text": "three" }
            ]
        }))
        .unwrap();
        assert_eq!(
            conversation_of(&request),
            [
                ConversationMessage::User("one\n\ntwo".to_owned()),
                ConversationMessage::Assistant {
                    text: "Yes.".to_owned(),
                    tool_calls: Vec::new()
                },
                ConversationMessage::User("three".to_owned()),
            ]
        );
        for refused in [
            serde_json::json!({ "messages": [] }),
            serde_json::json!({ "messages": [{ "role": "assistant", "text": "Hi" }] }),
            serde_json::json!({ "messages": [{ "role": "user", "text": "  " }] }),
            serde_json::json!({ "messages": [{ "role": "user", "text": "Hi" }], "stream": true }),
        ] {
            assert!(serde_json::from_value::<ConverseRequest>(refused).is_err());
        }
    }
}
