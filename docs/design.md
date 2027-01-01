# How pad-haptics works

The general parts know no maker and no model. Each decides from what a device says about
itself, so a controller released tomorrow is treated like one that was here from the start.

| Part | What it does | What it goes by |
|---|---|---|
| Finding | Lists controllers, their actuators and the ways to reach each | What the kernel and the device's own descriptors declare |
| Access | Opens the raw channel of a game controller to the person at the machine, and no keyboard or mouse | The HID report descriptor and the USB interface descriptors |
| The signal | A waveform for each of four places, two grips and two triggers, made from what the computer plays | Nothing about any controller |
| Giving way | Leaves a place alone while a game vibrates it | The rumble a game sends through the kernel |
| Delivery | Gives a controller as much of the signal as its actuators can show | The kind of each actuator and the way to reach it |
| The stand-in | A controller in software, of a kind that games drive in detail. What a game asks of it is played on the real one | What the game sends |
| The guard | Refuses whatever could change a controller for good | The rules further down |

Delivery knows actuators by kind:

| Actuator | It is told | Ways to reach it |
|---|---|---|
| A motor that turns, in a grip or in a trigger | How strong | The kernel's rumble, for any controller. Strengths over a vendor channel |
| A coil | A waveform | Sound to the controller's own sound card. A stream over a vendor channel |
| A trigger that can shake or push back | An effect | A report the controller declares |

A vendor channel is the one part that belongs to a maker, because its bytes do. Each such
protocol is a small crate of its own, with a typed function for every command and no I/O. It
is used only for a controller that declares the channel and the reports the protocol writes,
and that answers a read. A controller that no protocol knows needs no entry anywhere: it is
driven through the kernel like any other.

See [controller coverage](controllers.md) for the protocols implemented
and hardware tested.

## Rules that keep a controller safe

These are enforced by the structure of the code, not by care.

1. **No raw send.** The transport only accepts a frame that a protocol crate has built and
   cleared. There is no command, option or function that writes arbitrary bytes.
2. **Nothing persistent.** Firmware transfer, factory mode, pairing and addresses,
   configuration writes, saving to flash and calibration are not implemented. A protocol
   crate can build the frames it has a typed function for and no others, and where a
   protocol has such commands, a guard on the outgoing frame refuses their headers a second
   time.
3. **Only commands with a source.** A command is used when it appears in the maker's own
   software or in more than one independent description of it, and its meaning is
   understood. Command numbers are never scanned or guessed.
4. **Motors always stop.** A run by hand is limited to five seconds. A run that follows a
   signal rests whenever the signal does and turns down what never rests. The motors are
   switched off on every way out: normal end, error, Ctrl+C, SIGTERM.
5. **Read before acting.** Nothing is sent to motors behind a vendor channel unless the
   controller first answered a read on the same channel, and nothing is sent to a channel
   that does not declare the reports the protocol uses.
6. **What was changed is put back.** A switch that lasts while the controller has power,
   such as coils handed to a stream or an effect set on a trigger, is undone on every way
   out, and once more when a controller is opened, in case a run before ended badly.

The tests run every procedure against a simulated controller, and each of these rules has a
test that fails when the rule is taken out.

## Layout

| Crate | What it is |
|---|---|
| `crates/hid-topology` | Tells game-controller, vendor-defined and other HID interfaces apart from what the device declares. No dependencies. |
| `crates/pad-hidraw-acl` | The udev helper: exit status 0 when a raw HID node may be opened to the seat. |
| `crates/haptic-signal` | The signal every controller shares: made from sound, reduced to strengths, turned into drive for the motors a controller has, giving way to a game. No I/O, no dependencies. |
| `crates/sound-kinds` | Scores 527 kinds of sound in a piece of audio: reads the weights of a small model and runs it on the processor, with wide registers where there are some. No I/O but reading that file, no dependencies. |
| `crates/*-proto` | One crate for each vendor protocol: typed requests and replies, and what guards the frames that are sent. No I/O, no dependencies. |
| `crates/pad-haptics` | The command-line tool, the motor test page, `listen` and the stand-in. |

The only crate from outside is `libc`.
