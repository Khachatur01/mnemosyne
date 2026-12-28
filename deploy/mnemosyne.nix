# NixOS module: `mnemosyne-server` as a hardened system service, plus the
# optional `mnemosyne-web` UI and `mnemosyne-telegram` bot in front of it.
#
# Nix only says where the service runs. Its configuration (models, delivery
# channels, entry types) lives in /var/lib/mnemosyne and changes through the
# admin API: the web UI, REST `/v1/admin`, MCP `administer` or
# `mnemosyne-cli admin`. The service has one user, its owner: on first start the
# server writes the owner token to /var/lib/mnemosyne/admin.token, readable by
# the `mnemosyne` group, and keeps its canonical Turso store (memory.turso),
# attachments, raw archive, and configuration in /var/lib/mnemosyne.
{
  config,
  lib,
  ...
}:
let
  cfg = config.services.mnemosyne;
  stateDirectory = "/var/lib/mnemosyne";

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
  options.services.mnemosyne = {
    enable = lib.mkEnableOption "Mnemosyne, the memory and knowledge service (mnemosyne-server)";

    package = lib.mkOption {
      type = lib.types.package;
      description = "Package providing `mnemosyne-server`, `mnemosyne-cli`, `mnemosyne-web` and `mnemosyne-telegram`.";
    };

    listenAddress = lib.mkOption {
      type = lib.types.str;
      default = "127.0.0.1:8080";
      description = "Address and port mnemosyne-server listens on.";
    };

    extraWritablePaths = lib.mkOption {
      type = lib.types.listOf lib.types.str;
      default = [ ];
      example = [ "/srv/notes" ];
      description = ''
        Directories outside ${stateDirectory} the service may also write to.
        It can write nowhere else.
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
      description = "Put `mnemosyne-cli` on the system path and point `MNEMOSYNE_URL` at the server.";
    };

    url = lib.mkOption {
      type = lib.types.str;
      default = "http://${cfg.listenAddress}";
      defaultText = lib.literalExpression ''"http://''${listenAddress}"'';
      description = "URL clients on this host use to reach the server.";
    };

    web = {
      enable = lib.mkEnableOption "the Mnemosyne web UI (mnemosyne-web)";

      listenAddress = lib.mkOption {
        type = lib.types.str;
        default = "127.0.0.1:8081";
        description = "Address and port mnemosyne-web listens on.";
      };

      upstream = lib.mkOption {
        type = lib.types.str;
        default = cfg.url;
        defaultText = lib.literalExpression "config.services.mnemosyne.url";
        description = "URL of mnemosyne-server, as seen from mnemosyne-web.";
      };

      timeoutSeconds = lib.mkOption {
        type = lib.types.ints.positive;
        default = 300;
        description = "Seconds one API call may take (capture waits for the model).";
      };
    };

    telegram = {
      enable = lib.mkEnableOption ''
        the Mnemosyne Telegram bot (mnemosyne-telegram). It is configured on
        its own page at `http://<listenAddress>/`: sign in with the owner
        token, set the bot token from @BotFather, pair chats and send
        trigger attention events to it'';

      listenAddress = lib.mkOption {
        type = lib.types.str;
        default = "127.0.0.1:8082";
        description = "Address and port of the bot's page, its API and its attention endpoint.";
      };

      upstream = lib.mkOption {
        type = lib.types.str;
        default = cfg.url;
        defaultText = lib.literalExpression "config.services.mnemosyne.url";
        description = "URL of mnemosyne-server, as seen from mnemosyne-telegram.";
      };

      botTokenFile = lib.mkOption {
        type = lib.types.nullOr lib.types.path;
        default = null;
        description = ''
          Optional. A Telegram bot token the bot takes over when it has none
          yet; it is otherwise set on the bot's page, and changes made there
          win.
        '';
      };

      pushSecretFile = lib.mkOption {
        type = lib.types.nullOr lib.types.path;
        default = null;
        description = ''
          Optional. An attention push secret the bot takes over when it has
          none yet, so a webhook channel already set up with it keeps
          working. Otherwise the bot makes its own, and its page sets up the
          channel.
        '';
      };

      telegramApiUrl = lib.mkOption {
        type = lib.types.str;
        default = "https://api.telegram.org";
        description = "Base URL of the Telegram Bot API.";
      };
    };
  };

  config = lib.mkIf cfg.enable {
    users.users.mnemosyne = {
      isSystemUser = true;
      group = "mnemosyne";
      home = stateDirectory;
      description = "Mnemosyne memory and knowledge service";
    };
    users.groups.mnemosyne = { };

    environment.systemPackages = lib.mkIf cfg.installCli [ cfg.package ];
    environment.sessionVariables = lib.mkIf cfg.installCli { MNEMOSYNE_URL = cfg.url; };

    systemd.services.mnemosyne = {
      description = "Mnemosyne memory and knowledge service";
      wantedBy = [ "multi-user.target" ];
      after = [ "network-online.target" ];
      wants = [ "network-online.target" ];
      environment = {
        HOME = stateDirectory;
        MNEMOSYNE_STATE_DIR = stateDirectory;
        MNEMOSYNE_LISTEN = cfg.listenAddress;
      };
      serviceConfig = hardening // {
        Type = "simple";
        User = "mnemosyne";
        Group = "mnemosyne";
        ExecStart = "${cfg.package}/bin/mnemosyne-server";
        EnvironmentFile = lib.mkIf (cfg.environmentFile != null) [ cfg.environmentFile ];
        Restart = "on-failure";
        RestartSec = 5;
        StateDirectory = "mnemosyne";
        StateDirectoryMode = "0750";
        UMask = "0077";
        ReadWritePaths = map (path: "-${path}") cfg.extraWritablePaths;
      };
    };

    systemd.services.mnemosyne-web = lib.mkIf cfg.web.enable {
      description = "Mnemosyne web UI";
      wantedBy = [ "multi-user.target" ];
      after = [ "mnemosyne.service" ];
      environment = {
        MNEMOSYNE_WEB_LISTEN = cfg.web.listenAddress;
        MNEMOSYNE_URL = cfg.web.upstream;
        MNEMOSYNE_WEB_TIMEOUT_SECONDS = toString cfg.web.timeoutSeconds;
      };
      serviceConfig = hardening // {
        Type = "simple";
        DynamicUser = true;
        ExecStart = "${cfg.package}/bin/mnemosyne-web";
        Restart = "on-failure";
        RestartSec = 5;
      };
    };

    systemd.services.mnemosyne-telegram = lib.mkIf cfg.telegram.enable {
      description = "Mnemosyne Telegram bot";
      wantedBy = [ "multi-user.target" ];
      after = [
        "mnemosyne.service"
        "network-online.target"
      ];
      wants = [ "network-online.target" ];
      environment = {
        MNEMOSYNE_URL = cfg.telegram.upstream;
        MNEMOSYNE_TELEGRAM_LISTEN = cfg.telegram.listenAddress;
        MNEMOSYNE_TELEGRAM_STATE_DIR = "/var/lib/mnemosyne-telegram";
        MNEMOSYNE_TELEGRAM_API_URL = cfg.telegram.telegramApiUrl;
      }
      // lib.optionalAttrs (cfg.telegram.botTokenFile != null) {
        MNEMOSYNE_TELEGRAM_BOT_TOKEN_FILE = "%d/bot-token";
      }
      // lib.optionalAttrs (cfg.telegram.pushSecretFile != null) {
        MNEMOSYNE_TELEGRAM_PUSH_SECRET_FILE = "%d/push-secret";
      };
      serviceConfig = hardening // {
        Type = "simple";
        DynamicUser = true;
        StateDirectory = "mnemosyne-telegram";
        StateDirectoryMode = "0700";
        UMask = "0077";
        LoadCredential =
          lib.optional (
            cfg.telegram.botTokenFile != null
          ) "bot-token:${toString cfg.telegram.botTokenFile}"
          ++ lib.optional (
            cfg.telegram.pushSecretFile != null
          ) "push-secret:${toString cfg.telegram.pushSecretFile}";
        ExecStart = "${cfg.package}/bin/mnemosyne-telegram";
        Restart = "on-failure";
        RestartSec = 5;
      };
    };
  };
}
