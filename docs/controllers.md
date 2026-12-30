# Controllers and vendor protocols

This is the one place where makers and models are named. One maker is left out on purpose:
its protocol is called by what it reaches, four motors. The general parts of the project
know none of them. A controller that is not listed here is found and driven through the
kernel like any other, and needs no entry.

## Vendor protocols that are written

| Protocol | Crate | What it reaches | Document | Support |
|---|---|---|---|---|
| Four motors (maker not named) | `crates/quad-proto` | Four motors, two in the grips and two in the triggers. Reads of firmware, battery, modules, profile and keys | None here | Yes, on the 2.4 GHz receiver |
| Sony DualSense | `crates/dualsense-proto` | Coils in the grips through the controller's own sound card, on a cable. An effect on each trigger. What a stand-in says | `docs/protocol-dualsense.md` | Experimental |
| Flydigi Apex 6 family | `crates/flydigi-proto` | Coils in the grips and in the triggers, as a stream | `docs/protocol-flydigi.md` | Experimental |

How a protocol knows its controller: the four-motor channel by what the channel declares,
byte for byte, whoever made the device; the other two by the USB id of their maker and by
the channel and the reports the controller declares. Each of these fixed values is kept in
the protocol's own module and nowhere else. A model, or a way of connecting, that declares
something else is not recognised until its declaration is added.

## Tested controllers

| Controller | How it was connected | What reached it |
|---|---|---|
| A four-motor controller | 2.4 GHz receiver | The kernel's two motors. Four motors over its vendor channel |
| Flydigi Vader 4 Pro | As an Xbox 360 pad, with one interface | The kernel's two motors, and `listen` through them |

Reports from other controllers help most. [Contributing](../CONTRIBUTING.md) explains what
to include.

## Known limits

- The sound is everything the computer plays, so music in the background moves the motors too.
- On the Vader 4 Pro, the trigger motors are out of reach in Xbox 360 mode.
- A game or Steam that writes to a controller's raw channel itself cannot be noticed, so both
  may vibrate at once.

## Not supported

- **Flydigi Vader 4 Pro, the motors in its triggers.** They are behind an older protocol,
  which is described at the end of `docs/protocol-flydigi.md`. The controller
  did not show that channel as it was connected.

## Why the stand-in is a DualSense

`pad-haptics stand-in` makes a controller in software that games drive in detail. The games
that tell each trigger what to do mostly do so for a DualSense, and the kernel has a driver
for it, so that is the kind the stand-in is. `docs/protocol-dualsense.md` says what it
declares.

## Adding to this page

A new protocol adds a row to the first table, a crate, a document, and one entry in the
table in `crates/pad-haptics/src/protocols.rs`, which is the only place where the program
lists its protocols. A controller that works through the kernel alone adds a row to the
second table and no code. `CONTRIBUTING.md` says
what a change has to keep to.
