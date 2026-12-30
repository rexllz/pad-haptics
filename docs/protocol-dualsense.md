# Sony DualSense: what is sent to one, and what a stand-in says

Notes on the reports of the DualSense (`054C:0CE6`) that this project uses, written from
scratch for interoperability. This project is not affiliated with Sony. It contains no code
from the sources below: they were read for their facts, and `dualsense-proto` was written
from these notes.

**Nothing here was tried on a real DualSense by this project.** No such controller was at
hand. Everything is from reading, and the last section lists what that leaves open.

## Where the facts come from

| Mark | Source | Licence | How far it is trusted |
|---|---|---|---|
| **K** | Linux, `drivers/hid/hid-playstation.c`, written by Sony Interactive Entertainment | GPL-2.0-or-later | The strongest source for every field it names |
| **F** | Linux, `drivers/input/ff-memless.c` | GPL-2.0 | How the kernel starts and ends a rumble |
| **S** | SDL, `src/joystick/hidapi/SDL_hidapi_ps5.c` | zlib | Independent of **K**; what Steam and most games send |
| **D** | nowrep/dualsensectl, `main.c` | GPL-2.0-or-later | The kernel's layout plus fields the community found |
| **G** | Nielk1's notes on trigger effects (a public gist) | MIT | The trigger modes and how they are packed |
| **W** | The community's layout of the reports, as carried in awalol/DS5Dongle `src/utils.h` | MIT | One lineage; used where **K** or **S** agree |
| **P** | flok/pydualsense | MIT | An older, separate lineage; cross-check only |
| **N** | nondebug/dualsense: descriptor dumps of a real controller | none: facts only | The USB descriptors |
| **U** | alsa-ucm-conf, the DualSense profile | BSD-3-Clause | Which sound channel drives what |

"Two sources" below means two that do not descend from each other.

Offsets count from the report id, which is byte 0. Numbers of several bytes are
little-endian.

## The output report

On a cable it has the id `0x02` and 47 bytes after it. The kernel sends 63 bytes, the last 15
of them zero; SDL sends 48. Both are in daily use, so a stand-in takes both. **K S**

| Offset | What | Used here |
|---|---|---|
| 1 | Flags: bit 0 "the two motor values count", bit 1 "rumble instead of sound for the coils", bit 2 "right trigger block counts", bit 3 "left trigger block counts" | read; bits 2 and 3 written |
| 3, 4 | The light (right) and the heavy (left) motor, 0 to 255 | read |
| 11 to 21 | Right trigger block | read and written |
| 22 to 32 | Left trigger block | read and written |
| 39 | More flags: bit 2 "the two motor values count, in the newer scaling" | read |

Everything else in the report (lights, volumes, the microphone) is left at zero with its flag
clear, which the controller reads as "leave it as it is". **K S D W**

Over Bluetooth the same 47 bytes travel in report `0x31` of 78 bytes: the id, a byte whose
upper half numbers the reports, a tag (`0x10`), the 47 bytes, and at the end a CRC-32 over
one byte that tells the direction (`0xA2` for output, `0xA1` for input, `0xA3` for feature
reports) followed by the report without its last four bytes. **K S**

## Trigger blocks

A block is one byte for the mode and ten for its parameters. The travel of a trigger is cut
into ten positions, 0 (released) to 9. **G D**, and **S W P** agree on where the blocks are.

| Mode | What it does | Parameters |
|---|---|---|
| `0x05` | Off (older tools send `0x00`) | all zero |
| `0x21` | Feedback: pushes back | a 16-bit mask of the positions that push, then 3 bits for each position holding its strength minus one |
| `0x25` | Weapon: holds, then gives way | a 16-bit value with two bits set, where the step starts and ends; then the strength minus one. Start 2 to 7, end after it and at most 8 |
| `0x26` | Vibration: shakes | mask and 3-bit fields as for feedback, holding the amplitude minus one; the frequency in Hz in parameter 9 |

Strengths and amplitudes are 1 to 8. `dualsense-proto` builds only these four and refuses
values outside these limits.

More modes exist: bow `0x22`, galloping `0x23`, machine `0x27`, and unpacked ones (`0x01`,
`0x02`, `0x06`, `0x11`, `0x12`) that **G** says were left in the firmware and may go. This
project never builds them. A stand-in hears them as "another mode" and does not play them.

**`0xFC`, `0xFD` and `0xFE` are never sent.** **G** says they upset the trigger until the
controller is reset with the button in its back.

A trigger keeps the last block it was given, also after the program that gave it has ended.
That is why `pad-haptics rest` sets both triggers free whether this program touched them or
not.

## Rumble, and the coils in the grips

The two coils have two masters: the sound that is played to the controller, and a "rumble
emulation" in its firmware that imitates two motors from the bytes at offsets 3 and 4.

- Flag bit 1 chooses the emulation. While it is in force the coils do not follow the sound.
  **K S W**
- A report with that bit clear gives the coils back to the sound. SDL sends exactly that when
  a rumble ends, and one browser implementation sends a report of all zeros at its start.
  **S N**
- So a report that sets nothing is how a program says "sound again". `back_to_sound` builds
  it. This project sends it after the kernel's rumble has ended, because the kernel's own
  stop still has the bit set. **K F**, the consequence is inferred.
- This project never sets bit 1 and never writes the motor bytes. Rumble is the kernel's.

On a cable the controller is also a sound card (USB Audio Class 1): four channels of 16 bits
at 48 kHz. Channels 0 and 1 are the headphone jack and the built-in speaker. Channels 2 and 3
are the left and the right coil. **N U**, and both agree with a comment in **K**. A waveform
for the coils is ordinary sound on those two channels; this project keeps the other two
silent.

Over Bluetooth there is no sound card. Waveforms travel in a report of their own there, about
which the sources disagree; this project does not send it and leaves the grips of a
controller on Bluetooth to the kernel's rumble.

## What a stand-in says

`pad-haptics stand-in` makes a device with the DualSense's numbers through the kernel's
uhid. The kernel's driver then asks it three things, each of which it must answer or the
driver gives up: **K**

| Feature report | Length with id | What is answered |
|---|---|---|
| `0x09`, who it is | 20 | An address in bytes 1 to 6. The driver refuses a second controller with an address it already knows, so each stand-in gets its own, marked as made up |
| `0x20`, firmware | 64 | Zeros, and at bytes 44 and 45 the generation `0x0224`: the kernel uses the newer rumble scaling from `0x0215` on and SDL from `0x0224` on, so both do |
| `0x05`, calibration | 41 | No bias and the same count for plus and minus on every axis, so that the driver has something to divide by |

Over Bluetooth the last four bytes of each answer are the checksum.

Every other question is refused, and so is every feature a program tries to set: a stand-in
has no firmware to update and no pairing to change.

Its input report (`0x01`, 64 bytes on a cable) carries the two sticks, the two triggers, a
counter, the directional pad and the buttons, as **K** reads them; the motion sensors say that
it lies still on a table, and no finger is on the touchpad. Its report descriptor is written
in `dualsense-proto` from the lengths of these reports. It is not a copy of a controller's.

What a stand-in made this way is **not** told: a game's waveforms for the coils. They go to
the controller's sound card, and a uhid device has none. Standing in with a sound card needs
a made-up USB device, which needs root.

## Never sent to a real controller

| What | Why |
|---|---|
| Feature reports `0xF4`, `0xF5` | firmware update |
| Feature report `0x08`, and setting `0x09`, `0x0A`, `0x0B`, `0x0C` | pairing and the radio |
| Feature reports `0x80` to `0x85`, `0xA0`, `0xE0`, `0xF0` to `0xF2` | the factory's test and calibration channel |
| Trigger modes `0xFC`, `0xFD`, `0xFE` | see above |
| Flag bit 1, the motor bytes, lights, volumes | not this project's to change |

What is sent: the output report with one or both trigger blocks, and the report that sets
nothing. `dualsense-proto` has no way to build anything else.

## Not known

- Whether any of this holds on a real controller: nothing was tried.
- That a kernel rumble leaves the coils deaf until a later report is inferred from **K**,
  **F** and a comment in **S**.
- That a report without the motor flags ends a running rumble at once comes from **S**'s
  comment and one community lineage (**P**). A stand-in follows it.
- From which firmware the newer rumble scaling counts: the kernel says `0x0215`, SDL and the
  community `0x0224`.
- Whether every firmware treats a report of 48 and one of 63 bytes alike.
- The DualSense Edge (`054C:0DF2`) is taken to be the same in everything used here; its
  descriptors were not found.
