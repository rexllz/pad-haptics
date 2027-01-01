# Using pad-haptics

Installation in detail, every command and how each one keeps a controller safe. For a first try, start with the [README](../README.md#quick-start).

- [Install](#install) · [What the rule does](#what-the-rule-does)
- [Commands](#commands) · [The motor test page](#the-motor-test-page)
- [Vibration from sound](#vibration-from-sound) · [A game that has no vibration](#a-game-that-has-no-vibration)
- [A virtual controller](#a-virtual-controller) · [Back to how it was](#back-to-how-it-was)

## Install

For vendor channels, review [the access rule](#what-the-rule-does)
before installing it. The Cargo installation above is enough for kernel rumble.

```sh
git clone https://github.com/rexllz/pad-haptics
cd pad-haptics
./install.sh
```

For the tool alone, run `./install.sh --user-only` instead. To remove a
script installation, use `./install.sh --uninstall`.

`./install.sh` builds the workspace, puts `pad-haptics` in `~/.cargo/bin`, and asks for root
once to install two files:

- `/etc/udev/rules.d/70-pad-haptics.rules`
- `/usr/local/libexec/pad-hidraw-acl`, the helper the rule calls

### What the rule does

Linux gives raw HID nodes to root only. The rule opens a raw node to the person sitting at
the machine when the device says about itself that it is a game controller:

- the interface declares game input (joystick, gamepad, wheel), or
- the interface is vendor-defined and another interface of the same device is a game
  controller.

The decision is made from the HID report descriptor and the USB interface descriptors, not
from a list of vendors or products, so a controller released tomorrow is handled the same way.

An interface that declares a keyboard, a mouse or anything else that is not game input stays
closed, also when it sits on a controller. Opening it would let any program read what is
typed.

What you accept by installing it: every program you run can then talk to the private channel
of your controllers, including commands this project refuses to send. That is the same kind
of access the device rules shipped with Steam grant for the controllers they list.

To remove it, run `./install.sh --uninstall`. It deletes the files and has udev read its
rules again. A channel that is open at that moment stays open until its controller is
plugged in again.

### The option `--stand-in`

```sh
./install.sh --stand-in
```

Only `pad-haptics stand-in` needs this. It installs a third file,
`/etc/udev/rules.d/71-pad-haptics-stand-in.rules`, which opens `/dev/uhid` to the person
sitting at the machine. Through that node a program makes a HID device that exists in
software only.

What you accept by installing it: every program you run can then make such a device of any
kind, a keyboard that types included, and hands the kernel's HID drivers a report descriptor
of its own choosing. That is close to what `/dev/uinput` allows, which the device rules
shipped with Steam open the same way. It is not installed unless asked for.

`./install.sh --uninstall` removes it with the rest. The node stays open until the computer
restarts; to close it at once, run `setfacl -b /dev/uhid` as root.

## Commands

```text
pad-haptics probe                 list controllers, their actuators and how each can be reached
pad-haptics rumble                the two grip motors of any controller, through the kernel
pad-haptics ui                    a page in the browser for trying every motor by hand
pad-haptics listen                what this computer plays, as vibration on the controller
pad-haptics listen -- COMMAND     the same for as long as a command runs
pad-haptics stand-in              a controller that is not there, played on the controller that is
pad-haptics rest                  every controller back to how it is without this program
pad-haptics channel info          what a controller says about itself over its vendor channel
pad-haptics channel profile       the settings it holds (read only)
pad-haptics channel watch         sticks, triggers and buttons as the controller reads them
pad-haptics channel vibrate       run chosen motors and show what the sensors did
pad-haptics channel verify        the whole check: read everything, then each motor on its own
pad-haptics channel demo          a different number of pulses on each motor, to tell them apart by hand
```

`probe` reads sysfs only and opens nothing. Its last lines say whether a stand-in can be
made. `channel` is for a controller whose protocol brings such tools; which protocol answers
is decided by what the connected controller declares, not by a name on the command line.
`pad-haptics --help` lists every command and option.

## The motor test page

`pad-haptics ui` starts a small server and opens its page: one card per motor with **Pulse**
and **Hold**, a count test, what the controller reads from its own sticks and triggers, and
marks for where each motor was felt. The marks go into the journal, so the person holding the
controller does not have to report anything.

![The motor test page](motor-test.png)

It drives whatever it finds: the motors or coils a controller has behind its own channel next
to its kernel rumble for comparison, or the kernel rumble alone of any other controller. A
coil takes no strength but a waveform, so the page gives it a tone whose pitch can be chosen
(40 to 250 turns a second) and whose strength the slider sets. A controller that goes to
sleep and wakes up is picked up again.

How it stays safe:

- It listens on `127.0.0.1` only, answers only under its own address, and wants the key that
  is part of the address it prints. Another program or another web page cannot reach the
  motors.
- A motor runs only while the page keeps asking, for at most five seconds in one go. Hiding
  or closing the tab stops the motors and lets the controller go.
- A tone never uses more than four fifths of a coil's swing, and it fades in and out.
- The server leaves by itself after 20 minutes without a page.

Every report sent to or received from a vendor channel is written to a journal in
`~/.local/state/pad-haptics/journal/`, one JSON object per line, so that it can be said
afterwards exactly what was done to a device.

## Vibration from sound

`pad-haptics listen` turns what the computer plays into vibration on whatever controller is
connected. Sound is the first source of a signal that does not depend on the controller:

1. **A source makes the signal once.** It is a waveform for each of four places: the two
   grips and the two triggers. From sound, the low end (below 90 Hz) goes to the grips as it
   is, left to left and right to right. Of the rest, the first moment of every sudden sound
   goes to the triggers: a shot or a hit passes, a voice or a held note does not.
2. **A game comes first.** While a game vibrates a place itself, the signal leaves that place
   alone, and comes back within a second after the game let go. The signal fills the places a
   game cannot reach, such as motors in the triggers of a controller that the game takes for
   a plain two-motor pad, and every place of a game that does not vibrate at all.
3. **A controller is given as much of it as its motors can show.** A coil is given the
   waveform itself. A motor that only knows "how strong" is told the strength of its waveform
   twenty times a second. Four such motors each stand for their own place. The two that every
   controller has through the kernel share the signal by kind: the heavy one takes the low
   end, the light one the sudden sounds. A place without a motor gets nothing.

So a controller needs no settings of its own. What it needs is a way to deliver strengths or
waveforms to its motors, and there are few such ways:

| Way | Reaches | Found by |
|---|---|---|
| The kernel's rumble | Two motors of any controller with a driver | What the driver says it can do |
| Strengths over a vendor channel | Motors the kernel does not reach, such as one in each trigger | The channel the controller declares, and its answer to a read |
| Sound to the controller's own sound card | Coils in the grips | A sound card on the same USB device with the channels for it |
| A stream over a vendor channel | Coils in the grips and in the triggers | The channel the controller declares, and what it answers about its coils |
| Trigger effects | A motor or a mechanism in each trigger | The reports the controller declares |

A controller none of these knows is driven through the kernel, like any other.

```text
pad-haptics listen                   follow the sound until Ctrl+C
pad-haptics listen -- COMMAND        follow it for as long as COMMAND runs
pad-haptics listen --music           vibrate to music as well
pad-haptics listen --presses         only what is heard right after you press a button
pad-haptics listen --no-presses      every sound counts the same, whatever you press
pad-haptics listen --kernel          the kernel's two motors, also where there are more
pad-haptics listen --both            do not give way to a game: both vibrate
pad-haptics listen --leave triggers  never fill in the triggers (or grips, or one place by name)
pad-haptics listen --max 60          no motor above 60 percent (80 unless told otherwise)
pad-haptics listen --gain 6          treat the sound as 6 dB louder than it is
pad-haptics listen --delay 150       vibrate 150 ms later, for sound that is heard late (Bluetooth)
pad-haptics listen --trace           note every moment in the journal, to find out why a sound was or was not felt
pad-haptics listen --dry-run         no controller: print what the motors would be told
pad-haptics listen --dry-run --coils the same for a controller with coils
```

### A game that has no vibration

Give the game to `listen` as its command. It lasts as long as the game does, passes on a
request to stop, and ends with what the game ended with. In Steam, as the game's launch
options:

```text
pad-haptics listen -- %command%
```

What to expect:

- The sound that is heard is everything the computer plays, not the game alone.
- Music is told from effects by its repetition. What keeps coming back at the same distance
  is left out, and what is louder than that stays. While music plays, a sound also has to
  begin with a hit: a sudden rise in several ranges of pitch at once. You go on hearing the
  music as it is. It takes from a few seconds to a few minutes until a piece is recognized,
  longest under many effects. Some music never is, and long steady gunfire is felt less.
- Held notes are turned down, with or without music, so every shot of a burst is felt by
  itself. An engine or a long rumble stays.
- A sound that goes on and is noise, such as a fire, rain or an engine, reaches the grips as
  a soft, steady rumble, though it has no low end and no sudden start. Music and voices are
  made of pitches and do not. With the [model](#naming-kinds-of-sound) more such sounds pass
  and less music does.
- Beeps are felt one by one: a warning, an alarm, a timer. See [below](#beeps).
- What you do is felt the most. A sound within a third of a second after a button or trigger
  of the same controller went down has its full strength, and others have less than half.
  With two players each feels their own. When a controller is not touched for four seconds,
  in a menu or during a story, it stops vibrating. `--presses` leaves out every sound that no
  press came before, also hits you take. `--no-presses` turns all of this off. It asks the
  kernel how buttons and sticks stand, and keeps nothing of it.
- How loud the game is set plays no part: the loudest moment lately counts as full scale,
  and everything else is measured against it. So the same game feels the same at any
  volume of its own or in the mixer, and the volume of the output is not in what is heard
  at all. A game that was turned down is followed at once when it gets louder and over
  minutes when it gets quieter. `--max` and `--gain` change how strong it feels.
- A trigger motor only speaks while its trigger is held, when the controller reports that.
  Otherwise the grip on that side takes its part.
- The motors are told twenty times a second. Inside the program a sound takes about 45 ms to
  become a command, 72 at the most, with the model or without
  ([how that was measured](design.md#time-and-size)). When the sound itself is heard late,
  as over Bluetooth headphones, `--delay` moves the vibration back to it.
- What a game does through the kernel can be watched, and that is what "a game comes first"
  goes by. A game or Steam that writes to a controller's raw channel itself cannot be
  watched.
- Coils that are fed over a vendor channel play either the stream or the game's rumble,
  never both. So the stream is switched off the moment a game rumbles, and the game keeps
  the coils for ten seconds after.

It hears the default output through `pw-record`, the recorder that comes with PipeWire, as a
passive stream: nothing arrives while nothing plays. The sound is reduced to a few numbers
in memory. Nothing is stored unless `--trace` asks for numbers (see below), nothing is sent
anywhere, and no microphone is opened. A
waveform for coils is only ever played to the controller's own sound card, with its other
channels silent.

How it stays safe:

- Sound that stopped arriving moves nothing. After 0.3 s without new sound the motors rest.
- No motor is driven above `--max`.
- A sound that stays fades within seconds, and a motor that averaged more than half drive
  over half a minute is turned down.
- The motors are switched off, triggers set free and coils given back when the sound ends,
  on Ctrl+C and SIGTERM, on an error, and when the controller stops answering. If the
  program is killed outright, the kernel ends its rumble; for everything else there is
  `pad-haptics rest`.

Every ten seconds a line goes to the journal: how much sound arrived, how loud it was, the
strongest drive of each motor, how often something was pressed, and how many commands the
controller answered.

### Beeps

A game warns the player with beeps: food that is about to burn, little health, time that
runs out. To every other rule here such a sound is music, since it is a note and it repeats,
and it is often softer than the music it plays over. `listen` knows it by how exact it is:

- one pitch, as loud and as long every time;
- switched on and off, where a bell, a string or a drum dies away;
- gone in between, where a tune plays its other notes;
- and back after the same time, within two hundredths of a second and six percent.

Four such beeps make a row, and from the fourth on each beep is a tap in the grips. Once
there is a row, the next beep is expected at its time, so music that is louder for a moment
does not hide it. The row ends when three beeps in a row stay away. Beeps last from 50 ms to
half a second and come at most a second and a half apart.

No model is needed for this, and it works whatever the music rule and the model say. In a
recording of a game, a warning that beeped once a second under the music was felt at every
beep from the sixth second on, and nothing else in two and a half minutes was taken for one.
In eleven minutes of music and speech nothing was. A warning that changes its pitch or does
not come evenly is not known as one.

### Naming kinds of sound

A small model can tell `listen` what kind of sound plays. It is optional, runs on your own
processor, and nothing it hears is stored or sent anywhere.

**Get it.** From the checkout, with or without the udev rule:

```sh
./install.sh --user-only --model
```

That fetches two files, 22 MB together, into `~/.local/share/pad-haptics/kinds`: the weights
of CED-Tiny and the names of its 527 kinds of sound. They come from the model's publishers
at one fixed version and are installed only if they match the sums in the script. The model
is under the Apache License 2.0 and is not part of this repository.

**Use it.** Nothing more is needed: `listen` uses the model when it is there. Its first
lines say which it is:

```text
kinds of sound: named by the model. Sounds known from before: 12. What it names is remembered in ~/.local/state/pad-haptics/sounds-named
```

```text
kinds of sound: no model is installed (./install.sh --model), so of the sounds that go on only plain noise is felt
```

**What it changes.** The model is strong evidence for one decision, whether a sound that
goes on may reach the grips:

| The model says | What happens |
|---|---|
| An effect is in the sound | Sounds that are only partly noise pass too, such as poured water or wind |
| No effect is in it | The way is closed: music and speech stay out from the first seconds |
| Nothing yet, or there is no model | Only plain noise passes, at half strength |

It never decides alone. Hits, the low end and [beeps](#beeps) are felt as before, and a note
that is held stays out whatever the model says.

**How it works.**

- About once a second it is given the last two seconds of what plays. One look takes 3.4 ms
  on one processor core, beside the loop that drives the motors. With the model `listen`
  holds 47 MiB of memory instead of 11, and takes about 3 percent of one core either way.
- There is an effect in the sound when a kind that is neither music, a voice nor a place
  scores 0.15 or more, whatever else plays.
- What was said of a sound is remembered with the sound's shape: how it is spread over
  twelve ranges of pitch, taken over half a second. A sound with a shape that was named the
  same way twice is believed at once, within half a second, and the model is then asked
  about it only now and then. What is said while one sound turns into another is not
  remembered.

**See what it says.** With `--trace` every answer is a line in the record of the run:

```text
an effect: Fire 0.80, music 0.30, voice 0.00
no effect: Vehicle 0.07, music 0.69, voice 0.00
```

The name is the kind of effect that scored highest, then its score, then the highest score
among the kinds of music and among the kinds of voice.

**Turn it off, forget, remove.**

| To | Do |
|---|---|
| Run once without the model and without what is remembered | `pad-haptics listen --no-kinds` |
| Forget the sounds that were named | Delete `~/.local/state/pad-haptics/sounds-named` |
| Remove the model | Delete `~/.local/share/pad-haptics/kinds`, or `./install.sh --uninstall` |

The sounds that were named are one line of numbers each, at most 256, and no sound can be
made from them. `--dry-run` uses the model without that file. With `--music` nothing is told
apart, so nothing is named.

**Limits.** The model was trained on recordings of the world, not on games. It takes some
laughter and crying for an effect, it finds an effect under loud music about half the time,
and it does not hear beeps under music, which is why those have a rule of their own.

### Why was that not felt?

`--trace` adds a line twenty times a second, about 15 MB an hour, while there is sound, a
finger on the controller or a motor running. It holds numbers only: never the sound itself,
and never which button it was.

| Name | What it says |
|---|---|
| `loud` | The loudest moment of all the sound as it arrived, in decibels under full scale (-99 is silence) |
| `boost` | By how many decibels the sound is turned up to bring the loudest moment lately to full scale. The levels below are after it |
| `low`, `low-kept` | The low end, which goes to the grips, and what was left of it once music and held notes were taken out |
| `high`, `high-kept` | Everything above 300 Hz, and the sudden starts in it, which are all that goes to the triggers |
| `music` | How sure it is that music plays, in percent |
| `noise`, `texture` | How much of the sound above the low end is noise, in percent, and the level of what went on to the grips as a sound that goes on or as a beep |
| `beeps` | 100 while a beep of an even row sounded, 0 otherwise |
| `signal-…` | The strength of each of the four places, 0 to 100, before presses and the game have their say |
| `pressed`, `busy`, `answer` | Whether something went down, whether something is held or moved, and the percent of the signal that is let through because of it |
| `game` | Whether the game vibrates the controller itself |
| the motors by name | What each motor was told, in percent |
| `effect`, `known` | With the model: 1 when an effect is believed to be in the sound, -1 when none is, 0 when that is not known, and whether it is believed because the sound was heard before |

With the model, each of its answers is a line of its own: whether it found an effect, the
kind of effect that scored highest, and the highest score among music and among voices.

To read it: find the time of the sound in question, then follow the line from left to right.
A sound that is loud in `high` and near -99 in `high-kept` went on without a sudden start,
such as a hiss. If `texture` is near -99 too, it was not noise enough: look at `noise`, and
at what the model said in the lines around it. One with `answer` at 0 came while nothing
was touched for a while.

## A virtual controller

Some games do more for one kind of controller than for any other: they tell each trigger what
to do. `pad-haptics stand-in` puts a controller of that kind beside the connected one, in
software only. Buttons, sticks and triggers of the real controller are passed on to it, and
what a game asks of it is played on the motors the real controller has:

- its rumble on the two grip motors, as it is;
- what a trigger is told on the motor in that trigger, where the controller has one this
  program can reach: a trigger that is to shake shakes, a trigger that is to give way like
  the trigger of a weapon ticks once at that point, a trigger that is to push back ticks
  where the push begins.

```text
pad-haptics stand-in                 until Ctrl+C
pad-haptics stand-in -- COMMAND      for as long as COMMAND runs
pad-haptics stand-in --bluetooth     say it is connected by Bluetooth
pad-haptics stand-in --swap-upper    swap the two upper face buttons
pad-haptics stand-in --max 60        no motor above 60 percent
```

What to know before trying it:

- **It is experimental.** Whether a game accepts it depends on the kernel's driver, SDL,
  Steam and Proton.
- It needs `./install.sh --stand-in` (see above).
- Which controller it stands in for, and why that one, is in [controllers and protocols](controllers.md).
- Today it adds something only for a controller with motors in its triggers that this
  program can reach. For any other controller it passes the rumble on and nothing more.
- A game's waveforms for coils do not arrive. Games play those to the controller's sound
  card, and a stand-in made this way has none.
- The game has to see the stand-in and not the real controller. With a command, the command
  is told to pass the real one over (`SDL_GAMECONTROLLER_IGNORE_DEVICES`); a game that does
  not use SDL sees both. Steam Input has to be off for the game, or Steam answers in the
  game's place.
- `--bluetooth` is for programs that pass over such a controller "on a cable" when they find
  no cable for it.
- The two upper face buttons are numbered by their letter in some drivers and by their place
  in others. The guess is by letter except for drivers known to go by place; `--swap-upper`
  turns a wrong guess around.
- A controller that falls asleep is waited for. The stand-in stays, at rest, and takes the
  controller up again when it is back.
- While it runs, programs that read the real controller through the kernel's input layer
  see nothing from it; its buttons and sticks are passed on to the stand-in inside this
  computer and neither stored nor sent anywhere. A program that reads the controller's raw
  channel still sees it.
- A level that a game set and then forgot is switched off after ten seconds without a word
  from the game.

## Back to how it was

`pad-haptics rest` puts every connected controller back to how it is without this program:
motors off, triggers free, coils given back to the game's rumble. Every command does that
itself on the way out. This one is for after a program that ended before it could: killed
outright, or a computer that crashed. Switching the controller off and on does it as well.
