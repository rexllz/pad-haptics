#!/bin/bash
# Build pad-haptics and install it: the tool for you, and a udev rule with its helper for the
# system. Run as your normal user.
#
#   ./install.sh              the tool, the rule and its helper
#   ./install.sh --stand-in   also open /dev/uhid to you, which "pad-haptics stand-in"
#                             needs. udev/71-pad-haptics-stand-in.rules says what that means
#   ./install.sh --user-only  the tool alone, nothing for the system and no question for
#                             root. The kernel's two motors and "listen" need no more
#   ./install.sh --uninstall  take away what this script installed
#
# Shell is used only here, to call cargo and to ask for root once.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
tool="${CARGO_HOME:-$HOME/.cargo}/bin/pad-haptics"

usage() {
  echo "usage: ./install.sh [--stand-in | --user-only | --uninstall]"
}

# Run a command as root: without a question where sudo asks none, through the desktop's own
# dialog where there is one, and otherwise with sudo asking in this terminal. With DESTDIR the
# files go to a directory of whoever builds a package, which needs no root.
as_root() {
  if [ "$(id -u)" = 0 ] || [ -n "${DESTDIR:-}" ]; then
    "$@"
  elif command -v sudo >/dev/null && sudo -n true 2>/dev/null; then
    sudo "$@"
  elif command -v pkexec >/dev/null && [ -n "${DISPLAY:-}${WAYLAND_DISPLAY:-}" ]; then
    pkexec "$@"
  elif command -v sudo >/dev/null; then
    sudo "$@"
  else
    echo "Neither sudo nor pkexec was found. Run this as root: $*" >&2
    return 1
  fi
}

mode=install
stand_in=()
for arg in "$@"; do
  case "$arg" in
    --stand-in) stand_in=(--stand-in) ;;
    --user-only) mode=user ;;
    --uninstall) mode=uninstall ;;
    -h | --help)
      usage
      exit 0
      ;;
    *)
      usage >&2
      exit 2
      ;;
  esac
done

if [ "$mode" = uninstall ]; then
  rm -f "$tool"
  if "$here/install-system.sh" --installed; then
    as_root "$here/install-system.sh" --remove
  fi
  echo "Uninstalled. The records of past runs are kept in"
  echo "${XDG_STATE_HOME:-$HOME/.local/state}/pad-haptics; delete that folder if you like."
  exit 0
fi

if ! command -v cargo >/dev/null; then
  echo "cargo was not found. Install Rust first: https://www.rust-lang.org/tools/install" >&2
  exit 1
fi
cargo build --release --locked --manifest-path "$here/Cargo.toml"
install -Dm755 "$here/target/release/pad-haptics" "$tool"

if [ "$mode" = user ]; then
  echo "Installed $tool, and nothing for the system."
elif "$here/install-system.sh" --current "${stand_in[@]}"; then
  # Root is only asked for when the rules or the helper changed.
  echo "The udev rules and the helper are already installed."
else
  echo "Root is needed once, for the udev rule and its helper. docs/guide.md says what they do."
  as_root "$here/install-system.sh" "${stand_in[@]}"
fi

case ":$PATH:" in
  *":$(dirname "$tool"):"*) echo "Done. Try: pad-haptics probe" ;;
  *) echo "Done. $(dirname "$tool") is not on your PATH, so try: $tool probe" ;;
esac
