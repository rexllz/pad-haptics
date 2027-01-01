# Security

## Reporting

Report a vulnerability through GitHub's private reporting on this repository: the Security
tab, then "Report a vulnerability". Please do not open a public issue for it.

A way to make this program send a controller something that could damage it counts as a
vulnerability. So does anything that lets one program reach what it otherwise could not.

## What this project touches

- **Raw HID nodes of game controllers.** `./install.sh` installs a udev rule and a helper
  that open such a node to the person sitting at the machine. The [guide](docs/guide.md#what-the-rule-does) says how the
  helper decides and what you accept by installing it. Keyboards and mice stay closed.
- **`/dev/uhid`**, only with `./install.sh --stand-in`. Every program you run can then make a
  HID device of any kind. It is not installed unless asked for.
- **The page of `pad-haptics ui`.** It listens on the loopback address only, wants a key that
  is made anew for every run, and refuses requests that name another host or come from
  another page. It ends by itself when nobody has used it for a while.
- **Sound.** `pad-haptics listen` reads what the computer plays, never a microphone. Nothing
  of it is sent anywhere, and nothing is stored unless you ask with `--trace`. Then the
  record of the run holds how loud the sound was twenty times a second, in two ranges. No
  sound can be made from that again, but it shows when something played.
- **Buttons.** `pad-haptics listen` asks the kernel how the buttons and sticks of the
  controller it vibrates stand, to tell what the player caused. The record of the run
  holds how often something was pressed, and with `--trace` also when. Which button it was
  is never stored. `--no-presses` turns all of that off.
- **The network.** Nothing in this project connects to another machine.
- **Records of runs.** Each run writes what it sent to a controller and what it read from it
  to `~/.local/state/pad-haptics/journal`. Look through a record before you attach it to an
  issue: it holds what your controller answered.

## What it will not do

The rules that keep a controller from being damaged are listed in
[the design notes](docs/design.md#rules-that-keep-a-controller-safe). In short: no
firmware, no factory or pairing commands, nothing that stores a setting, no command without a
source, and no way to send bytes of your own choosing.
