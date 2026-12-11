{
  description = "cake: cut a wip commit into slices plus a fridge; ice proves that nothing is lost or doubled";
  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixpkgs-unstable";
  # crane builds the dependencies as their own derivation (buildDepsOnly). It keys on Cargo.toml and Cargo.lock only,
  # so a change to cake's own code rebuilds just the workspace crates; jj-lib, gix and the rest come from the store
  # (or a binary cache) as long as Cargo.lock is unchanged.
  inputs.crane.url = "github:ipetkov/crane/v0.24.0";
  outputs = { self, nixpkgs, crane }:
    let
      systems = [ "aarch64-darwin" "x86_64-darwin" "aarch64-linux" "x86_64-linux" ];
      forAll = f: nixpkgs.lib.genAttrs systems (s: f nixpkgs.legacyPackages.${s});
      build = pkgs:
        let
          craneLib = crane.mkLib pkgs;
          # The whole tree: tests read files beyond the Rust sources. The deps derivation still sees only the
          # Cargo manifests (crane's mkDummySrc filters the path), so editing anything else leaves it alone.
          common = {
            pname = "cake";
            version = "0.1.0";
            src = ./.;
            strictDeps = true;
          };
          deps = craneLib.buildDepsOnly common;
        in {
          inherit deps;
          default = craneLib.buildPackage (common // {
            cargoArtifacts = deps;
            # crane's dummy manifests drop `required-features`, so the deps carry an empty stand-in `fakehub`. Cargo
            # does not rebuild it here (feature `fake` is off), and tests/cake.rs would run it instead of skipping.
            preBuild = "rm -f target/release/fakehub";
            # (no ps: the run records read a pid's start time and command line from /proc on
            # Linux, and macOS has its own /bin/ps; crates/cake/src/runs.rs)
            nativeCheckInputs = [ pkgs.git ];
          });
        };
    in {
      packages = forAll (pkgs:
        let b = build pkgs; in {
          inherit (b) default;
          # The dependencies alone: what CI pushes to the binary cache so a machine build skips compiling them.
          deps = b.deps;
        });
      # `cake hub proxy` as a per-user service (nix/hm-module.nix): services.cake-hub, a launchd agent on darwin and a
      # systemd user service on Linux. It changes no caller; switching callers over is the owner's home config.
      homeManagerModules.cake-hub = import ./nix/hm-module.nix { inherit self; };
      # the module evaluated against stub options, on darwin and Linux (home-manager is not an input); `nix flake check
      # --no-build` runs every expectation, since they are checked while the flake is evaluated
      checks = forAll (pkgs: {
        hm-module-eval = import ./nix/hm-module-check.nix {
          inherit pkgs;
          module = self.homeManagerModules.cake-hub;
        };
      });
    };
}
