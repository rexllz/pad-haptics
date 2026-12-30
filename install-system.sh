#!/bin/bash
# System part of install.sh: the udev helper and the rule that calls it, and with --stand-in
# the rule that opens /dev/uhid. The places of these files are named here and nowhere else.
#
#   install-system.sh [--stand-in]            install, as root
#   install-system.sh --remove                take all of it away again, as root
#   install-system.sh --current [--stand-in]  succeed when what would be installed is there already
#   install-system.sh --installed             succeed when any of it is there
#
# DESTDIR=/some/dir puts the files under that directory and leaves udev alone, for building a
# package.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
root="${DESTDIR:-}"
helper=/usr/local/libexec/pad-hidraw-acl
rule=/etc/udev/rules.d/70-pad-haptics.rules
stand_in_rule=/etc/udev/rules.d/71-pad-haptics-stand-in.rules

mode=install
stand_in=no
for arg in "$@"; do
  case "$arg" in
    --stand-in) stand_in=yes ;;
    --remove) mode=remove ;;
    --current) mode=current ;;
    --installed) mode=installed ;;
    *)
      echo "usage: install-system.sh [--stand-in | --remove | --current [--stand-in] | --installed]" >&2
      exit 2
      ;;
  esac
done

# What goes where: "file in this checkout:place on the system".
wanted=("target/release/pad-hidraw-acl:$helper" "udev/70-pad-haptics.rules:$rule")
if [ "$stand_in" = yes ]; then
  wanted+=("udev/71-pad-haptics-stand-in.rules:$stand_in_rule")
fi

# Have udev read its rules again and apply them to what is already there.
refresh() {
  [ -z "$root" ] || return 0
  udevadm control --reload
  udevadm trigger --subsystem-match=hidraw --action=change
  udevadm trigger --subsystem-match=misc --sysname-match=uhid --action=change
  udevadm settle --timeout=10 || true
}

case "$mode" in
  current)
    for pair in "${wanted[@]}"; do
      cmp -s "$here/${pair%%:*}" "$root${pair#*:}" || exit 1
    done
    ;;
  installed)
    for file in "$helper" "$rule" "$stand_in_rule"; do
      if [ -e "$root$file" ]; then
        exit 0
      fi
    done
    exit 1
    ;;
  install)
    for pair in "${wanted[@]}"; do
      to="$root${pair#*:}"
      case "$to" in
        *.rules) permissions=644 ;;
        *) permissions=755 ;;
      esac
      install -Dm"$permissions" "$here/${pair%%:*}" "$to"
    done
    if [ "$stand_in" = yes ] && [ -z "$root" ]; then
      # The rule acts on the device, which is only there once the module is.
      modprobe uhid || true
    fi
    refresh
    ;;
  remove)
    rm -f "$root$helper" "$root$rule" "$root$stand_in_rule"
    refresh
    echo "The rules and the helper are gone. A channel that is open now stays open until its"
    echo "controller is plugged in again, and /dev/uhid until the computer restarts."
    ;;
esac
