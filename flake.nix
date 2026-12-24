# Hermetic builds per ADR-019 Phase 2 (specs/ADRs/ in this repo).
#
# Design notes:
# - Toolchain comes from rust-toolchain.toml via fenix — the SAME file that
#   pins the rustup dev flow, so there is one source of truth per repo.
# - nixpkgs/crane/fenix are pinned by hash in flake.lock; branch names only
#   matter at deliberate update time (`nix flake update`).
# - Nix builds have no .git, so build.rs stamps report "unknown" here — the
#   flake.lock + store path is the reproducible identity for hermetic builds.
#   Cargo-built binaries (the deploy path today) carry real git SHA stamps.
# - Cross-builds for aarch64 (sovnode) are deferred: dep tree verified
#   cross-clean (no aws-lc-rs, ring only), wiring needs fenix target
#   extension + cross-cc plumbing — own increment, see ADR-019 Phase 2 log.
{
  description = "crabjar — hermetic Rust builds (ADR-019 Phase 2)";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixpkgs-unstable";
    fenix = {
      url = "github:nix-community/fenix";
      inputs.nixpkgs.follows = "nixpkgs";
    };
    crane.url = "github:ipetkov/crane";
  };

  outputs = { self, nixpkgs, fenix, crane, ... }:
    let
      systems = [ "x86_64-linux" "aarch64-linux" ];
      perSystem = system:
        let
          pkgs = nixpkgs.legacyPackages.${system};

          # Exact toolchain from rust-toolchain.toml (1.97.1 + rustfmt/clippy).
          # Hash is of the channel manifest; component hashes derive from it.
          toolchain = fenix.packages.${system}.fromToolchainFile {
            file = ./rust-toolchain.toml;
            sha256 = "sha256-A1abGIbOtcBSdrUMhDGrER3pRM1hQP4fp9gh3Y4PKc8=";
          };

          craneLib = (crane.mkLib pkgs).overrideToolchain toolchain;

          # Source = the flake's own git-tracked copy (`self`), NOT a worktree
          # filter: crane's cleanCargoSource whitelists cargo-relevant files and
          # drops data files pulled in via include_str! (guard's schema.sql,
          # pesti-structural's *.peg grammars — verified 2026-12-24), while a
          # naive worktree filter would copy gitignored secrets vaults and state
          # DBs into the store. `self` has git-tracking semantics by construction:
          # tracked data files in, ignored junk out. No .git inside → build.rs
          # stamps report "unknown" here (flake.lock is the identity).
          src = self;

          commonArgs = {
            inherit src;
            strictDeps = true;
            # openssl-sys (via native-tls somewhere in the tree) needs these in
            # the sandbox — nixpkgs pins them, so the build stays hermetic.
            nativeBuildInputs = [ pkgs.pkg-config ];
            buildInputs = [ pkgs.openssl ];
          };

          # Per-member dependency artifacts: minimal compile set, and nix's
          # content-addressing shares identical crate builds across members.
          mkFleetBin = pname:
            let
              cargoArtifacts = craneLib.buildDepsOnly (commonArgs // {
                pname = "${pname}-deps";
                version = "0.14.1";
                cargoBuildExtraArgs = "-p ${pname}";
              });
            in
            craneLib.buildPackage (commonArgs // {
              inherit pname cargoArtifacts;
              version = "0.14.1";
              cargoBuildExtraArgs = "-p ${pname}";
              # Artifact production only — tests run in the cargo/CI flow and a
              # future `checks` attribute, not in every build. (Sandbox lacks a
              # system CA store; env-dependent tests would need pkgs.cacert.)
              doCheck = false;
            });
        in
        {
          packages = {
            crabjar-worker = mkFleetBin "crabjar-worker";
            crabjar-conductor = mkFleetBin "crabjar-conductor";
          };
          devShells.default = craneLib.devShell {
            packages = [ toolchain pkgs.git ];
            # fenix's prebuilt rustc links libz.so.1 by bare SONAME; the build
            # sandbox resolves it via stdenv, but a dev shell needs it explicit.
            shellHook = # sh
              ''
                export LD_LIBRARY_PATH="${pkgs.zlib.out}/lib''${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
              '';
          };
        };
      all = nixpkgs.lib.genAttrs systems perSystem;
    in
    {
      packages = nixpkgs.lib.mapAttrs (_s: out: out.packages) all;
      devShells = nixpkgs.lib.mapAttrs (_s: out: out.devShells) all;
    };
}