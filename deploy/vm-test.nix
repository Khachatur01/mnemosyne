# NixOS VM test: the module starts mnemosyne-server, mnemosyne-web, and
# mnemosyne-telegram under systemd hardening with no configuration file; a member
# of the `mnemosyne` group takes the owner token and configures the server
# through the admin API. Then the owner exercises Mnemosyne v2 end-to-end
# (entity, attachment, relational table, row, dossier, unified trigger,
# briefing, attention delivery, Obsidian & JSON export) via `mnemosyne-cli`,
# verifies the web UI and Telegram bot, and confirms everything survives a
# service restart.
{
  pkgs,
  mnemosyneModule,
  mnemosynePackage,
}:
pkgs.testers.runNixOSTest {
  name = "mnemosyne";

  nodes.machine = {
    imports = [ mnemosyneModule ];

    services.mnemosyne = {
      enable = true;
      package = mnemosynePackage;
      web.enable = true;
      telegram = {
        enable = true;
        # Taken over once; afterwards the bot's page manages them.
        botTokenFile = pkgs.writeText "bot-token" "123:vm-test-token";
        pushSecretFile = pkgs.writeText "push-secret" "vm-push-secret";
        telegramApiUrl = "http://127.0.0.1:18082";
      };
    };

    users.users.operator = {
      isNormalUser = true;
      extraGroups = [ "mnemosyne" ];
    };
    users.users.outsider.isNormalUser = true;
  };

  testScript = ''
    import json
    import shlex

    def as_operator(command):
        return machine.succeed(
            "su - operator -c " + shlex.quote(f"MNEMOSYNE_TOKEN_FILE=/var/lib/mnemosyne/admin.token {command}")
        )

    def administer(action):
        return json.loads(as_operator("mnemosyne-cli --json admin apply " + shlex.quote(json.dumps(action))))

    machine.wait_for_unit("mnemosyne.service")
    machine.wait_for_unit("mnemosyne-web.service")
    machine.wait_for_unit("mnemosyne-telegram.service")
    machine.wait_for_open_port(8080)
    machine.wait_for_open_port(8081)
    machine.wait_for_open_port(8082)

    with subtest("single state-dir layout and token permissions are enforced"):
        machine.wait_for_file("/var/lib/mnemosyne/admin.token")
        machine.wait_for_file("/var/lib/mnemosyne/memory.turso")
        machine.wait_for_file("/var/lib/mnemosyne/config.turso")
        machine.wait_for_file("/var/lib/mnemosyne/master.key")
        machine.succeed("test -d /var/lib/mnemosyne/attachments")
        machine.succeed("test -d /var/lib/mnemosyne/raw")
        machine.fail("test -e /var/lib/mnemosyne/vault")
        machine.fail("test -e /var/lib/mnemosyne/jobs.turso")
        machine.fail("test -e /var/lib/mnemosyne/notify.turso")
        assert "The token works." in as_operator("mnemosyne-cli whoami")
        machine.fail("su - outsider -c 'cat /var/lib/mnemosyne/admin.token'")
        machine.fail("su - operator -c 'cat /var/lib/mnemosyne/master.key'")
        machine.fail("su - operator -c 'cat /var/lib/mnemosyne/memory.turso'")
        assert "http://127.0.0.1:8080" in machine.succeed("su - operator -c 'echo $MNEMOSYNE_URL'")

    with subtest("everything is configured through the admin API"):
        administer({"action": "set_owner_names", "names": ["Alice"]})
        administer({"action": "put_model_provider", "name": "local", "adapter": "openai-compatible", "base_url": "http://127.0.0.1:11434/v1", "allow_sensitive": True})
        administer({"action": "route_task", "task": "capture", "targets": [{"provider": "local", "model": "qwen3"}]})
        administer({"action": "route_task", "task": "ask", "targets": [{"provider": "local", "model": "qwen3"}]})
        administer({"action": "route_task", "task": "ask", "targets": []})
        administer({"action": "put_channel", "name": "journal", "kind": "log"})
        outcome = administer({"action": "update_triggers", "tick_seconds": 2})
        assert outcome["revision"] >= 5, outcome
        admin_text = as_operator("mnemosyne-cli admin show")
        assert "Owner names: Alice" in admin_text, admin_text
        assert "allow_sensitive" in admin_text, admin_text
        assert "capture -> local / qwen3" in admin_text, admin_text
        assert "ask -> (not configured)" in admin_text, admin_text

    with subtest("v2 entity, attachment, relational table, row, trigger, briefing, and export work end-to-end"):
        entity = json.loads(as_operator(
            "mnemosyne-cli --json create --type person --title 'Aram Grigoryan' --slug people/aram-grigoryan --alias Aram --field role=CTO --body 'Lead architect.'"
        ))
        aram_id = entity["entry_id"]
        assert aram_id.startswith("ent_"), entity

        machine.succeed("printf 'Invoice #42: $1250.50\\n' > /tmp/receipt.txt && chmod 644 /tmp/receipt.txt")
        attach_meta = json.loads(as_operator("mnemosyne-cli --json attach put /tmp/receipt.txt"))
        attach_ref = attach_meta["attachment_ref"]
        attach_sha = attach_meta["sha256"]
        assert attach_ref == f"attachment:{attach_sha}", attach_meta
        machine.succeed(f"test -f /var/lib/mnemosyne/attachments/{attach_sha[:2]}/{attach_sha}.txt")

        schema = {
            "slug": "renovation-payments",
            "title": "Renovation Payments",
            "description": "Contractor payments",
            "review_policy": "auto_apply",
            "columns": [
                {"name": "payee", "column_type": {"kind": "entity_ref", "target_types": ["person"]}, "required": True},
                {"name": "amount", "column_type": {"kind": "money", "default_currency": "USD"}, "required": True},
                {"name": "paid_on", "column_type": {"kind": "date"}, "required": True},
                {"name": "receipt", "column_type": {"kind": "attachment"}, "required": False},
            ],
        }
        created_table = json.loads(as_operator(
            "mnemosyne-cli --json table create --json-body " + shlex.quote(json.dumps(schema))
        ))
        assert created_table["slug"] == "renovation-payments", created_table

        today = machine.succeed("date -u +%F").strip()
        cells = {
            "payee": aram_id,
            "amount": {"amount": 1250.5, "currency": "USD"},
            "paid_on": today,
            "receipt": attach_ref,
        }
        row = json.loads(as_operator(
            "mnemosyne-cli --json table insert renovation-payments --cells-json " + shlex.quote(json.dumps(cells))
        ))
        row_id = row["row_id"]
        assert row_id.startswith("row_"), row

        query_res = json.loads(as_operator("mnemosyne-cli --json table query --from renovation-payments"))
        assert len(query_res["rows"]) == 1, query_res
        assert query_res["rows"][0]["_row_id"] == row_id, query_res

        dossier = json.loads(as_operator(f"mnemosyne-cli --json entity dossier {shlex.quote(aram_id)}"))
        assert dossier["entry"]["entry_id"] == aram_id, dossier
        assert len(dossier["table_slices"]) == 1, dossier
        assert dossier["table_slices"][0]["rows"][0]["row_id"] == row_id, dossier

        context_trigger = {
            "title": "Confirm wiring milestone with Aram",
            "condition": {"kind": "context", "context_kind": "person", "entity_id": aram_id},
            "delivery_mode": "pull_only",
            "context_entity_id": aram_id,
        }
        ctx_created = json.loads(as_operator(
            "mnemosyne-cli --json trigger create --json-body " + shlex.quote(json.dumps(context_trigger))
        ))
        assert ctx_created["trigger_id"].startswith("trg_"), ctx_created

        briefing = json.loads(as_operator(
            f"mnemosyne-cli --json brief --scope context --entity {shlex.quote(aram_id)}"
        ))
        assert len(briefing["context_triggers"]) == 1, briefing
        assert briefing["context_triggers"][0]["title"] == "Confirm wiring milestone with Aram", briefing

        fire_at = machine.succeed("date -u -d '+1 second' +%Y-%m-%dT%H:%M:%SZ").strip()
        push_trigger = {
            "title": "Check with Aram",
            "body": "Verify receipt upload",
            "condition": {"kind": "once", "at": fire_at},
            "delivery_mode": "push",
            "context_entity_id": aram_id,
            "channels": ["journal"],
        }
        as_operator("mnemosyne-cli --json trigger create --json-body " + shlex.quote(json.dumps(push_trigger)))

        as_operator("mnemosyne-cli export obsidian /tmp/obsidian-export")
        exported_md = machine.succeed("cat /tmp/obsidian-export/entries/people/aram-grigoryan.md")
        assert "Aram Grigoryan" in exported_md, exported_md
        assert "Renovation Payments" in exported_md, exported_md
        exported_csv = machine.succeed("cat /tmp/obsidian-export/tables/renovation-payments.csv")
        assert "Aram Grigoryan" in exported_csv, exported_csv

        as_operator("mnemosyne-cli export json /tmp/world-snapshot.json")
        snapshot = json.loads(machine.succeed("cat /tmp/world-snapshot.json"))
        assert snapshot["version"] == 2, snapshot
        assert len(snapshot["entries"]) >= 1, snapshot
        assert "renovation-payments" in snapshot["tables"], snapshot

    with subtest("the scheduler delivers a due trigger attention event to the journal"):
        machine.wait_until_succeeds(
            "journalctl -u mnemosyne.service | grep -q 'attention: Check with Aram'", timeout=60
        )

    with subtest("the web UI serves the v2 app and passes API calls through"):
        index = machine.succeed("curl -fsS -D - http://127.0.0.1:8081/")
        assert "app.js" in index
        assert "content-security-policy" in index.lower()
        for asset in ["/core.js", "/views/today.js", "/views/ask.js", "/views/knowledge.js", "/views/graph.js", "/views/tables.js", "/views/jobs.js", "/views/export.js", "/views/settings.js"]:
            machine.succeed(f"curl -fsS http://127.0.0.1:8081{asset} > /dev/null")
        owner = machine.succeed("cat /var/lib/mnemosyne/admin.token").strip()
        session = json.loads(machine.succeed(
            f"curl -fsS -H 'Authorization: Bearer {owner}' http://127.0.0.1:8081/api/v1/session"
        ))
        assert session["triggers_available"] is True, session
        tables = json.loads(machine.succeed(
            f"curl -fsS -H 'Authorization: Bearer {owner}' http://127.0.0.1:8081/api/v1/tables"
        ))
        assert any(t["slug"] == "renovation-payments" for t in tables["tables"]), tables
        overview = json.loads(machine.succeed(
            f"curl -fsS -H 'Authorization: Bearer {owner}' http://127.0.0.1:8081/api/v1/admin"
        ))
        assert overview["settings"]["triggers"]["tick_seconds"] == 2
        machine.fail("curl -fsS http://127.0.0.1:8081/api/v1/session")
        machine.fail("curl -fsS -X POST http://127.0.0.1:8081/api/mcp")

    with subtest("the telegram bot runs hardened, has its own page and enforces its push secret"):
        health = json.loads(machine.succeed("curl -fsS http://127.0.0.1:8082/healthz"))
        assert health["status"] == "ok", health
        now_iso = machine.succeed("date -u +%Y-%m-%dT%H:%M:%SZ").strip()
        payload = json.dumps({
            "event": {
                "event_id": "att_01JFZA00000000000000000001",
                "trigger_id": "trg_01JFZA00000000000000000001",
                "title": "Check with Aram",
                "condition_kind": "once",
                "delivery_mode": "push",
                "slot": "once",
                "fired_at": now_iso,
                "created_at": now_iso,
            },
            "message": "Check with Aram",
        })
        code = machine.succeed(
            f"curl -s -o /dev/null -w '%{{http_code}}' -X POST -H 'Content-Type: application/json' -d {shlex.quote(payload)} http://127.0.0.1:8082/attention"
        ).strip()
        assert code == "401", code
        code = machine.succeed(
            f"curl -s -o /dev/null -w '%{{http_code}}' -X POST -H 'Authorization: Bearer vm-push-secret' -H 'Content-Type: application/json' -d {shlex.quote(payload)} http://127.0.0.1:8082/attention"
        ).strip()
        assert code == "404", code
        page = machine.succeed("curl -fsS -D - http://127.0.0.1:8082/")
        assert "content-security-policy" in page.lower(), page
        machine.fail("curl -fsS http://127.0.0.1:8082/api/v1/chats")
        machine.fail("curl -fsS -H 'Authorization: Bearer mem_wrong' http://127.0.0.1:8082/api/v1/chats")
        pairing = json.loads(machine.succeed(
            f"curl -fsS -X POST -H 'Authorization: Bearer {owner}' http://127.0.0.1:8082/api/v1/pairing-codes"
        ))
        assert len(pairing["code"]) == 14, pairing
        state = machine.succeed("cat /var/lib/private/mnemosyne-telegram/state.json")
        assert owner not in state and "vm-test-token" not in state, "secrets are sealed"

    with subtest("configuration and data survive a restart"):
        machine.succeed("systemctl restart mnemosyne.service")
        machine.wait_for_open_port(8080)
        assert "Aram Grigoryan" in as_operator("mnemosyne-cli search Aram")
        assert "Owner names: Alice" in as_operator("mnemosyne-cli admin show")
        tables_after = json.loads(as_operator("mnemosyne-cli --json table query --from renovation-payments"))
        assert len(tables_after["rows"]) == 1, tables_after
        briefing_after = json.loads(as_operator(
            f"mnemosyne-cli --json brief --scope context --entity {shlex.quote(aram_id)}"
        ))
        assert len(briefing_after["context_triggers"]) == 1, briefing_after
  '';
}
