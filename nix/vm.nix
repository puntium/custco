# A VM that runs custco as the root compositor of a GDM session, for trying it out from inside
# another session. The custco it runs is the host's own debug build, out of the shared checkout.
{
  pkgs,
  lib,
  modulesPath,
  runtimeLibs,
  ...
}:
let
  # Read-only, so nothing in the VM can touch the source.
  checkout = "/mnt/custco";
  # Where the VM can write, for the session log.
  state = "/mnt/custco-vm";

  # Restarts custco whenever it quits, so that Ctrl+Alt+Backspace picks up a fresh build. Gives up
  # if it keeps exiting straight away, rather than spinning. Quickshell runs alongside each custco,
  # with the sample config from the checkout.
  session = pkgs.writeShellScript "custco-vm-session" ''
    bin=${checkout}/target/debug/custco
    log=${state}/session.log
    quickshell_config=${checkout}/nix/quickshell/shell.qml
    quickshell_log=${state}/quickshell.log
    export LD_LIBRARY_PATH=${lib.makeLibraryPath runtimeLibs}
    export RUST_LOG=''${RUST_LOG:-info}

    sockets() {
      for socket in "$XDG_RUNTIME_DIR"/wayland-*; do
        if [ -S "$socket" ]; then
          basename "$socket"
        fi
      done | sort
    }

    # Waits for the socket that custco makes, which is the one that wasn't there before it started.
    run_quickshell() {
      before=$1
      for _ in $(seq 100); do
        socket=$(sockets | comm -13 <(echo "$before") - | head -1)
        if [ -n "$socket" ]; then
          echo "--- quickshell starting at $(date +%T) on $socket" >>"$quickshell_log"
          WAYLAND_DISPLAY=$socket QT_QPA_PLATFORM=wayland \
            exec ${pkgs.quickshell}/bin/quickshell -p "$quickshell_config" >>"$quickshell_log" 2>&1
        fi
        sleep 0.1
      done
      echo "--- custco never made a socket, so quickshell didn't start" >>"$quickshell_log"
    }

    quick_exits=0
    while [ "$quick_exits" -lt 3 ]; do
      if [ ! -x "$bin" ]; then
        echo "custco-vm: $bin is missing, so there's nothing to run" >>"$log"
        exit 1
      fi
      echo "--- custco starting at $(date +%T)" >>"$log"
      started=$(date +%s)
      before=$(sockets)
      "$bin" --session >>"$log" 2>&1 &
      custco=$!
      run_quickshell "$before" &
      quickshell=$!
      wait "$custco"
      kill "$quickshell" 2>/dev/null
      wait "$quickshell" 2>/dev/null
      if [ $(($(date +%s) - started)) -lt 5 ]; then
        quick_exits=$((quick_exits + 1))
      else
        quick_exits=0
      fi
    done
    echo "--- custco keeps exiting right away, so the session is ending" >>"$log"
  '';

  # Stands in for the custco package in the NixOS module: the session runs the checkout's build,
  # and the portal config and session target come from the checkout too.
  sessionPackage =
    pkgs.runCommand "custco-vm-session"
      {
        desktop = ''
          [Desktop Entry]
          Name=custco (dev build)
          Exec=${session}
          Type=Application
          DesktopNames=custco
        '';
        passAsFile = [ "desktop" ];
      }
      ''
        install -Dm644 "$desktopPath" $out/share/wayland-sessions/custco.desktop
        install -Dm644 ${../custco-portals.conf} $out/share/xdg-desktop-portal/custco-portals.conf
        install -Dm644 ${../custco-session.target} $out/lib/systemd/user/custco-session.target
      ''
    // {
      providedSessions = [ "custco" ];
    };
in
{
  imports = [ (modulesPath + "/virtualisation/qemu-vm.nix") ];

  system.stateVersion = "25.11";
  networking.hostName = "custco-vm";

  virtualisation = {
    memorySize = 4096;
    cores = 4;
    diskSize = 4096;
    graphics = true;
    # virtio-gpu with virgl, so that the guest gets a real DRM device and GPU rendering.
    qemu.options = [
      "-vga none"
      "-device virtio-vga-gl,xres=1280,yres=800"
      # The pointer otherwise goes through vmmouse, which QEMU turns on by default and which
      # trickles positions through the PS/2 port, so the pointer lags. A virtio tablet hands
      # over each host motion as it happens.
      "-machine vmport=off"
      "-device virtio-tablet-pci"
    ];
    sharedDirectories = {
      custco = {
        source = ''"$CUSTCO_DIR"'';
        target = checkout;
      };
      custco-vm = {
        source = ''"$CUSTCO_DIR"/target/vm'';
        target = state;
        writable = true;
        # Otherwise the guest holds on to log writes, and the host sees them up to half a minute late.
        cache = "never";
      };
    };
  };

  hardware.graphics.enable = true;
  # logind asks polkit before switching VTs.
  security.polkit.enable = true;

  programs.custco = {
    enable = true;
    package = sessionPackage;
  };

  services.displayManager = {
    gdm.enable = true;
    defaultSession = "custco";
    autoLogin = {
      enable = true;
      user = "tester";
    };
  };

  users.users.tester = {
    isNormalUser = true;
    password = "tester";
    extraGroups = [ "wheel" ];
  };
  security.sudo.wheelNeedsPassword = false;

  environment.systemPackages = with pkgs; [
    adwaita-icon-theme
    # For trying screen sharing through the portal.
    firefox
    foot
    fuzzel
    ghostty
    kbd
    kitty
    quickshell
    wayland-utils
  ];
}
