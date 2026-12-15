{
  description = "custco: a custom Wayland compositor/shell";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";

  outputs =
    { self, nixpkgs, ... }:
    let
      systems = [
        "x86_64-linux"
        "aarch64-linux"
      ];
      forAllSystems = f: nixpkgs.lib.genAttrs systems (system: f nixpkgs.legacyPackages.${system});

      # Loaded with dlopen at runtime, so they aren't linked in the usual way.
      runtimeLibsFor =
        pkgs: with pkgs; [
          libglvnd
          libxkbcommon
          wayland
        ];

      # Fonts built into the binary: JetBrains Mono for title bars, and Iosevka, which is
      # narrower, for the layout bar. Iosevka is cut down to the scripts JetBrains Mono
      # covers, since the whole font is over 11 MB.
      fontsFor =
        pkgs:
        pkgs.runCommand "custco-fonts" { nativeBuildInputs = [ pkgs.python3Packages.fonttools ]; } ''
          mkdir $out
          cp ${pkgs.jetbrains-mono}/share/fonts/opentype/JetBrainsMono-{ExtraBold,SemiBold}.otf $out/
          pyftsubset ${pkgs.iosevka}/share/fonts/truetype/Iosevka-ExtraBold.ttf \
            --unicodes=U+0020-052F,U+2000-206F,U+20A0-20BF,U+2190-21FF,U+2200-22FF \
            --layout-features= \
            --name-IDs='*' \
            --output-file=$out/Iosevka-ExtraBold.ttf
        '';

      # Linked against at build time.
      nativeLibsFor =
        pkgs: with pkgs; [
          libdrm
          libgbm
          libinput
          pixman
          seatd
          udev
        ];
    in
    {
      # Sets up the custco session and the portals screen sharing needs.
      nixosModules.default = import ./nix/module.nix self;

      packages = forAllSystems (
        pkgs:
        let
          runtimeLibs = runtimeLibsFor pkgs;
        in
        rec {
          custco = pkgs.rustPlatform.buildRustPackage {
            pname = "custco";
            version = "0.1.0";

            src = pkgs.lib.fileset.toSource {
              root = ./.;
              fileset = pkgs.lib.fileset.unions [
                ./Cargo.lock
                ./Cargo.toml
                ./custco-portals.conf
                ./custco-session.target
                ./custco.desktop
                ./protocols
                ./src
              ];
            };
            cargoLock.lockFile = ./Cargo.lock;

            nativeBuildInputs = with pkgs; [
              makeBinaryWrapper
              pkg-config
            ];
            buildInputs = runtimeLibs ++ nativeLibsFor pkgs;

            CUSTCO_FONTS = fontsFor pkgs;

            postInstall = ''
              install -Dm644 custco.desktop -t $out/share/wayland-sessions
              install -Dm644 custco-portals.conf -t $out/share/xdg-desktop-portal
              install -Dm644 custco-session.target -t $out/lib/systemd/user
            '';

            # An rpath rather than LD_LIBRARY_PATH, which clients would inherit. The display
            # manager's PATH doesn't have to know about the programs custco starts.
            postFixup = ''
              patchelf --add-rpath ${pkgs.lib.makeLibraryPath runtimeLibs} $out/bin/custco
              wrapProgram $out/bin/custco \
                --suffix PATH : ${
                  pkgs.lib.makeBinPath [
                    pkgs.dbus
                    pkgs.fuzzel
                    pkgs.ghostty
                    pkgs.kitty
                    pkgs.wireplumber
                  ]
                }
            '';

            passthru.providedSessions = [ "custco" ];
            # Only wrap builds that drop the session wrapper's capabilities at startup.
            passthru.custcoDropsCapabilities = true;

            meta.mainProgram = "custco";
          };
          default = custco;

          # Run with custco-vm from the dev shell, which builds custco for it first.
          vm =
            (nixpkgs.lib.nixosSystem {
              inherit (pkgs.stdenv.hostPlatform) system;
              modules = [
                self.nixosModules.default
                ./nix/vm.nix
              ];
              specialArgs = { inherit runtimeLibs; };
            }).config.system.build.vm;
        }
      );

      devShells = forAllSystems (
        pkgs:
        let
          runtimeLibs = runtimeLibsFor pkgs;
          custco-vm = pkgs.writeShellApplication {
            name = "custco-vm";
            runtimeInputs = [ pkgs.socat ];
            text = builtins.readFile ./nix/custco-vm.sh;
          };
        in
        {
          default = pkgs.mkShell {
            packages = with pkgs; [
              # Rust toolchain
              cargo
              clippy
              rust-analyzer
              rustc
              rustfmt

              # Build tooling
              pkg-config

              # Test clients for the nested session
              foot
              fuzzel
              ghostty
              kitty
              mpv
              quickshell
              wayland-utils

              # Screen capture clients
              ffmpeg
              wf-recorder

              # Runs custco as a root compositor, in a VM
              custco-vm

              # Headless host for driving the nested session from scripts
              grim
              sway
              wlrctl
              wtype
            ];

            buildInputs = runtimeLibs ++ nativeLibsFor pkgs;

            CUSTCO_FONTS = fontsFor pkgs;
            LD_LIBRARY_PATH = pkgs.lib.makeLibraryPath runtimeLibs;
            RUST_SRC_PATH = "${pkgs.rustPlatform.rustLibSrc}";
          };
        }
      );
    };
}
