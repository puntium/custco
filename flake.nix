{
  description = "custco: a custom Wayland compositor/shell";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";

  outputs =
    { nixpkgs, ... }:
    let
      systems = [
        "x86_64-linux"
        "aarch64-linux"
      ];
      forAllSystems = f: nixpkgs.lib.genAttrs systems (system: f nixpkgs.legacyPackages.${system});
    in
    {
      devShells = forAllSystems (
        pkgs:
        let
          # Loaded with dlopen at runtime, so they must be on LD_LIBRARY_PATH.
          runtimeLibs = with pkgs; [
            libglvnd
            libxkbcommon
            wayland
          ];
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
              ghostty
              quickshell
              wayland-utils

              # Headless host for driving the nested session from scripts
              grim
              sway
              wtype
            ];

            buildInputs =
              runtimeLibs
              ++ (with pkgs; [
                libdrm
                libgbm
                libinput
                pixman
                seatd
                udev
              ]);

            LD_LIBRARY_PATH = pkgs.lib.makeLibraryPath runtimeLibs;
            RUST_SRC_PATH = "${pkgs.rustPlatform.rustLibSrc}";
          };
        }
      );
    };
}
