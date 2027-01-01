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

Use Linux with Rust 1.89 or later and Cargo. Audio-driven vibration also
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
| Sounds that go on, such as a fire, rain or an engine, in `listen` | Yes, softly, for sounds that are plainly noise |
| Beeps of a warning, an alarm or a timer, in `listen` | Yes, from the fourth beep of an even row |
| Naming kinds of sound with a local model, in `listen` | Experimental. See [below](#sounds-that-go-on-and-a-model-that-names-them) |
| Motors in the triggers, over the maker's own channel | On controllers with a four-motor channel |
| Coils in the grips and triggers, and the virtual controller `stand-in` | Experimental |

[Controllers and protocols](docs/controllers.md) lists the controllers, how each one is
reached and the known limits.

## Warnings you can feel

Food that is about to burn, little health, a clock that runs out: games say it with beeps.
They are notes that repeat, often softer than the music, so a rule that leaves music out
leaves them out too. `listen` knows a row of beeps by how exact it is, one pitch that is
switched on and off, as loud and as long every time and back after the same time, and taps
the grips with every beep from the fourth on.

In a recording of a game, a warning that beeped once a second under the music was felt at
every beep from the sixth second on, and nothing else in two and a half minutes was taken
for one. Eleven minutes of music and speech gave no tap at all.
[How it is known](docs/guide.md#beeps).

## Sounds that go on, and a model that names them

A fire, rain, an engine or a pot that boils has no low end and no sudden start, so a rule
that waits for a thump or a hit feels nothing of it. `listen` measures the grain of a sound
instead: what is noise with no pitch that stands out reaches the grips as a soft, steady
rumble, and music or a voice does not.

Grain alone cannot tell poured water from a cymbal. A small model can name what it hears,
on your own processor. Get it once, and `listen` uses it from then on:

```sh
./install.sh --user-only --model   # 22 MB, checked against fixed sums
pad-haptics listen                 # says "kinds of sound: named by the model"
pad-haptics listen --no-kinds      # one run without it
```

- It looks at the last two seconds about once a second, which takes 3.4 ms on one core and
  36 MiB of memory. The model is CED-Tiny, with 5.5 million parameters for 527 kinds of sound.
- The arithmetic is written out by hand in Rust, about 1,250 lines with only the standard
  library. It uses AVX-512 or AVX2 where the processor has them and needs no other software.
- The sound is never stored or sent anywhere. Of a sound it named, twelve numbers are kept.
- When it finds an effect, a sound that is less plainly noise is let through as well. When
  it finds none, the way is closed, which keeps music and speech out from the first seconds.
- What it said of a sound is remembered by the sound's shape, twelve numbers. The next time
  that sound plays it is known within half a second, and the model is asked less often.

On recordings of ten kinds of effect, of music and of speech, poured water and a vacuum
cleaner were let through two to three times as long with the model, and music, singing and
speech got through 1 to 3 percent of the time instead of 9 to 43. Laughter and crying got
through more often than without it. It is experimental: it has been measured on recordings,
not tuned on games. [The guide](docs/guide.md#naming-kinds-of-sound) has every step: what
the model changes, how to see what it says, what is stored and how to remove it.

## Quick, local and small

`listen` runs beside your game, so it was built to be quick and to stay out of the way.

| | Measured |
|---|---|
| From a sound to the command for the motors, inside the program | About 45 ms, 72 at the most, with the model or without |
| Processor and memory | About 3 percent of one core. 11 MiB, and 47 with the model |
| The model, one look at two seconds of sound | 3.4 ms on one core, about once a second |
| The program | One file of 1.2 MiB. `probe` answers in about a millisecond |
| Libraries from outside | One, `libc` |
| Tests | 409, none of which needs a controller |

- **Local.** Sound is taken from the sound server, never from a microphone, and never stored
  or sent. The model runs on your processor: no graphics card, no account, and no network
  after its one download. It runs on a thread of its own, so it adds no delay.
- **Written out in Rust.** The model's arithmetic is part of the project, not a framework.
  It picks AVX-512, AVX2 or plain code when it starts, and a look took 3.41 ms against
  3.38 ms for a general inference library running the same model.
- **One signal for every kind of motor.** Sound becomes a waveform for each of four places,
  two grips and two triggers, by a part that knows no controller. A motor that turns is
  told how strong, a coil plays the waveform itself, and two motors get the four places
  folded into two. Only a maker's own channel is specific, and each is a small crate with a
  typed function for every command.

[How it is built, and how these were measured](docs/design.md#time-and-size).

## Also in the program

- `stand-in`: a controller in software, of a kind that games drive in detail. What a game
  asks of it, its rumble and what each trigger is to do, is played on the motors your
  controller has. Experimental. [How to use it](docs/guide.md#a-virtual-controller).
- Coils: where a controller has coils in place of motors, they play the waveform itself,
  through the controller's own sound card or as a stream over its channel. Experimental.
- `channel info`, `profile` and `watch`: firmware, battery, settings, sticks and triggers of
  a controller with a known channel. They only read.
- `rumble` runs the two standard motors from the command line, and `channel verify` reads
  everything and then runs each motor by itself.
- `listen` has options for music, presses, a delay for Bluetooth headphones, strength and
  places to leave alone. [All of them](docs/guide.md#vibration-from-sound).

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
to skip it. Add `--model` to either to fetch the [model](#sounds-that-go-on-and-a-model-that-names-them)
as well: 22 MB from its publishers, checked against fixed sums. `./install.sh --uninstall`
removes everything.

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

The optional model is CED-Tiny by Heinrich Dinkel, Yongqing Wang, Zhiyong Yan, Junbo Zhang
and Yujun Wang ("CED: Consistent ensemble distillation for audio tagging", 2024), under the
Apache License 2.0. It is fetched from its publishers and is not part of this repository.

Copyright (c) 2026 rexllz. Keep the license notice when you redistribute the code.
If you build on it, please credit it with a link:

```md
Based on [pad-haptics](https://github.com/rexllz/pad-haptics) by rexllz
```
