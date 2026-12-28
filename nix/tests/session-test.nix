# real login through Ly: the session opens, and on exit or crash it returns to Ly.
{
  pkgs,
  default,
  zeppelin,
}:
let
  screens = import ./screens.nix { inherit pkgs; };
in
pkgs.testers.runNixOSTest {
  name = "zeppelin-session";
  skipTypeCheck = true;
  nodes.machine =
    { lib, pkgs, ... }:
    {
      imports = [ default ];
      virtualisation = {
        cores = 2;
        memorySize = 2048;
      };
      boot.kernelPackages = pkgs.linuxPackages_latest;
      programs.zeppelin.enable = true;
      services.displayManager = {
        defaultSession = "zeppelin";
        ly = {
          enable = true;
          x11Support = false;
          settings = {
            load = false;
            save = false;
          };
        };
      };
      environment.systemPackages = [
        pkgs.foot
        pkgs.python3
        pkgs.swaylock
      ];
      security.pam.services.swaylock = { };
      users.users.alice = {
        isNormalUser = true;
        uid = 1000;
        password = "foobar";
      };
      systemd.services.screens = {
        wantedBy = [ "multi-user.target" ];
        before = [ "display-manager.service" ];
        path = [ pkgs.kmod ];
        serviceConfig = {
          Type = "oneshot";
          RemainAfterExit = true;
          ExecStart = screens;
        };
      };
      # the card and renderer are only given in the test.
      systemd.user.services.zeppelin.serviceConfig.ExecStart = [
        ""
        "${zeppelin}/bin/zeppelin --session --gpu llvmpipe --card /run/zp-card"
      ];
      environment.etc."zeppelin.kdl".text = ''
        spawn-sh-at-startup "sleep 4242"
        spawn-sh-at-startup "env > /tmp/env; foot sleep 1000"
        binds { Mod+L { spawn "swaylock" "-c" "336699"; }; }
      '';
      systemd.tmpfiles.rules = [
        "d /home/alice/.config 0755 alice users"
        "d /home/alice/.config/zeppelin 0755 alice users"
        "L /home/alice/.config/zeppelin/config.kdl - - - - /etc/zeppelin.kdl"
      ];
    };
  testScript = builtins.readFile ./session-test.py;
}
