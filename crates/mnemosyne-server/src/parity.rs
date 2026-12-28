//! REST and MCP must offer the same functions. Both call `MnemosyneService`,
//! so the checks and answers already agree; these tests make sure neither
//! interface gains a function the other lacks.

/// Every REST path, the MCP tools that cover it, and why when none does.
const REST_TO_MCP: &[(&str, &[&str])] = &[
    ("/healthz", &[]),
    ("/v1/session", &["whoami"]),
    ("/v1/converse", &["converse"]),
    ("/v1/search", &["search"]),
    ("/v1/entries", &["create_entry"]),
    (
        "/v1/entries/{entry_id}",
        &["get_entry", "update_entry", "delete_entry"],
    ),
    ("/v1/entities/resolve", &["resolve_entity"]),
    ("/v1/entities/merge", &["merge_entities"]),
    ("/v1/entities/{entry_id}/history", &["entity_history"]),
    ("/v1/entities/{entry_id}/dossier", &["entity_dossier"]),
    ("/v1/tables", &["list_tables", "create_table"]),
    ("/v1/tables/query", &["query_tables"]),
    (
        "/v1/tables/{slug}",
        &["get_table", "alter_table", "archive_table"],
    ),
    ("/v1/tables/{slug}/rows", &["insert_row"]),
    (
        "/v1/tables/{slug}/rows/{row_id}",
        &["get_row", "update_row", "archive_row"],
    ),
    ("/v1/attachments", &["put_attachment"]),
    ("/v1/attachments/{sha256}", &["get_attachment"]),
    ("/v1/ingest", &["ingest"]),
    ("/v1/ingest/file", &["ingest_file"]),
    ("/v1/transcribe", &["transcribe"]),
    ("/v1/ingest/jobs", &["ingest_jobs"]),
    (
        "/v1/ingest/jobs/{job_id}",
        &["ingest_job", "cancel_ingest_job"],
    ),
    ("/v1/capture", &["capture"]),
    ("/v1/changesets", &["list_changesets"]),
    ("/v1/changesets/{changeset_id}", &["get_changeset"]),
    (
        "/v1/changesets/{changeset_id}/resolve",
        &["resolve_changeset"],
    ),
    (
        "/v1/changesets/{changeset_id}/commit",
        &["commit_changeset"],
    ),
    (
        "/v1/changesets/{changeset_id}/reject",
        &["reject_changeset"],
    ),
    (
        "/v1/changesets/{changeset_id}/revert",
        &["revert_changeset"],
    ),
    ("/v1/graph", &["graph"]),
    ("/v1/notifications/preferences", &["reminder_settings"]),
    ("/v1/reminders", &["list_reminders", "set_reminder"]),
    ("/v1/reminders/upcoming", &["upcoming_reminders"]),
    ("/v1/reminders/upcoming/{reminder_id}", &["cancel_reminder"]),
    (
        "/v1/reminders/upcoming/{reminder_id}/done",
        &["finish_reminder"],
    ),
    ("/v1/reminders/{event_id}/snooze", &["snooze_reminder"]),
    ("/v1/reminders/{event_id}/done", &["reminder_done"]),
    ("/v1/triggers", &["list_triggers", "create_trigger"]),
    ("/v1/triggers/{trigger_id}", &["get_trigger"]),
    ("/v1/triggers/{trigger_id}/done", &["done_trigger"]),
    ("/v1/triggers/{trigger_id}/snooze", &["snooze_trigger"]),
    ("/v1/triggers/{trigger_id}/dismiss", &["dismiss_trigger"]),
    ("/v1/briefing", &["get_briefing"]),
    ("/v1/ask", &["ask_world"]),
    ("/v1/analyze", &["analyze_world"]),
    ("/v1/export/obsidian", &["export_obsidian"]),
    ("/v1/export/json", &["export_json"]),
    ("/v1/admin", &["admin_overview"]),
    ("/v1/admin/actions", &["administer"]),
    ("/v1/admin/history", &["admin_history"]),
    (
        "/v1/admin/providers/{provider}/models",
        &["provider_models"],
    ),
];

/// REST paths with no MCP counterpart on purpose.
const REST_ONLY: &[(&str, &str)] = &[("/healthz", "liveness probe for monitoring, no data")];

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::{REST_ONLY, REST_TO_MCP};

    fn rest_paths() -> BTreeSet<String> {
        let source = include_str!("rest.rs");
        let routes = source
            .split("pub fn rest_routes()")
            .nth(1)
            .and_then(|rest| rest.split("\n}\n").next())
            .expect("rest_routes() in rest.rs");
        routes
            .split('"')
            .skip(1)
            .step_by(2)
            .filter(|literal| literal.starts_with('/'))
            .map(str::to_owned)
            .collect()
    }

    fn mcp_tools() -> BTreeSet<String> {
        crate::mcp::tool_definitions()
            .as_array()
            .expect("tool list")
            .iter()
            .map(|tool| tool["name"].as_str().expect("tool name").to_owned())
            .collect()
    }

    #[test]
    fn every_rest_route_has_an_mcp_tool() {
        let mapped: BTreeSet<String> = REST_TO_MCP
            .iter()
            .map(|(path, _)| (*path).to_owned())
            .collect();
        let routes = rest_paths();
        assert!(routes.len() >= 15, "parsed routes: {routes:?}");
        assert_eq!(
            routes, mapped,
            "a REST route was added or removed: map it to MCP tools in parity.rs"
        );

        let tools = mcp_tools();
        for (path, covering_tools) in REST_TO_MCP {
            if covering_tools.is_empty() {
                assert!(
                    REST_ONLY.iter().any(|(only, _)| only == path),
                    "`{path}` has no MCP tool and is not listed as REST-only"
                );
            }
            for tool in *covering_tools {
                assert!(
                    tools.contains(*tool),
                    "`{path}` maps to missing MCP tool `{tool}`"
                );
            }
        }
    }

    #[test]
    fn every_mcp_tool_has_a_rest_route() {
        let covered: BTreeSet<&str> = REST_TO_MCP
            .iter()
            .flat_map(|(_, tools)| tools.iter().copied())
            .collect();
        for tool in mcp_tools() {
            assert!(
                covered.contains(tool.as_str()),
                "MCP tool `{tool}` has no REST route in parity.rs"
            );
        }
    }
}
