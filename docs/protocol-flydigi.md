# Flydigi Apex 6: the coils over the vendor channel

Notes on the part of the private HID channel of Flydigi's Apex 6 controllers that vibration
needs, written from scratch for interoperability. This project is not affiliated with
Flydigi. It contains no code from the sources below: they were read for their facts, and
`flydigi-proto` was written from these notes.

**Nothing here was tried on a controller by this project.** No Apex 6 was at hand.
Everything is from reading what others measured on theirs, and the last section lists what
that leaves open.

## Where the facts come from

| Mark | Source | Licence | How far it is trusted |
|---|---|---|---|
| **O** | mkaliaha/openflydigi: its protocol and research notes and its test fixtures, measured on an Apex 6 Pro through the receiver | CC0-1.0 for those files | The main source: written to be reused, with read-backs of the controller's memory before and after |
| **I** | A report in openflydigi's issue tracker from the owner of a second controller, on a cable, under Linux | issue text: facts only | A second unit and another connection |
| **A** | ReynArts/ApexSenseBridge, a Windows program tried on several Apex 6 Pro | GPL-3.0-or-later: facts only, no code | Independent hardware; agrees with **O** on every frame used here |
| **R** | A third-party write-up of the vendor's Windows engine with a capture of what it sends | attached to a public issue: facts only | The frames as the vendor's own program sends them |
| **Q** | Qzq66's notes on streaming to the grips of an Apex 6 Pro | no licence: facts only | A third unit |
| **S** | SDL, `src/joystick/hidapi/SDL_hidapi_flydigi.c` | zlib | Which models exist and how the answer about the controller is read |
| **V** | The vendor's help pages for the Apex 6 | vendor documentation | Modes and limits |

A frame is used here only when **O**, **A** and **R** give it byte for byte the same. The
four switch frames and the two answers about the controller in this crate's tests are such
frames.

## Which device

A controller of this family is `37D7:2502` on a cable and through its 2.4 GHz receiver
alike. **O I A** Over Bluetooth it is another device, and the vendor says vibration of this
kind does not work there. **V**

The channel is the HID interface whose report descriptor has one collection on usage page
`0xFFA0`, usage `0x01`, with one report of 32 bytes in each direction and no report id.
`pad-haptics` looks for that, not for an interface number.

## Frames

| Offset | What |
|---|---|
| 0, 1 | `5A A5` |
| 2 | the command |
| 3 | the length of the payload plus two |
| 4 to 30 | the payload, then zeros |
| 31 | the sum of bytes 2 to 30 |

An answer has the same head and command. A refusal has a zero at offset 3 and its reason at
offset 5. The controller puts the sum either in the last byte or directly after the
payload; both are taken. **O A R**

The controller drops a request that is the same as the one before it and comes within 100
milliseconds. The reports of the stream are exempt. **O**

It also says things nobody asked for on this channel, so a reader passes over what it did
not ask about. **O**

## What is asked

| Command | Question | What is read from the answer |
|---|---|---|
| `0x01` | What are you? | offset 5 the model, 6 whether through the receiver, 11 the battery (lower half how full, 0 to 10; upper half whether it charges), 15 and 16 the version of the main firmware, 29 one bit for everything it has |
| `0x10` | Has another program taken you over? | offset 5 whether one has, 9 whether its owner allows that |

Of the bits at offset 29, two matter: `0x80` says the grips have coils that take a waveform,
and `0x10` says the triggers do. Three controllers of different owners all answered `0x9F`.
**O I R**

`pad-haptics` decides from these bits and never from the model number: a list of editions
would refuse the next one, as it did in another program. The grips of a model without the
bit `0x80` are motors that turn, and the stream is not started for it.

A controller that another program has taken over is not told a word more. A game's rumble
then reaches it by a way this program cannot watch.

## The switch

Command `0x53` says what a pair of coils follows. Its payload starts with an area: `01` is
"for now" and is kept in the controller's memory only; `00` changes what the controller has
stored, and is never built here. Then comes which coils, `02` for both triggers and `12` for
both grips, and a mode.

| Payload | Meaning |
|---|---|
| `01 12 02 40 00` | both grips follow the stream |
| `01 12 00` | both grips follow what the controller has stored again: out of the box, a game's rumble |
| `01 02 03 00 40` | both triggers follow the stream |
| `01 02 00` | both triggers follow what is stored again |

Nobody has published what the bytes after the mode mean. They are sent as the vendor's
program sends them and are not varied. **O A R**, and **Q** for the grips.

The order is the vendor's: the triggers first, then the grips, then a pause of about 94
milliseconds before the first report of the stream. **A R**

What makes this fit the rule against bricking: after every streaming session **O** read the
controller's stored settings back and found them byte for byte as before, and a controller
that is switched off and on has forgotten the switch. **O A**

What makes it need care: while the grips follow the stream the controller does not play a
game's rumble on them, and it stays that way for as long as it has power, also when the
program that switched it has died. **O A** So `pad-haptics`

- says "follow what is stored" for both pairs whenever it opens such a controller, before
  anything else, in case a run before this one ended badly;
- says it again on every way out, the second half also when the first fails;
- hands the coils back the moment a game rumbles, and leaves them to the game for a while;
- hands them back after ten seconds with nothing to play;
- has `pad-haptics rest`, which says it and reports whether the controller answered.

The vendor's program sends four more frames after it stops. The controller refuses each of
them on three firmware versions, and they are not needed. They are not built here. **O I Q**

## The stream

Command `0x57` carries eight instants. An instant is three bytes: the triggers, the left
grip, the right grip. The controller plays a thousand instants a second, so one report is
due every eight milliseconds. **O A R Q**

| Offset | What |
|---|---|
| 4 | which columns count: `0x98` the two grips, `0x9E` the grips and the triggers |
| 5 to 28 | eight instants |

A sample is one byte, with 128 for a coil at rest and 0 and 255 for all the way to either
side. A column that does not count carries 128 throughout. **O A R**

The two triggers share one column. Which of them plays it can be asked for in the first
byte, but newer firmware plays it on both whatever is asked, so both is what this project
always asks for, and it adds up what the two were to be given. **O A**

Three things this project does on top, none of them from a measurement of its own:

- **Not further than the vendor goes.** A grip is given at most 122 of 127 from rest and a
  trigger at most 46: the strongest the vendor's own engine was seen to send. Nobody has
  published what the coils take for long. **R A**
- **Nothing is sent while nothing plays.** The vendor's engine does that, and a stream of
  rest is said to make the coils hum. Two reports of rest follow the last sound, so that no
  coil is left pushed to one side. **O A**
- **A waveform is thinned out before it is sent.** Sound comes at 48,000 samples a second
  and the stream takes 1,000, so what is above 500 Hz is filtered out first; otherwise it
  would come out as a pitch that was never there.

The controller is said to stop all four coils below a fifth of its battery. **V**

## Never sent

The same channel stores settings, starts firmware updates, calibrates and resets. An
allow-list keeps all of that out: `flydigi-proto` can build the two questions, the four
switch frames and the stream, and a frame that it did not build cannot be sent.

| Command | What it does |
|---|---|
| `1F` | puts a chip of the controller into firmware-update mode |
| `AF FF` | resets the whole controller, calibration included |
| `53` with area `00` | changes the stored setting of the triggers and motors |
| `A0`, `A2`, `A4`, `A7`, `AD` | write settings, choose and store profiles |
| `F0` | calibration |
| `1B`, `1C`, `11` | change the connection mode, take the controller over, reroute its input |
| `03`, `20`, `54` to `56` | not understood |
| `FC` | asks the controller to report a game's rumble; one source only, so the kernel is watched for that |

## Not known

- Whether any of this holds on a controller in this project's hands: nothing was tried.
- Whether the installed firmware checks the sum of a stream report, and whether it answers
  one. The answers are read and passed over either way.
- What the controller does when the stream stops without the switch back. The sources say
  it stays switched until it is told otherwise or loses power.
- Whether a stream works while the vendor's setting "allow third-party apps" is off. Three
  programs stream without taking the controller over, and one test controller had it off.
- Whether more than a thousand instants a second can be played. One program reports so for
  one controller, by ear. This project keeps to what the vendor's engine sends.
- How long a game should keep the coils after it last rumbled. Ten seconds is a guess until
  it is tried with games.
- The base Apex 6, with motors that turn in its grips and coils in its triggers: its
  trigger coils alone are not driven here, because nothing was found on streaming to the
  triggers without the grips.

## Not written: the older protocol, as the Vader 4 Pro speaks it

Nothing in this project speaks it yet. What follows is what SDL's driver does
(`src/joystick/hidapi/SDL_hidapi_flydigi.c`, zlib licence, as read from SDL's main branch in
December 2026), written down so that the work can start from it. None of it was tried here.

- **Where.** A controller with the older protocol shows the USB id `04b4:2412`, and the
  driver takes HID interface 2 of it.
- **Who it is.** The driver writes report `05` with command `EC` and ten zero bytes, and
  waits for a reply of 32 bytes that carries `EC` at offset 15. Offset 3 of the reply is a
  model number; 85, 91 and 105 are the Vader 4 Pro. Offsets 9 and 10 are the firmware
  version.
- **Four motors in one report.** Report `05`, command `0F`, then four strengths of one byte
  each: the low-frequency grip motor, the high-frequency one, the left trigger, the right
  trigger. The driver sends it no more often than every 50 ms. Only the Vader 4 Pro is given
  the two trigger strengths.

The Vader 4 Pro seen here was connected as an Xbox 360 pad (`045e:028e`) with a single
interface, so this channel was not there. Which mode of the controller shows it is the first
thing to find out: `pad-haptics probe` in each mode will tell.
