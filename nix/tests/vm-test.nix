# the virtual machine that runs zeppelin in a real terminal, with two fake screens.
# screens are the kernel's `vkms` driver: connectors are opened and closed through configfs, and the scanned
# image is read from the kernel with `zp-grab`. drawing uses llvmpipe.
{ pkgs, zeppelin }:
let
  config = pkgs.writeText "config.kdl" ''
    input {
        keyboard { xkb { layout "tr"; }; }
        focus-follows-mouse
    }
    layout {
        gaps 0
        struts { left 0; right 0; top 0; bottom 0; }
        default-column-width { proportion 0.5; }
    }
    output "Virtual-2" { mode "1024x768"; position x=0 y=0; }
    output "Virtual-3" { mode "800x600"; position x=0 y=-600; }
    xwayland-satellite { off; }
    binds {
        Mod+Up { focus-monitor-up; }
        Mod+Down { focus-monitor-down; }
        Mod+Q { close-window; }
    }
  '';
  screens = import ./screens.nix { inherit pkgs; };
in
pkgs.testers.runNixOSTest {
  name = "zeppelin-tty";
  skipTypeCheck = true;
  nodes.machine =
    { pkgs, ... }:
    {
      virtualisation = {
        cores = 2;
        memorySize = 2048;
      };
      boot.kernelPackages = pkgs.linuxPackages_latest;
      hardware.graphics.enable = true;
      security.polkit.enable = true; # permission to switch terminals, as on every desktop
      fonts.packages = [ pkgs.dejavu_fonts ];
      environment.systemPackages = [
        zeppelin
        pkgs.foot
        pkgs.gammastep
        pkgs.python3
      ];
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
      # a real session: logind gives the seat and the terminal.
      systemd.services.zeppelin = {
        after = [ "screens.service" ];
        environment = {
          ZEPPELIN_ARGS = "";
          LIBSEAT_BACKEND = "logind";
        };
        path = [ "/run/current-system/sw" ];
        serviceConfig = {
          User = "alice";
          PAMName = "login";
          TTYPath = "/dev/tty7";
          TTYReset = true;
          TTYVHangup = true;
          StandardInput = "tty-fail";
          StandardOutput = "journal";
          StandardError = "journal";
          UtmpIdentifier = "tty7";
          UtmpMode = "user";
          ExecStartPre = "+${pkgs.kbd}/bin/chvt 7";
          ExecStart = "${zeppelin}/bin/zeppelin --backend tty --gpu llvmpipe --no-rt --card /run/zp-card --config ${config} --startup";
        };
      };
    };

  testScript = builtins.readFile ./vm-test.py;
}
