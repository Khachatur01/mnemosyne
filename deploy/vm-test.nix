# NixOS VM test: the module starts mnemosyne-server and mnemosyne-web under their
# systemd hardening with no configuration at all; a member of the `mnemosyne`
# group takes the first admin token and configures everything through the
# admin API (a space, a user and their token, models, a reminder channel).
# Then the user works through the CLI and the web UI, a reminder reaches the
# journal, and it all survives a restart.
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
    environment.systemPackages = [ pkgs.git ];
  };

  testScript = ''
    import json
    import shlex

    def as_operator(command, token_file="/var/lib/mnemosyne/admin.token"):
        return machine.succeed(
            "su - operator -c " + shlex.quote(f"MNEMOSYNE_TOKEN_FILE={token_file} {command}")
        )

    def administer(action):
        return json.loads(as_operator("mnemosyne-cli --json admin apply " + shlex.quote(json.dumps(action))))

    machine.wait_for_unit("mnemosyne.service")
    machine.wait_for_unit("mnemosyne-web.service")
    machine.wait_for_unit("mnemosyne-telegram.service")
    machine.wait_for_open_port(8080)
    machine.wait_for_open_port(8081)
    machine.wait_for_open_port(8082)

    with subtest("the first admin token is readable by the mnemosyne group only"):
        machine.wait_for_file("/var/lib/mnemosyne/admin.token")
        assert "Administrator (admin, user)" in as_operator("mnemosyne-cli whoami")
        machine.fail("su - outsider -c 'cat /var/lib/mnemosyne/admin.token'")
        machine.fail("su - operator -c 'cat /var/lib/mnemosyne/master.key'")
        machine.fail("su - operator -c 'ls /var/lib/mnemosyne/spaces'")
        assert "http://127.0.0.1:8080" in machine.succeed("su - operator -c 'echo $MNEMOSYNE_URL'")

    with subtest("everything is configured through the admin API"):
        administer({"action": "put_space", "space_id": "private"})
        administer({"action": "put_principal", "principal_id": "alice", "display_name": "Alice", "kind": "user"})
        administer({"action": "set_membership", "space_id": "private", "principal_id": "alice", "role": "editor"})
        issued = administer({
            "action": "issue_token", "principal_id": "alice", "token_id": "alice-cli", "all_spaces": True,
            "operations": ["search", "read", "list_commitments", "write_inbox", "review_inbox",
                           "update_commitment", "manage_notifications"],
        })
        secret = issued["issued_token"]["secret"]
        machine.succeed(f"echo {secret} > /tmp/alice.token && chmod 644 /tmp/alice.token")
        administer({"action": "put_model_provider", "name": "local", "adapter": "openai-compatible", "base_url": "http://127.0.0.1:11434/v1"})
        administer({"action": "put_channel", "name": "journal", "kind": "log"})
        outcome = administer({"action": "set_reminder_schedule", "tick_seconds": 2})
        assert outcome["revision"] >= 5, outcome
        assert "spaces/private" in as_operator("mnemosyne-cli admin show")

    with subtest("the new user works at once"):
        alice = "/tmp/alice.token"
        assert "Alice (alice, user)" in as_operator("mnemosyne-cli whoami", alice)
        today = machine.succeed("date +%F").strip()
        as_operator(f"mnemosyne-cli remember --space private --type commitment --title 'Pay rent' --body 'Monthly.' --due {today}", alice)
        as_operator("mnemosyne-cli inbox accept private inbox/pay-rent.md", alice)
        assert "Pay rent" in as_operator("mnemosyne-cli commitments", alice)
        assert "Pay rent" in as_operator("mnemosyne-cli search rent", alice)
        as_operator("mnemosyne-cli notify set --enable --channel journal --at 00:00", alice)
        machine.fail("su - operator -c 'MNEMOSYNE_TOKEN_FILE=/tmp/alice.token mnemosyne-cli admin show'")

    with subtest("the scheduler delivers a due-today reminder to the journal"):
        machine.wait_until_succeeds(
            "journalctl -u mnemosyne.service | grep -q 'reminder for alice: Due today'", timeout=60
        )

    with subtest("the web UI serves the app and passes API calls through"):
        index = machine.succeed("curl -fsS -D - http://127.0.0.1:8081/")
        assert "admin.js" in index
        assert "content-security-policy" in index.lower()
        admin = machine.succeed("cat /var/lib/mnemosyne/admin.token").strip()
        session = json.loads(machine.succeed(
            f"curl -fsS -H 'Authorization: Bearer {admin}' http://127.0.0.1:8081/api/v1/session"
        ))
        assert session["admin"] is True
        overview = json.loads(machine.succeed(
            f"curl -fsS -H 'Authorization: Bearer {admin}' http://127.0.0.1:8081/api/v1/admin"
        ))
        assert overview["settings"]["reminders"]["tick_seconds"] == 2
        machine.fail("curl -fsS http://127.0.0.1:8081/api/v1/session")
        machine.fail("curl -fsS -X POST http://127.0.0.1:8081/api/mcp")

    with subtest("the telegram bot runs hardened and enforces its push secret"):
        health = json.loads(machine.succeed("curl -fsS http://127.0.0.1:8082/healthz"))
        assert health["status"] == "ok", health
        payload = json.dumps({
            "event": {"principal_id": "alice", "space_id": "private", "entry_path": "commitments/pay-rent.md"},
            "message": "Due today: Pay rent",
        })
        code = machine.succeed(
            f"curl -s -o /dev/null -w '%{{http_code}}' -X POST -H 'Content-Type: application/json' -d {shlex.quote(payload)} http://127.0.0.1:8082/reminders"
        ).strip()
        assert code == "401", code
        code = machine.succeed(
            f"curl -s -o /dev/null -w '%{{http_code}}' -X POST -H 'Authorization: Bearer vm-push-secret' -H 'Content-Type: application/json' -d {shlex.quote(payload)} http://127.0.0.1:8082/reminders"
        ).strip()
        assert code == "404", code
        assert "Link code:" in as_operator("mnemosyne-cli link", "/tmp/alice.token")

    with subtest("configuration and data survive a restart"):
        machine.succeed("systemctl restart mnemosyne.service")
        machine.wait_for_open_port(8080)
        assert "Pay rent" in as_operator("mnemosyne-cli commitments", "/tmp/alice.token")
        assert "spaces/private" in as_operator("mnemosyne-cli admin show")
        machine.succeed("git -c safe.directory='*' -C /var/lib/mnemosyne/spaces/private log --oneline | grep pay-rent > /dev/null")
  '';
}
