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
            # Gitoxide uses libcurl for in-process HTTPS mirror fetches.
            nativeBuildInputs = [ pkgs.pkg-config ];
            buildInputs = [ pkgs.curl pkgs.openssl ];
          };
          deps = craneLib.buildDepsOnly common;
          # The one git, ssh and gh cake's signed verbs may run: /nix/store paths fixed when cake is built, read with
          # option_env! (never from PATH, ~/.nix-profile or the caller's environment), so nothing writable at run time
          # chooses the tool. The binary carries the strings, so nix keeps the three in cake's closure. gh is nixpkgs'
          # real gh, not a host's wrapper. Only on the packages, not on `deps`: a new nixpkgs moves them, not the deps.
          tools = {
            CAKE_GIT_BIN = "${pkgs.git}/bin/git";
            CAKE_SSH_BIN = "${pkgs.openssh}/bin/ssh";
            CAKE_GH_BIN = "${pkgs.gh}/bin/gh";
            # The other tools the sealed verbs spawn, pinned the same way so none is found on PATH: the shell that runs a
            # hook line, tar and cp/chmod that move a tree, and ps/kill that look at and stop a run.
            CAKE_SH_BIN = "${pkgs.bash}/bin/sh";
            CAKE_TAR_BIN = "${pkgs.gnutar}/bin/tar";
            CAKE_CP_BIN = "${pkgs.coreutils}/bin/cp";
            CAKE_CHMOD_BIN = "${pkgs.coreutils}/bin/chmod";
            CAKE_KILL_BIN = "${pkgs.coreutils}/bin/kill";
            CAKE_PS_BIN = "${pkgs.procps}/bin/ps";
          };
        in {
          inherit deps;
          # What a consumer runs: the `cake` binary alone, with no test run. Flakes that only call cake (the per-wip
          # flakes `cut` generates) take this one; `default` is the whole workspace, no tests either (see below).
          # It shares `deps`, so only the `cake` crate compiles on a new commit, and CI pushes it to the binary cache.
          cli = craneLib.buildPackage (common // tools // {
            cargoArtifacts = deps;
            cargoExtraArgs = "-p cake --bin cake";
            doCheck = false;
            CAKE_BUILD_COMMIT = self.rev or "";
          });
          default = craneLib.buildPackage (common // tools // {
            cargoArtifacts = deps;
            # The commit `GET /healthz` reports (crates/cake/src/ui.rs `build_commit`): the sandbox has no git. Only here, not on
            # `deps`, so a new commit does not rebuild the dependencies. A dirty tree has no rev: empty, reported as null.
            CAKE_BUILD_COMMIT = self.rev or "";
            # crane's dummy manifests drop `required-features`, so the deps carry an empty stand-in `fakehub`. Cargo
            # does not rebuild it here (feature `fake` is off), and tests/cake.rs would run it instead of skipping.
            preBuild = "rm -f target/release/fakehub";
            # No test run in the package (2026-12-17): the tests run in cake's own CI, `unit` (the whole workspace),
            # `sign` and `standing` in .github/workflows/check.yml, on every pull request. Running them again here meant
            # every consumer (home's closure build) recompiled the tests in release and ran the suite before it could switch.
            doCheck = false;
          });
        };
      # The design system's Storybook as a static site, built from this commit alone: the parts this very cake writes
      # (`cake ui parts`), the component stories generated from them, then `storybook build`. A host serves the result
      # as it is, so what it shows is derived from the commit it pins and never built by hand. npm's packages come from
      # the lock: the hash below changes only when design/storybook/package-lock.json does, and is printed by
      #   nix run --inputs-from . nixpkgs#prefetch-npm-deps -- design/storybook/package-lock.json
      design = pkgs: cake:
        let fs = pkgs.lib.fileset; in
        pkgs.buildNpmPackage {
          pname = "cake-design";
          version = "0.1.0";
          # design/ and the images its stories show; nothing generated is in the flake's source (design/.gitignore)
          src = fs.toSource {
            root = ./.;
            fileset = fs.unions [ ./design ./assets ];
          };
          npmRoot = "design/storybook";
          npmDeps = pkgs.fetchNpmDeps {
            name = "cake-design-npm-deps";
            src = fs.toSource {
              root = ./design/storybook;
              fileset = fs.unions [ ./design/storybook/package.json ./design/storybook/package-lock.json ];
            };
            hash = "sha256-n2mexw0sR00wwM0cNBUp8YlVlMOMul8kq5w5sukgb+I=";
          };
          # as CI installs them (`npm ci --ignore-scripts`): no package's install script runs
          npmFlags = [ "--ignore-scripts" ];
          npmRebuildFlags = [ "--ignore-scripts" ];
          nativeBuildInputs = [ cake ];
          buildPhase = ''
            runHook preBuild
            cake ui parts --out design/parts
            cd design/storybook
            node scripts/generate-stories.mjs
            STORYBOOK_DISABLE_TELEMETRY=1 node_modules/.bin/storybook build -o "$out"
            # Storybook's note of when and with what it was built: no page reads it, and it differs every build
            rm -f "$out/project.json"
            runHook postBuild
          '';
          # the site is the whole output; there is no npm package to install
          installPhase = ''
            runHook preInstall
            test -f "$out/index.html" && test -f "$out/index.json"
            runHook postInstall
          '';
        };
    in {
      packages = forAll (pkgs:
        let b = build pkgs; in {
          inherit (b) default cli;
          # The dependencies alone: what CI pushes to the binary cache so a machine build skips compiling them.
          deps = b.deps;
          # The Storybook, built: `nix build .#design` (design/README.md).
          design = design pkgs b.default;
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
      } // nixpkgs.lib.optionalAttrs pkgs.stdenv.isLinux {
        # The packaged release cake (no test-tools feature), run in the sandbox with every tool the seal pins replaced
        # on PATH by one that records itself and fails, CAKE_GITHUB at a dead socket, and a gh config that sets
        # http_unix_socket. Four `cake land` calls must each refuse, with the words below, and leave no marker: a
        # marker means cake found a tool by name. The build user's passwd home is not writable or ours, so
        # nss_wrapper gives cake's getpwuid (account_home) the fake HOME, where the gh config is.
        packaged-seal =
          let cake = self.packages.${pkgs.stdenv.hostPlatform.system}.cli; in
          pkgs.runCommand "cake-packaged-seal" { nativeBuildInputs = [ pkgs.nss_wrapper ]; } ''
            export HOME="$TMPDIR/home" MARKERS="$TMPDIR/markers" FAKEBIN="$TMPDIR/fakebin"
            mkdir -p "$HOME/.config/gh" "$MARKERS" "$FAKEBIN"
            printf 'http_unix_socket: /nonexistent\n' > "$HOME/.config/gh/config.yml"
            # every tool the seal pins (CAKE_*_BIN: git gh ssh sh tar cp chmod kill ps), plus ssh-keygen, id and
            # chitin; each trap names touch by its store path, since PATH holds only the traps
            for t in git gh ssh sh tar cp chmod kill ps ssh-keygen id chitin chitin-se; do
              printf '#!%s\n%s "%s/%s"\nexit 1\n' "${pkgs.runtimeShell}" "${pkgs.coreutils}/bin/touch" "$MARKERS" "$t" > "$FAKEBIN/$t"
              chmod +x "$FAKEBIN/$t"
            done
            # the traps must mark: run each once as cake would find it (PATH only the traps), then clear the markers
            for t in "$FAKEBIN"/*; do
              env -i PATH="$FAKEBIN" "$t" || true
              [ -e "$MARKERS/$(basename "$t")" ] || { echo "packaged-seal: trap $(basename "$t") left no marker" >&2; exit 1; }
            done
            rm -f "$MARKERS"/*
            echo "seal:x:$(id -u):$(id -g)::$HOME:/bin/sh" > "$TMPDIR/passwd"
            echo "seal:x:$(id -g):" > "$TMPDIR/group"
            fail() { echo "packaged-seal: $*" >&2; exit 1; }
            # run <expected-pattern> <cake land arguments...>
            run() {
              want=$1; shift
              rc=0
              said=$(env -i PATH="$FAKEBIN" HOME="$HOME" CAKE_GITHUB=unix:/nonexistent.sock \
                LD_PRELOAD=${pkgs.nss_wrapper}/lib/libnss_wrapper.so NSS_WRAPPER_PASSWD="$TMPDIR/passwd" NSS_WRAPPER_GROUP="$TMPDIR/group" \
                ${cake}/bin/cake land "$@" 2>&1) || rc=$?
              echo "cake land $*: exit $rc: $said"
              [ "$rc" -ne 0 ] || fail "cake land $* exited 0"
              echo "$said" | grep -qE "$want" || fail "cake land $*: no message matching: $want"
              [ -z "$(ls -A "$MARKERS")" ] || fail "cake land $* ran a tool off PATH: $(ls "$MARKERS")"
            }
            run 'gh config sets http_unix_socket|needs the pinned gh' --github-repo o/r --prs 1
            run 'needs pinned key' --github-repo o/r --prs 1 --signer github
            run 'needs the pinned gh' --github-repo o/r --prs 1 --github unix:/x
            run 'needs a pinned chitin and state dir' --github-repo o/r --prs 1 --approval x
            touch "$out"
          '';
      });
    };
}
