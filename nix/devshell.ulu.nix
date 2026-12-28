{ ... }:
{
  perSystem =
    {
      pkgs,
      lib,
      self',
      ...
    }:
    {
      devShells.default = pkgs.mkShell {
        packages = with pkgs; [
          rustc
          cargo
          clippy
          rustfmt
          cargo-nextest
          pkg-config
          glslang
          wayland
          libxkbcommon
          libinput
          seatd
          udev
          self'.packages.simple-shm
          # x11 tests (tests/apps.rs)
          xwayland-satellite
          xterm
          xrandr
          xeyes
          mesa-demos
          xclip
          # fake tray icon (tests/data/tray.py)
          (python3.withPackages (p: [ p.dbus-next ]))
          # screen sharing test (tests/data/cast.py)
          gst_all_1.gstreamer
        ];
        LD_LIBRARY_PATH = lib.makeLibraryPath [
          pkgs.vulkan-loader
          pkgs.wayland
          pkgs.libxkbcommon
        ];
        # portals; tests/apps.rs starts them.
        ZP_PORTAL = "${pkgs.xdg-desktop-portal}/libexec/xdg-desktop-portal";
        ZP_PORTAL_WLR = "${self'.packages.portal-wlr}";
        ZP_GST_PLUGINS = lib.makeSearchPath "lib/gstreamer-1.0" [
          pkgs.gst_all_1.gstreamer.out
          pkgs.gst_all_1.gst-plugins-base
          pkgs.pipewire
        ];
        VK_LAYER_PATH = "${pkgs.vulkan-validation-layers}/share/vulkan/explicit_layer.d";
      };
    };
}
