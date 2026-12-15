# Hermetic workspace verification (`nix flake check`): checks formatting,
# clippy (-D warnings) across all targets, and the full test suite offline.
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
  pname = "mnemosyne-workspace-check";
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

  buildPhase = ''
    runHook preBuild
    cargo fmt --all --check
    cargo clippy --workspace --all-targets --offline -- -D warnings
    runHook postBuild
  '';

  checkPhase = ''
    runHook preCheck
    cargo test --workspace --offline
    runHook postCheck
  '';

  installPhase = ''
    runHook preInstall
    mkdir -p "$out"
    runHook postInstall
  '';
}
