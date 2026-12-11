# checks.<system>.hm-module-eval: homeManagerModules.cake-hub evaluated with lib.evalModules against stub options
# (home-manager is not an input of this flake), on darwin and on Linux. Every expectation is checked while the flake is
# evaluated, so `nix flake check --no-build` fails on one that does not hold; the derivation itself is an empty file.
# The stubs declare only the options the module sets or reads, typed loosely: this proves what the module defines,
# not that home-manager accepts it.
{ pkgs, module }:
let
  inherit (pkgs) lib;
  home = "/home/u";
  # a stand-in cake: a derivation in name only, so nothing is built or fetched
  cake = {
    type = "derivation";
    name = "cake";
    outPath = "/nix/store/00000000000000000000000000000000-cake";
  };
  stubs = {
    options = {
      home.homeDirectory = lib.mkOption { type = lib.types.str; default = home; };
      home.activation = lib.mkOption { type = lib.types.attrsOf lib.types.anything; default = { }; };
      xdg.stateHome = lib.mkOption { type = lib.types.str; default = "${home}/.local/state"; };
      xdg.configHome = lib.mkOption { type = lib.types.str; default = "${home}/.config"; };
      launchd.agents = lib.mkOption { type = lib.types.attrsOf lib.types.anything; default = { }; };
      systemd.user.services = lib.mkOption { type = lib.types.attrsOf lib.types.anything; default = { }; };
      assertions = lib.mkOption { type = lib.types.listOf lib.types.anything; default = [ ]; };
    };
  };
  on = darwin: pkgs // {
    stdenv = pkgs.stdenv // {
      hostPlatform = pkgs.stdenv.hostPlatform // { isDarwin = darwin; isLinux = !darwin; };
    };
  };
  evalWith = darwin: extra: settings: (lib.evalModules {
    modules = [
      stubs
      module
      extra
      { services.cake-hub = { package = cake; ghPackage = null; } // settings; }
    ];
    specialArgs.pkgs = on darwin;
  }).config;
  eval = darwin: evalWith darwin { };

  socket = "${home}/.local/state/cake-hub/github.sock";
  log = "${home}/.local/state/cake-hub/hub.log";
  proxy = [ "${cake.outPath}/bin/cake" "hub" "proxy" "--socket" socket ];
  unsetTokens = [ "/usr/bin/env" "-u" "GH_TOKEN" "-u" "GITHUB_TOKEN" ];

  mac = eval true { enable = true; extraArgs = [ "--listen" "127.0.0.1:8787" ]; };
  agent = mac.launchd.agents.cake-hub;
  linux = eval false { enable = true; ghConfigDir = "${home}/.local/state/cake-hub/gh"; };
  unit = linux.systemd.user.services.cake-hub;
  off = eval true { };
  offLinux = eval false { };
  clash = eval false { enable = true; ghConfigDir = "${home}/.config/gh"; };
  clashes = map (d: eval false { enable = true; ghConfigDir = d; })
    [ "${home}/.config/gh/" "${home}/.config//gh" "${home}/./.config/gh/." ];
  near = eval false { enable = true; ghConfigDir = "${home}/.config/gh-hub/"; };
  # paths systemd would read otherwise: a specifier (%h), a variable ($x), a space, a quote and a backslash
  odd = (evalWith false { xdg.configHome = ''/c/50%h "q" \b''; } {
    enable = true;
    stateDir = "/s/50%h $x";
  }).systemd.user.services.cake-hub.Service;

  expect = {
    "darwin: a launchd agent runs the hub on the default socket with the extra args" =
      agent.enable && agent.config.ProgramArguments == unsetTokens ++ proxy ++ [ "--listen" "127.0.0.1:8787" ];
    "darwin: started at load, again after a failure" =
      agent.config.RunAtLoad && agent.config.KeepAlive == { SuccessfulExit = false; };
    "darwin: logs to the state dir" =
      agent.config.StandardOutPath == log && agent.config.StandardErrorPath == log;
    "darwin: the hub reads its token from gh's own config, and no token is set" =
      agent.config.EnvironmentVariables.GH_CONFIG_DIR == "${home}/.config/gh"
      && !(agent.config.EnvironmentVariables ? GH_TOKEN) && !(agent.config.EnvironmentVariables ? GITHUB_TOKEN);
    "darwin: a token launchd holds (launchctl setenv) never reaches the hub: it starts through env -u" =
      lib.take 5 agent.config.ProgramArguments == unsetTokens;
    "darwin: no systemd unit" = mac.systemd.user.services == { };
    "darwin without ghConfigDir: the state dir is made 0700, no gh config is written" =
      lib.hasInfix "mkdir -p -m 700 ${lib.escapeShellArg "${home}/.local/state/cake-hub"}" mac.home.activation.cake-hub.data
      && !(lib.hasInfix "gh-config" mac.home.activation.cake-hub.data);
    "linux: a systemd user service runs the hub, restarted on failure" =
      unit.Service.ExecStart == lib.concatMapStringsSep " " (w: ''"${w}"'') proxy && unit.Service.Restart == "on-failure";
    "linux: ExecStart, Environment and the log path are quoted the way systemd reads them, not the shell" =
      odd.ExecStart == ''"${cake.outPath}/bin/cake" "hub" "proxy" "--socket" "/s/50%%h $$x/github.sock"''
      && odd.Environment == [ ''"GH_CONFIG_DIR=/c/50%%h \"q\" \\b/gh"'' ]
      && odd.StandardOutput == "append:/s/50%%h $x/hub.log";
    "linux: logs to the state dir" =
      unit.Service.StandardOutput == "append:${log}" && unit.Service.StandardError == "append:${log}";
    "linux: the hub reads its token from gh's own config, and no token is set" =
      unit.Service.Environment == [ ''"GH_CONFIG_DIR=${home}/.config/gh"'' ];
    "linux: a token in the user manager's environment never reaches the hub" =
      unit.Service.UnsetEnvironment == [ "GH_TOKEN" "GITHUB_TOKEN" ];
    "linux: no launchd agent" = linux.launchd.agents == { };
    "linux with ghConfigDir: cake writes the hub's gh config for the same socket at activation, quietly, after the generation is linked and before the service is reloaded" =
      lib.hasInfix
        ("run --quiet " + lib.escapeShellArgs [ "${cake.outPath}/bin/cake" "hub" "gh-config" "--dir" "${home}/.local/state/cake-hub/gh" "--socket" socket "--apply" ])
        linux.home.activation.cake-hub.data
      && linux.home.activation.cake-hub.after == [ "writeBoundary" "linkGeneration" ]
      && lib.elem "reloadSystemd" linux.home.activation.cake-hub.before;
    # the activation script runs under `set -e`: only a command tested by `if !` may fail without ending the switch
    "linux with ghConfigDir: a refusal by gh-config is a warning, never a failed switch" =
      lib.hasInfix
        ("if ! run --quiet " + lib.escapeShellArgs [ "${cake.outPath}/bin/cake" "hub" "gh-config" "--dir" "${home}/.local/state/cake-hub/gh" "--socket" socket "--apply" ]
          + "; then\n  warnEcho ")
        linux.home.activation.cake-hub.data
      && lib.length (lib.filter (l: lib.hasInfix "gh-config" l) (lib.splitString "\n" linux.home.activation.cake-hub.data)) == 1;
    "ghConfigDir at gh's own config fails an assertion" =
      lib.any (a: !a.assertion) clash.assertions && lib.all (a: a.assertion) linux.assertions;
    "ghConfigDir at gh's own config written another way (a trailing slash, a doubled slash, a `.` part) fails it too, and a neighbour does not" =
      lib.all (c: lib.any (a: !a.assertion) c.assertions) clashes && lib.all (a: a.assertion) near.assertions;
    "disabled: nothing is defined" =
      off.launchd.agents == { } && off.home.activation == { } && offLinux.systemd.user.services == { };
  };
  failed = lib.attrNames (lib.filterAttrs (_: ok: !ok) expect);
in
if failed != [ ] then
  throw "hm-module-eval: ${lib.concatStringsSep "; " failed}"
else
  pkgs.runCommand "hm-module-eval" { } "touch $out"
