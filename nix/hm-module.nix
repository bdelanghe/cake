# `cake hub proxy` as a per-user service, for home-manager: a launchd agent on darwin, a systemd user service on
# Linux. The flake exports it as homeManagerModules.cake-hub.
#
# No secret passes through here: the hub reads its token itself when it starts (GH_TOKEN, else `gh auth token`), as
# it does when run by hand. The service sets GH_CONFIG_DIR to gh's own config (where the token is), so the hub never
# reads the token from the hub's gh config, which holds none.
#
# Turning this on changes no caller. `ghConfigDir` only writes a gh config that points at the socket; a caller uses
# it once its own environment sets GH_CONFIG_DIR to that directory, and switching fleet services and sessions over is
# the owner's setting, kept in his home config (docs/reference.md, "Switching callers on").
{ self }:
{ config, lib, pkgs, ... }:
let
  cfg = config.services.cake-hub;
  isDarwin = pkgs.stdenv.hostPlatform.isDarwin;
  cake = "${cfg.package}/bin/cake";
  socket = "${cfg.stateDir}/github.sock";
  log = "${cfg.stateDir}/hub.log";
  args = [ cake "hub" "proxy" "--socket" socket ] ++ cfg.extraArgs;
  # Never a token from the service manager's own environment: the hub reads GH_TOKEN first, and `gh auth token` reads
  # GH_TOKEN and GITHUB_TOKEN before gh's config, so a placeholder meant for callers would become the hub's token. A
  # systemd user service inherits the user manager's environment (environment.d, `systemctl --user
  # import-environment`), and a launchd agent what `launchctl setenv` set; the unit unsets both, the agent starts
  # through env -u.
  tokenVars = [ "GH_TOKEN" "GITHUB_TOKEN" ];
  # systemd's own quoting, not the shell's (lib.escapeShellArgs is not it): a word in double quotes with `\` and `"`
  # escaped C-style, and `%` doubled, since systemd expands specifiers in ExecStart=, Environment= and output paths.
  # On a command line `$` is doubled too (systemd expands $VAR there, even in quotes); Environment= takes it as is.
  sdPercent = lib.replaceStrings [ "%" ] [ "%%" ];
  sdQuote = s: ''"${lib.replaceStrings [ "\\" "\"" "%" "\n" ] [ "\\\\" "\\\"" "%%" "\\n" ] s}"'';
  sdExec = words: lib.concatMapStringsSep " " (w: sdQuote (lib.replaceStrings [ "$" ] [ "$$" ] w)) words;
  unsetTokens = [ "/usr/bin/env" ] ++ lib.concatMap (v: [ "-u" v ]) tokenVars;
  # the token's gh config: gh's own default, never the hub's
  tokenConfigDir = "${config.xdg.configHome}/gh";
  # a path as written, made comparable: no trailing, doubled or `.` parts ("/h/.config//gh/." is "/h/.config/gh").
  # It resolves no `..` and no link: `cake hub gh-config` refusing a directory with hosts.yml is the real guard.
  normalDir = p:
    (if lib.hasPrefix "/" p then "/" else "")
    + lib.concatStringsSep "/" (lib.filter (s: s != "" && s != ".") (lib.splitString "/" p));
  env = {
    GH_CONFIG_DIR = tokenConfigDir;
  } // lib.optionalAttrs (cfg.ghPackage != null) {
    PATH = lib.makeBinPath [ cfg.ghPackage ];
  };
  # After the generation is linked and before the agent or the service starts: the state dir, 0700 as the hub requires
  # (an existing one is left as it is: the hub refuses one open to others and says so), then the hub's gh config,
  # written by cake itself. The activation script runs under `set -e`, so a refusal by `cake hub gh-config` (a
  # directory open to others, a hosts.yml, a config.yml that holds a token) is caught and warned about: it never stops
  # the switch. Its output shows only on failure (`run --quiet` drops stdout, not the reason on stderr).
  # A plain DAG entry (what lib.hm.dag.entryBetween returns), so the module needs nothing from home-manager's lib.
  activation = {
    after = [ "writeBoundary" "linkGeneration" ];
    before = [ "setupLaunchAgents" "reloadSystemd" ];
    data = ''
      run mkdir -p -m 700 ${lib.escapeShellArg cfg.stateDir}
    '' + lib.optionalString (cfg.ghConfigDir != null) ''
      if ! run --quiet ${lib.escapeShellArgs [ cake "hub" "gh-config" "--dir" cfg.ghConfigDir "--socket" socket "--apply" ]}; then
        warnEcho ${lib.escapeShellArg "cake-hub: the hub's gh config in ${cfg.ghConfigDir} was not written (why is above); the switch goes on"}
      fi
    '';
  };
in
{
  options.services.cake-hub = {
    enable = lib.mkEnableOption "cake hub proxy, the GitHub network proxy, as a per-user service";

    package = lib.mkOption {
      type = lib.types.package;
      default = self.packages.${pkgs.stdenv.hostPlatform.system}.default;
      defaultText = lib.literalExpression "cake.packages.\${system}.default";
      description = "The cake to run (`cake hub proxy`).";
    };

    extraArgs = lib.mkOption {
      type = lib.types.listOf lib.types.str;
      default = [ ];
      example = [ "--listen" "127.0.0.1:8787" ];
      description = "More arguments for `cake hub proxy`, after `--socket`.";
    };

    stateDir = lib.mkOption {
      type = lib.types.str;
      default = "${config.xdg.stateHome}/cake-hub";
      defaultText = lib.literalExpression ''"''${config.xdg.stateHome}/cake-hub"'';
      description = ''
        The hub's directory: its socket (github.sock, the default `cake hub proxy` binds), its key, its spend log, and
        the service's own output (hub.log).
      '';
    };

    ghConfigDir = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = null;
      example = "/home/me/.local/state/cake-hub/gh";
      description = ''
        When set, a gh config directory whose config.yml sends gh's calls to the hub's socket, written at each
        activation by `cake hub gh-config --dir <this> --apply` (a real file gh can update, unlike a store link). It
        holds no token. Nothing is pointed at it: a caller uses it once its own GH_CONFIG_DIR names it.
        It must not be gh's own config (''${xdg.configHome}/gh): an assertion compares the two paths as written
        (trailing slashes and `.` parts aside), and `cake hub gh-config` refuses any directory holding gh's sign-ins
        (hosts.yml), which also covers a link or `..` path to it.
      '';
    };

    ghPackage = lib.mkOption {
      type = lib.types.nullOr lib.types.package;
      default = pkgs.gh;
      defaultText = lib.literalExpression "pkgs.gh";
      description = "The gh on the service's PATH, for `gh auth token` when the hub starts; null leaves PATH alone.";
    };
  };

  config = lib.mkIf cfg.enable (lib.mkMerge [
    {
      assertions = [
        {
          assertion = cfg.ghConfigDir == null || normalDir cfg.ghConfigDir != normalDir tokenConfigDir;
          message = "services.cake-hub.ghConfigDir is gh's own config (${tokenConfigDir}), where the hub reads its token; give the hub's gh config a directory of its own";
        }
      ];
      home.activation.cake-hub = activation;
    }

    (lib.mkIf isDarwin {
      launchd.agents.cake-hub = {
        enable = true;
        config = {
          ProgramArguments = unsetTokens ++ args;
          RunAtLoad = true;
          # started again when it exits with a failure (a crash, a socket another hub holds); a clean exit stays down
          KeepAlive = { SuccessfulExit = false; };
          ThrottleInterval = 10;
          ProcessType = "Background";
          EnvironmentVariables = env // { HOME = config.home.homeDirectory; };
          StandardOutPath = log;
          StandardErrorPath = log;
        };
      };
    })

    (lib.mkIf (!isDarwin) {
      systemd.user.services.cake-hub = {
        Unit.Description = "cake hub proxy: the GitHub network proxy";
        Service = {
          ExecStart = sdExec args;
          Restart = "on-failure";
          RestartSec = 5;
          Environment = lib.mapAttrsToList (k: v: sdQuote "${k}=${v}") env;
          UnsetEnvironment = tokenVars;
          # the rest of the line is the path, spaces and all; only specifiers apply
          StandardOutput = "append:${sdPercent log}";
          StandardError = "append:${sdPercent log}";
        };
        Install.WantedBy = [ "default.target" ];
      };
    })
  ]);
}
