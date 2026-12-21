# The custco session, and what it needs from the rest of the system, for a NixOS config to
# import: `imports = [ custco.nixosModules.default ];` and `programs.custco.enable = true;`.
self:
{
  config,
  lib,
  pkgs,
  ...
}:
let
  cfg = config.programs.custco;

  # A replacement package, such as the VM's session script, needn't even ship a
  # custco binary. Only grant the capability to a build that knows to drop it.
  canWrap = config.security.enableWrappers && (cfg.package.custcoDropsCapabilities or false);
  wrapper = config.security.wrappers.custco-session;

  # What the wrapper starts. glibc takes TZDIR out of the environment of a program that starts
  # with a file capability, as the wrapper does, so custco and its programs would go without
  # it. Flatpak needs it to tell the time zone from /etc/localtime, and runs its apps in UTC
  # otherwise. This puts back what NixOS sets for every login, then starts custco. The
  # capability comes through it as an ambient one, for custco to use and drop.
  sessionProgram =
    pkgs.runCommand "custco-session-program" { nativeBuildInputs = [ pkgs.makeBinaryWrapper ]; }
      ''
        makeBinaryWrapper ${cfg.package}/bin/custco "$out/bin/custco" \
          --inherit-argv0 \
          --set-default TZDIR ${lib.escapeShellArg config.environment.sessionVariables.TZDIR}
      '';

  session = pkgs.runCommand "custco-session" { passthru.providedSessions = [ "custco" ]; } ''
    mkdir -p "$out/share/wayland-sessions"
    substitute ${cfg.package}/share/wayland-sessions/custco.desktop \
      "$out/share/wayland-sessions/custco.desktop" \
      --replace-fail 'Exec=custco --session' 'Exec=${config.security.wrapperDir}/${wrapper.program} --session'
  '';

  # What xdg-desktop-portal-wlr runs for the user to pick what to share.
  sharePicker = pkgs.writeShellApplication {
    name = "custco-share-picker";
    runtimeInputs = [
      pkgs.coreutils
      pkgs.fuzzel
      pkgs.gnused
    ];
    text = builtins.readFile ./share-picker.sh;
  };
in
{
  options.programs.custco = {
    enable = lib.mkEnableOption "custco, as a session to pick in the display manager";

    package = lib.mkOption {
      type = lib.types.package;
      default = self.packages.${pkgs.stdenv.hostPlatform.system}.custco;
      defaultText = lib.literalExpression "custco.packages.\${system}.custco";
      description = ''
        The custco to run. Besides the program, it provides the session file, the portal
        config, `share/xdg-desktop-portal/custco-portals.conf`, and the systemd user unit
        `lib/systemd/user/custco-session.target`.
      '';
    };
  };

  config = lib.mkIf cfg.enable {
    environment.systemPackages = [ cfg.package ];
    services.displayManager.sessionPackages = [
      (if canWrap && wrapper.enable then session else cfg.package)
    ];
    # Use a separate name so the ordinary custco command stays unprivileged.
    security.wrappers.custco-session = lib.mkIf canWrap {
      source = "${sessionProgram}/bin/custco";
      owner = "root";
      group = "root";
      capabilities = "cap_sys_nice+ep";
    };
    # custco-session.target, which custco starts and stops to bring graphical-session.target
    # up and down with each session.
    systemd.packages = [ cfg.package ];

    # Screen sharing from browsers and apps: xdg-desktop-portal hands ScreenCast and Screenshot
    # to xdg-desktop-portal-wlr (see custco-portals.conf), which captures through custco and
    # streams over PipeWire. When an app asks to share, the screen or window to share is picked
    # in fuzzel.
    xdg.portal = {
      enable = true;
      extraPortals = [ pkgs.xdg-desktop-portal-gtk ];
      configPackages = [ cfg.package ];
      wlr = {
        enable = true;
        settings.screencast = {
          chooser_type = "dmenu";
          chooser_cmd = lib.getExe sharePicker;
        };
      };
    };
    # Its Screenshot portal runs grim, and slurp to pick a region.
    systemd.user.services.xdg-desktop-portal-wlr.path = [
      pkgs.grim
      pkgs.slurp
    ];
    services.pipewire.enable = lib.mkDefault true;
  };
}
