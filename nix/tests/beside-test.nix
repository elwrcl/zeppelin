# separate session on tty8 while tty1 is in use, on a machine where every terminal is kmscon; also boot errors and long runs.
{ pkgs, zeppelin }:
let
  screens = import ./screens.nix { inherit pkgs; };
  config = pkgs.writeText "config.kdl" ''
    layout { gaps 0; struts { left 0; right 0; top 0; bottom 0; }; default-column-width { proportion 1.0; }; }
    xwayland-satellite { off; }
    spawn-at-startup "foot" "-o" "colors-dark.background=336699" "sleep" "9999"
  '';
in
pkgs.testers.runNixOSTest {
  name = "zeppelin-beside";
  skipTypeCheck = true;
  skipLint = true;
  nodes.machine =
    { pkgs, ... }:
    {
      virtualisation = {
        cores = 2;
        memorySize = 2048;
      };
      boot.kernelPackages = pkgs.linuxPackages_latest;
      hardware.graphics.enable = true;
      security.polkit.enable = true;
      services.kmscon.enable = true;
      fonts.packages = [ pkgs.dejavu_fonts ];
      environment.systemPackages = [
        zeppelin
        pkgs.foot
        pkgs.kbd
      ];
      environment.etc."zeppelin.kdl".source = config;
      users.users.alice = {
        isNormalUser = true;
        uid = 1000;
      };
      systemd.services.screens = {
        wantedBy = [ "multi-user.target" ];
        path = [ pkgs.kmod ];
        serviceConfig = {
          Type = "oneshot";
          RemainAfterExit = true;
          ExecStart = screens;
        };
      };
    };
  testScript = builtins.readFile ./beside-test.py;
}
