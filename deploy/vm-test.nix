# NixOS VM test: the module starts mnemosyne-server and mnemosyne-web under their
# systemd hardening with no configuration at all; a member of the `mnemosyne`
# group takes the owner token and configures models and a reminder channel
# through the admin API. Then the owner works through the CLI and the web UI, a
# reminder reaches the journal, and it all survives a restart.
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
    environment.systemPackages = [ pkgs.git ];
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

    with subtest("the owner token is readable by the mnemosyne group only"):
        machine.wait_for_file("/var/lib/mnemosyne/admin.token")
        assert "The token works." in as_operator("mnemosyne-cli whoami")
        machine.fail("su - outsider -c 'cat /var/lib/mnemosyne/admin.token'")
        machine.fail("su - operator -c 'cat /var/lib/mnemosyne/master.key'")
        machine.fail("su - operator -c 'ls /var/lib/mnemosyne/vault'")
        assert "http://127.0.0.1:8080" in machine.succeed("su - operator -c 'echo $MNEMOSYNE_URL'")

    with subtest("everything is configured through the admin API"):
        administer({"action": "set_owner_names", "names": ["Alice"]})
        administer({"action": "put_model_provider", "name": "local", "adapter": "openai-compatible", "base_url": "http://127.0.0.1:11434/v1"})
        administer({"action": "put_channel", "name": "journal", "kind": "log"})
        outcome = administer({"action": "set_reminder_schedule", "tick_seconds": 2})
        assert outcome["revision"] >= 5, outcome
        assert "Owner names: Alice" in as_operator("mnemosyne-cli admin show")

    with subtest("the owner works at once"):
        today = machine.succeed("date +%F").strip()
        as_operator(f"mnemosyne-cli remember --type commitment --title 'Pay rent' --body 'Monthly.' --due {today}")
        as_operator("mnemosyne-cli inbox accept inbox/pay-rent.md")
        assert "Pay rent" in as_operator("mnemosyne-cli commitments")
        assert "Pay rent" in as_operator("mnemosyne-cli search rent")
        as_operator("mnemosyne-cli notify set --enable --channel journal --at 00:00")

    with subtest("the scheduler delivers a due-today reminder to the journal"):
        machine.wait_until_succeeds(
            "journalctl -u mnemosyne.service | grep -q 'reminder: Due today'", timeout=60
        )

    with subtest("the web UI serves the app and passes API calls through"):
        index = machine.succeed("curl -fsS -D - http://127.0.0.1:8081/")
        assert "admin.js" in index
        assert "content-security-policy" in index.lower()
        owner = machine.succeed("cat /var/lib/mnemosyne/admin.token").strip()
        session = json.loads(machine.succeed(
            f"curl -fsS -H 'Authorization: Bearer {owner}' http://127.0.0.1:8081/api/v1/session"
        ))
        assert session["reminders_available"] is True, session
        overview = json.loads(machine.succeed(
            f"curl -fsS -H 'Authorization: Bearer {owner}' http://127.0.0.1:8081/api/v1/admin"
        ))
        assert overview["settings"]["reminders"]["tick_seconds"] == 2
        machine.fail("curl -fsS http://127.0.0.1:8081/api/v1/session")
        machine.fail("curl -fsS -X POST http://127.0.0.1:8081/api/mcp")

    with subtest("the telegram bot runs hardened, has its own page and enforces its push secret"):
        health = json.loads(machine.succeed("curl -fsS http://127.0.0.1:8082/healthz"))
        assert health["status"] == "ok", health
        payload = json.dumps({
            "event": {"entry_path": "commitments/pay-rent.md"},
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
        assert "Pay rent" in as_operator("mnemosyne-cli commitments")
        assert "Owner names: Alice" in as_operator("mnemosyne-cli admin show")
        machine.succeed("git -c safe.directory='*' -C /var/lib/mnemosyne/vault log --oneline | grep pay-rent > /dev/null")
  '';
}
