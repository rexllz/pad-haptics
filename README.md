<h1 align="center"><img src="docs/banner.svg" alt="pad-haptics. Turn game sound into controller vibration on Linux." width="100%"></h1>

<p align="center">
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-0b76b8" alt="License: MIT"></a>
  <a href="#quick-start"><img src="https://img.shields.io/badge/platform-Linux-3d6f86" alt="Platform: Linux"></a>
  <a href="Cargo.toml"><img src="https://img.shields.io/badge/language-Rust-c2562d" alt="Written in Rust"></a>
  <a href="https://github.com/rexllz/pad-haptics/actions/workflows/checks.yml"><img src="https://img.shields.io/github/actions/workflow/status/rexllz/pad-haptics/checks.yml?branch=main&amp;label=checks" alt="Automated checks"></a>
</p>

<p align="center">
  <a href="README.zh-CN.md">中文</a> ·
  <a href="#quick-start">Quick start</a> ·
  <a href="#status">What works</a> ·
  <a href="docs/guide.md">Guide</a> ·
  <a href="https://rexllz.github.io/pad-haptics/">Demo</a>
</p>

## What is pad-haptics?

Inspect game controller motors on Linux and turn desktop audio into
vibration for games without rumble. Try each motor in a local
[browser panel](#the-motor-test-page).

## Quick start

Use Linux with Rust 1.88 or later and Cargo. Audio-driven vibration also
needs PipeWire and `pw-record`. The first check requires no root access.

```sh
cargo install --locked --git https://github.com/rexllz/pad-haptics pad-haptics
pad-haptics probe
```

The probe lists detected controllers and available channels without
activating any motors. If it prints `no game controller found`, wake or
connect the controller and try again.

For a controller with kernel rumble support, play some audio and run
`pad-haptics listen --kernel --max 30`. This limits the drive to 30% and
follows **all desktop playback**. Music is left out once it is recognized, and what you
cause by pressing a button is felt the most. Press **Ctrl+C** to stop. To remove this
Cargo installation, run `cargo uninstall pad-haptics`.

- **In Steam**, set `pad-haptics listen -- %command%` as the launch option of a
  [game without vibration](docs/guide.md#a-game-that-has-no-vibration).
- **For motors in the triggers**, check [what works](#status) and the
  [optional udev rule](docs/guide.md#what-the-rule-does).

This unofficial project is independent of controller manufacturers and
contains none of their code or files.

## Try each motor

`pad-haptics ui` opens a page on your computer with one card per motor. Hold or pulse a
motor, set its strength and mark where you felt it. Motors stop when you let go or close
the page.

![The motor test page](docs/motor-test.png)

## Status

| Part | Support |
|---|---|
| Finding controllers, and the two motors every driver offers | Yes |
| Vibration from sound, `listen` | Yes, through those two motors |
| Leaving out music, in `listen` | Yes, for music that repeats. It [takes up to a few minutes](docs/guide.md#a-game-that-has-no-vibration) |
| Motors in the triggers, over the maker's own channel | On controllers with a four-motor channel |
| Coils in the grips and triggers, and the virtual controller `stand-in` | Experimental |

[Controllers and protocols](docs/controllers.md) lists the controllers, how each one is
reached and the known limits.

## Install or remove

The Cargo installation above is enough for the two standard motors. For motors behind a
maker's own channel, the script also installs an optional udev rule and asks for root once:

```sh
git clone https://github.com/rexllz/pad-haptics
cd pad-haptics
./install.sh
```

The rule lets **every program you run** talk to your controller's private channel. Read
[what it opens](docs/guide.md#what-the-rule-does) first, or use `./install.sh --user-only`
to skip it. `./install.sh --uninstall` removes everything.

## What keeps a controller safe

- It never touches firmware, pairing, calibration or saved settings.
- It sends only commands with a known source and never scans for others.
- No option sends bytes of your choice.
- Motors stop on exit, Ctrl+C and errors. After a crash, run `pad-haptics rest`.

[The full rules](docs/design.md#rules-that-keep-a-controller-safe) each have a test.

## More

<a id="what-the-rule-does"></a><a id="the-motor-test-page"></a><a id="a-game-that-has-no-vibration"></a><a id="how-it-is-put-together"></a>

- [Guide](docs/guide.md): every command and option
- [How it works](docs/design.md)
- [Contributing](CONTRIBUTING.md) and [security](SECURITY.md)

## Licence

[MIT](LICENSE).

Copyright (c) 2026 rexllz. Keep the license notice when you redistribute the code.
If you build on it, please credit it with a link:

```md
Based on [pad-haptics](https://github.com/rexllz/pad-haptics) by rexllz
```
