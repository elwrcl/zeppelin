{ ... }:
{
  perSystem =
    { pkgs, lib, ... }:
    let
      # weston's shm example, standalone: to try it as an independent c client.
      simple-shm =
        pkgs.runCommandCC "weston-simple-shm"
          {
            nativeBuildInputs = [
              pkgs.pkg-config
              pkgs.wayland-scanner
            ];
            buildInputs = [ pkgs.wayland ];
          }
          ''
            xml=${pkgs.wayland-protocols}/share/wayland-protocols/stable/xdg-shell/xdg-shell.xml
            wayland-scanner client-header $xml xdg-shell-client-protocol.h
            wayland-scanner private-code $xml xdg-shell-protocol.c
            printf '#define _GNU_SOURCE\n#define HAVE_MKOSTEMP 1\n#define HAVE_MEMFD_CREATE 1\n#define HAVE_POSIX_FALLOCATE 1\n#define HAVE_STRCHRNUL 1\n' > config.h
            mkdir -p $out/bin
            src=${pkgs.weston.src}
            cc -O2 -I. -I$src -I$src/include -I$src/shared \
              $src/clients/simple-shm.c $src/shared/os-compatibility.c xdg-shell-protocol.c \
              $(pkg-config --cflags --libs wayland-client) -o $out/bin/weston-simple-shm
          '';
      # so it doesn't crash when sharing stops, see the start of the patch.
      portal-wlr = pkgs.xdg-desktop-portal-wlr.overrideAttrs (old: {
        patches = (old.patches or [ ]) ++ [
          ../data/portal/xdpw-process-retry.patch
          ../data/portal/xdpw-buffers.patch
        ];
        # otherwise it looks in its own store dir instead of /etc and can't find our picker.
        mesonFlags = (old.mesonFlags or [ ]) ++ [ "-Dsysconfdir=/etc" ];
      });
    in
    {
      packages = {
        inherit simple-shm portal-wlr;
        default = pkgs.rustPlatform.buildRustPackage {
          pname = "zeppelin";
          version = "0.1.0";
          src = lib.fileset.toSource {
            root = ../.;
            fileset = lib.fileset.unions [
              ../.cargo
              ../Cargo.toml
              ../Cargo.lock
              ../build.rs
              ../protocols
              ../shaders
              ../assets
              ../src
              ../data/session
            ];
          };
          cargoLock.lockFile = ../Cargo.lock;
          nativeBuildInputs = [
            pkgs.pkg-config
            pkgs.glslang
          ];
          buildInputs = [
            pkgs.wayland
            pkgs.libxkbcommon
            pkgs.libinput
            pkgs.seatd
            pkgs.udev
          ];
          doCheck = false; # tests need a GPU, the sandbox has none
          postInstall = ''
            install -Dm755 data/session/zeppelin-session -t $out/bin
            install -Dm644 data/session/zeppelin.desktop -t $out/share/wayland-sessions
            install -Dm644 data/session/zeppelin.service data/session/zeppelin-shutdown.target \
              -t $out/lib/systemd/user
            substituteInPlace $out/lib/systemd/user/zeppelin.service $out/bin/zeppelin-session \
              --subst-var out
            mkdir -p $out/libexec/zeppelin
            printf '#!/bin/sh\nexec %s/bin/zeppelin ddcutil "$@"\n' $out > $out/libexec/zeppelin/ddcutil
            chmod +x $out/libexec/zeppelin/ddcutil
          '';
          passthru.providedSessions = [ "zeppelin" ];
          # libvulkan is opened with dlopen while running.
          postFixup = "patchelf --add-rpath ${lib.makeLibraryPath [ pkgs.vulkan-loader ]} $out/bin/zeppelin";
        };
      };
    };
}
