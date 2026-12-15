# Production Nix package: the `memory-server` daemon, the `memory-cli` client
# and the optional `memory-web` UI.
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
  pname = "memory";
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
    "memory-server"
    "--package"
    "memory-cli"
    "--package"
    "memory-web"
  ];

  # Formatting, clippy, and workspace tests run in `deploy/workspace-check.nix`.
  doCheck = false;

  meta = {
    description = "Always-on OKF-in-git memory and knowledge-sharing service (REST + MCP, CLI, web UI)";
    mainProgram = "memory-server";
  };
}
