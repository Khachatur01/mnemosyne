# NixOS VM test: the module starts memory-server and memory-web under their
# systemd hardening with no configuration at all; a member of the `memory`
# group takes the first admin token and configures everything through the
# admin API (a space, a user and their token, models, a reminder channel).
# Then the user works through the CLI and the web UI, a reminder reaches the
# journal, and it all survives a restart.
{
  pkgs,
  memoryModule,
  memoryPackage,
}:
pkgs.testers.runNixOSTest {
  name = "memory";

  nodes.machine = {
    imports = [ memoryModule ];

    services.memory = {
      enable = true;
      package = memoryPackage;
      web.enable = true;
    };

    users.users.operator = {
      isNormalUser = true;
      extraGroups = [ "memory" ];
    };
    users.users.outsider.isNormalUser = true;
    environment.systemPackages = [ pkgs.git ];
  };

  testScript = ''
    import json
    import shlex

    def as_operator(command, token_file="/var/lib/memory/admin.token"):
        return machine.succeed(
            "su - operator -c " + shlex.quote(f"MEMORY_TOKEN_FILE={token_file} {command}")
        )

    def administer(action):
        return json.loads(as_operator("memory-cli --json admin apply " + shlex.quote(json.dumps(action))))

    machine.wait_for_unit("memory.service")
    machine.wait_for_unit("memory-web.service")
    machine.wait_for_open_port(8080)
    machine.wait_for_open_port(8081)

    with subtest("the first admin token is readable by the memory group only"):
        machine.wait_for_file("/var/lib/memory/admin.token")
        assert "Administrator (admin, user)" in as_operator("memory-cli whoami")
        machine.fail("su - outsider -c 'cat /var/lib/memory/admin.token'")
        machine.fail("su - operator -c 'cat /var/lib/memory/master.key'")
        machine.fail("su - operator -c 'ls /var/lib/memory/spaces'")
        assert "http://127.0.0.1:8080" in machine.succeed("su - operator -c 'echo $MEMORY_URL'")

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
        administer({"action": "put_model_provider", "name": "offline", "kind": "hashing"})
        administer({"action": "route_task", "task": "embed", "route": {"provider": "offline", "model": "hashing"}})
        administer({"action": "put_channel", "name": "journal", "kind": "log"})
        outcome = administer({"action": "set_reminder_schedule", "tick_seconds": 2})
        assert outcome["revision"] >= 6, outcome
        assert "/var/lib/memory/spaces/private" in as_operator("memory-cli admin show")

    with subtest("the new user works at once"):
        alice = "/tmp/alice.token"
        assert "Alice (alice, user)" in as_operator("memory-cli whoami", alice)
        today = machine.succeed("date +%F").strip()
        as_operator(f"memory-cli remember --space private --type commitment --title 'Pay rent' --body 'Monthly.' --due {today}", alice)
        as_operator("memory-cli inbox accept private inbox/pay-rent.md", alice)
        assert "Pay rent" in as_operator("memory-cli commitments", alice)
        assert "Pay rent" in as_operator("memory-cli search rent", alice)
        as_operator("memory-cli notify set --enable --channel journal --at 00:00", alice)
        machine.fail("su - operator -c 'MEMORY_TOKEN_FILE=/tmp/alice.token memory-cli admin show'")

    with subtest("the scheduler delivers a due-today reminder to the journal"):
        machine.wait_until_succeeds(
            "journalctl -u memory.service | grep -q 'reminder for alice: Due today'", timeout=60
        )

    with subtest("the web UI serves the app and passes API calls through"):
        index = machine.succeed("curl -fsS -D - http://127.0.0.1:8081/")
        assert "admin.js" in index
        assert "content-security-policy" in index.lower()
        admin = machine.succeed("cat /var/lib/memory/admin.token").strip()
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

    with subtest("configuration and data survive a restart"):
        machine.succeed("systemctl restart memory.service")
        machine.wait_for_open_port(8080)
        assert "Pay rent" in as_operator("memory-cli commitments", "/tmp/alice.token")
        assert "/var/lib/memory/spaces/private" in as_operator("memory-cli admin show")
        machine.succeed("git -c safe.directory='*' -C /var/lib/memory/spaces/private log --oneline | grep pay-rent > /dev/null")
  '';
}
