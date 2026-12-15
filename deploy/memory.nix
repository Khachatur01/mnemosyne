# NixOS module: `memory-server` as a hardened system service, and the
# optional `memory-web` UI in front of it.
#
# Nix only says where the service runs. Its configuration (spaces, people,
# tokens, models, reminder channels) lives in /var/lib/memory and changes
# through the admin API: the web UI, REST `/v1/admin`, MCP `administer` or
# `memory-cli admin`. On first start the server creates an `admin` user and
# writes its token to /var/lib/memory/admin.token, readable by the `memory`
# group.
{
  config,
  lib,
  ...
}:
let
  cfg = config.services.memory;
  stateDirectory = "/var/lib/memory";

  hardening = {
    CapabilityBoundingSet = "";
    LockPersonality = true;
    MemoryDenyWriteExecute = true;
    NoNewPrivileges = true;
    PrivateDevices = true;
    PrivateTmp = true;
    ProtectClock = true;
    ProtectControlGroups = true;
    ProtectHome = true;
    ProtectHostname = true;
    ProtectKernelLogs = true;
    ProtectKernelModules = true;
    ProtectKernelTunables = true;
    ProtectProc = "invisible";
    ProtectSystem = "strict";
    RestrictAddressFamilies = [
      "AF_INET"
      "AF_INET6"
      "AF_UNIX"
    ];
    RestrictNamespaces = true;
    RestrictRealtime = true;
    RestrictSUIDSGID = true;
    SystemCallArchitectures = "native";
    SystemCallFilter = [
      "@system-service"
      "~@privileged"
    ];
  };
in
{
  options.services.memory = {
    enable = lib.mkEnableOption "the memory knowledge service (memory-server)";

    package = lib.mkOption {
      type = lib.types.package;
      description = "Package providing `memory-server`, `memory-cli` and `memory-web`.";
    };

    listenAddress = lib.mkOption {
      type = lib.types.str;
      default = "127.0.0.1:8080";
      description = "Address and port memory-server listens on.";
    };

    extraWritablePaths = lib.mkOption {
      type = lib.types.listOf lib.types.str;
      default = [ ];
      example = [ "/srv/notes" ];
      description = ''
        Directories outside ${stateDirectory} where spaces may keep their
        repositories. The service can write nowhere else.
      '';
    };

    environmentFile = lib.mkOption {
      type = lib.types.nullOr lib.types.path;
      default = null;
      description = ''
        Environment file, for providers or channels configured to read a
        secret from a variable (`api_key_env`, `bearer_token_env`). Secrets
        entered through the admin API need nothing here.
      '';
    };

    installCli = lib.mkOption {
      type = lib.types.bool;
      default = true;
      description = "Put `memory-cli` on the system path and point `MEMORY_URL` at the server.";
    };

    url = lib.mkOption {
      type = lib.types.str;
      default = "http://${cfg.listenAddress}";
      defaultText = lib.literalExpression ''"http://''${listenAddress}"'';
      description = "URL clients on this host use to reach the server.";
    };

    web = {
      enable = lib.mkEnableOption "the memory web UI (memory-web)";

      listenAddress = lib.mkOption {
        type = lib.types.str;
        default = "127.0.0.1:8081";
        description = "Address and port memory-web listens on.";
      };

      upstream = lib.mkOption {
        type = lib.types.str;
        default = cfg.url;
        defaultText = lib.literalExpression "config.services.memory.url";
        description = "URL of memory-server, as seen from memory-web.";
      };

      timeoutSeconds = lib.mkOption {
        type = lib.types.ints.positive;
        default = 300;
        description = "Seconds one API call may take (ingestion waits for the model).";
      };
    };
  };

  config = lib.mkIf cfg.enable {
    users.users.memory = {
      isSystemUser = true;
      group = "memory";
      home = stateDirectory;
      description = "memory knowledge service";
    };
    users.groups.memory = { };

    environment.systemPackages = lib.mkIf cfg.installCli [ cfg.package ];
    environment.sessionVariables = lib.mkIf cfg.installCli { MEMORY_URL = cfg.url; };

    systemd.services.memory = {
      description = "memory knowledge service";
      wantedBy = [ "multi-user.target" ];
      after = [ "network-online.target" ];
      wants = [ "network-online.target" ];
      environment = {
        HOME = stateDirectory;
        MEMORY_STATE_DIR = stateDirectory;
        MEMORY_LISTEN = cfg.listenAddress;
      };
      serviceConfig = hardening // {
        Type = "simple";
        User = "memory";
        Group = "memory";
        ExecStart = "${cfg.package}/bin/memory-server";
        EnvironmentFile = lib.mkIf (cfg.environmentFile != null) [ cfg.environmentFile ];
        Restart = "on-failure";
        RestartSec = 5;
        StateDirectory = "memory";
        StateDirectoryMode = "0750";
        UMask = "0077";
        ReadWritePaths = map (path: "-${path}") cfg.extraWritablePaths;
      };
    };

    systemd.services.memory-web = lib.mkIf cfg.web.enable {
      description = "memory web UI";
      wantedBy = [ "multi-user.target" ];
      after = [ "memory.service" ];
      environment = {
        MEMORY_WEB_LISTEN = cfg.web.listenAddress;
        MEMORY_URL = cfg.web.upstream;
        MEMORY_WEB_TIMEOUT_SECONDS = toString cfg.web.timeoutSeconds;
      };
      serviceConfig = hardening // {
        Type = "simple";
        DynamicUser = true;
        ExecStart = "${cfg.package}/bin/memory-web";
        Restart = "on-failure";
        RestartSec = 5;
      };
    };
  };
}
