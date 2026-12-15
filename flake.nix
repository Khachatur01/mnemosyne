{
  description = "Memory: an automated memory and knowledge-sharing service (OKF in git, Rust)";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-26.05";
    rust-overlay = {
      url = "github:oxalica/rust-overlay";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };

  outputs =
    {
      self,
      nixpkgs,
      rust-overlay,
      ...
    }:
    let
      system = "x86_64-linux";
      pkgs = import nixpkgs {
        inherit system;
        overlays = [ rust-overlay.overlays.default ];
      };
      rustToolchain = pkgs.rust-bin.stable.latest.default.override {
        extensions = [
          "clippy"
          "rustfmt"
          "rust-src"
        ];
      };
      memoryPackage = pkgs.callPackage ./deploy/package.nix {
        inherit rustToolchain;
      };
      # The service module, defaulting to this flake's package.
      memoryModule = {
        imports = [ ./deploy/memory.nix ];
        services.memory.package = nixpkgs.lib.mkDefault self.packages.${system}.memory;
      };
    in
    {
      packages.${system} = {
        default = memoryPackage;
        memory = memoryPackage;
      };

      checks.${system} = {
        package = memoryPackage;
        vm = import ./deploy/vm-test.nix {
          inherit pkgs memoryModule memoryPackage;
        };
        workspace = pkgs.callPackage ./deploy/workspace-check.nix {
          inherit rustToolchain;
        };
      };

      nixosModules = {
        default = memoryModule;
        memory = memoryModule;
      };

      devShells.${system}.default = pkgs.mkShell {
        packages = [
          rustToolchain
          pkgs.git
          pkgs.pkg-config
          pkgs.cmake
        ];
      };

      formatter.${system} = pkgs.nixfmt;
    };
}
