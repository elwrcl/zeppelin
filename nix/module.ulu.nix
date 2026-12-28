# `programs.zeppelin.enable = true;`: login screen session, portals and x11 programs.
{ self, ... }:
let
  inherit (self.packages.x86_64-linux) portal-wlr;
  zeppelin = self.packages.x86_64-linux.default;
in
{
  flake.nixosModules.default =
    {
      config,
      lib,
      pkgs,
      ...
    }:
    let
      cfg = config.programs.zeppelin;
    in
    {
      options.programs.zeppelin = {
        enable = lib.mkEnableOption "Zeppelin, a scrollable-tiling Wayland compositor";
        package = lib.mkOption {
          type = lib.types.package;
          default = zeppelin;
          defaultText = lib.literalMD "bu flake'in paketi";
          description = "Zeppelin paketi.";
        };
      };

      config = lib.mkIf cfg.enable {
        environment.systemPackages = [
          cfg.package
          pkgs.xwayland-satellite
        ];
        services.displayManager.sessionPackages = [ cfg.package ];
        systemd.packages = [ cfg.package ];
        systemd.user.services.zeppelin = {
          restartIfChanged = false; # yeniden baslatmak acik pencereleri kapatirdi
          enableDefaultPath = false; # PATH comes from the session, otherwise programs are not found
        };
        # realtime priority permission (lowest one only). rtkit would give it with a 200 ms kill limit, see src/rt.rs.
        # the soft limit is 0: a program that wants it must raise it itself.
        systemd.services."user@" = {
          overrideStrategy = "asDropin";
          serviceConfig.LimitRTPRIO = "0:1";
        };
        hardware.graphics.enable = lib.mkDefault true;
        security.polkit.enable = lib.mkDefault true; # terminal degistirme izni
        security.rtkit.enable = lib.mkDefault true; # priority, when there is no audio or permission
        xdg.portal = {
          enable = lib.mkDefault true;
          extraPortals = [
            portal-wlr
            pkgs.xdg-desktop-portal-gtk
          ];
          # only valid when XDG_CURRENT_DESKTOP=zeppelin.
          config.zeppelin = {
            default = [ "gtk" ];
            "org.freedesktop.impl.portal.ScreenCast" = "wlr";
            "org.freedesktop.impl.portal.Screenshot" = "wlr";
            "org.freedesktop.impl.portal.Secret" = "gnome-keyring";
          };
        };
        environment.etc."xdg/xdg-desktop-portal-wlr/zeppelin".source =
          ../data/portal/xdg-desktop-portal-wlr/config;
      };
    };
}
