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
#   ... --model               with any of the first three: also fetch the model that names
#                             kinds of sound for "listen" (22 MB, from its publishers)
#
# Shell is used only here, to call cargo and to ask for root once.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
tool="${CARGO_HOME:-$HOME/.cargo}/bin/pad-haptics"

usage() {
  echo "usage: ./install.sh [--stand-in | --user-only | --uninstall] [--model]"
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

# The model that names kinds of sound is CED-Tiny, which its makers publish under the Apache
# License 2.0. It is fetched from them at one fixed version and checked against the sums of
# the files this program was tested with. Nothing else is ever fetched.
kinds="${XDG_DATA_HOME:-$HOME/.local/share}/pad-haptics/kinds"
model_from="https://huggingface.co/mispeech/ced-tiny/resolve/ace276d29dd0bb3f3517b0fa8cf300738c409019"
model_files="model.safetensors 0e086f0cd62814c6def89001f3f25193f75955696f6975ef6800af31d00d6dd7
config.json 3a060c57c28b8138cf66bbab2c0dcab79f07c871b600f52a06f2652bf3cad2bd"

fetch_model() {
  if ! command -v curl >/dev/null || ! command -v sha256sum >/dev/null; then
    echo "curl and sha256sum are needed to fetch the model." >&2
    return 1
  fi
  mkdir -p "$kinds"
  local name sum
  while read -r name sum; do
    if [ -f "$kinds/$name" ] && echo "$sum  $kinds/$name" | sha256sum --check --status; then
      continue
    fi
    curl --fail --location --silent --show-error --max-time 900 \
      --output "$kinds/$name.part" "$model_from/$name"
    if ! echo "$sum  $kinds/$name.part" | sha256sum --check --status; then
      rm -f "$kinds/$name.part"
      echo "$name is not the file this version was tested with. It was not installed." >&2
      return 1
    fi
    mv "$kinds/$name.part" "$kinds/$name"
  done <<<"$model_files"
  echo "Installed the model for kinds of sound in $kinds."
}

mode=install
model=no
stand_in=()
for arg in "$@"; do
  case "$arg" in
    --stand-in) stand_in=(--stand-in) ;;
    --user-only) mode=user ;;
    --uninstall) mode=uninstall ;;
    --model) model=yes ;;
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
  rm -rf "$kinds"
  if "$here/install-system.sh" --installed; then
    as_root "$here/install-system.sh" --remove
  fi
  echo "Uninstalled. The records of past runs and the sounds that were named are kept in"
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

if [ "$model" = yes ]; then
  fetch_model
fi

case ":$PATH:" in
  *":$(dirname "$tool"):"*) echo "Done. Try: pad-haptics probe" ;;
  *) echo "Done. $(dirname "$tool") is not on your PATH, so try: $tool probe" ;;
esac
