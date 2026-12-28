# two-connector card from the kernel's fake screen driver; path /run/zp-card.
{ pkgs }:
pkgs.writeShellScript "zp-screens" ''
    set -eu
    # let the machine's own card load first: connector names (Virtual-N) follow the load order.
    for _ in $(seq 100); do
      [ -e /sys/class/drm/card0-Virtual-1 ] && break
      sleep 0.1
    done
    modprobe vkms create_default_dev=0
    d=/sys/kernel/config/vkms/zp
    mkdir $d
    for i in 1 2; do
      mkdir $d/planes/p$i $d/crtcs/c$i $d/encoders/e$i $d/connectors/k$i
      echo 1 > $d/planes/p$i/type
      ln -s $d/crtcs/c$i $d/planes/p$i/possible_crtcs/
      ln -s $d/crtcs/c$i $d/encoders/e$i/possible_crtcs/
      ln -s $d/encoders/e$i $d/connectors/k$i/possible_encoders/
      echo 1 > $d/connectors/k$i/status
    done
    # only the first screen has a cursor layer: it draws the cursor into the other's frames.
    mkdir $d/planes/cursor
    echo 2 > $d/planes/cursor/type
    ln -s $d/crtcs/c1 $d/planes/cursor/possible_crtcs/
    # and only its top layer, see src/tty/direct.rs.
    mkdir $d/planes/over
    echo 0 > $d/planes/over/type
    ln -s $d/crtcs/c1 $d/planes/over/possible_crtcs/
    echo 1 > $d/enabled
    udevadm settle
    for c in /sys/class/drm/card*; do
      case "$(readlink -f $c)" in */card*/card*-*) ;; *vkms*|*/faux/*|*/zp/*) ln -sfn /dev/dri/$(basename $c) /run/zp-card ;; esac
    done
    ls -l /run/zp-card
''
