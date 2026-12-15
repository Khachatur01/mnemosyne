# Production Nix package building the `memory-server` daemon and `memory-cli` client.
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
  ];

  # Formatting, clippy, and workspace tests run in `deploy/workspace-check.nix`.
  doCheck = false;

  meta = {
    description = "Always-on OKF-in-git memory and knowledge-sharing service (REST + MCP)";
    mainProgram = "memory-server";
  };
}
