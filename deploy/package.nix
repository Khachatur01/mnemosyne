# Production Nix package: the `mnemosyne-server` daemon, the `mnemosyne-cli` client
# and the optional `mnemosyne-web` UI.
{
  lib,
  pkgs,
  rustToolchain,
}:
let
  rustPlatform = pkgs.makeRustPlatform {
    cargo = rustToolchain;
    rustc = rustToolchain;
  };
  root = ../.;
in
rustPlatform.buildRustPackage {
  pname = "mnemosyne";
  version = "0.1.0";

  src = lib.fileset.toSource {
    inherit root;
    fileset = lib.fileset.unions [
      (root + "/Cargo.toml")
      (root + "/Cargo.lock")
      (root + "/crates")
      (root + "/migrations")
    ];
  };

  cargoLock.lockFile = ../Cargo.lock;

  nativeBuildInputs = [
    pkgs.pkg-config
    pkgs.cmake
  ];

  cargoBuildFlags = [
    "--package"
    "mnemosyne-server"
    "--package"
    "mnemosyne-cli"
    "--package"
    "mnemosyne-web"
    "--package"
    "mnemosyne-telegram"
  ];

  # Formatting, clippy, and workspace tests run in `deploy/workspace-check.nix`.
  doCheck = false;

  meta = {
    description = "Mnemosyne: always-on OKF-in-git memory and knowledge-sharing service (REST + MCP, CLI, web UI)";
    mainProgram = "mnemosyne-server";
  };
}
