//! `pad-haptics stand-in`: beside the connected controller there is a DualSense that is
//! not there, and what a program asks of that one is played on the motors the real
//! controller has.
//!
//! A game that knows the DualSense tells it more than it tells any other controller: besides
//! the rumble, what each trigger is to do. An Xbox-style controller is never told. With a
//! stand-in the game tells this program, and a controller with motors at its triggers plays
//! it there.
//!
//! What a stand-in is not told: the waveforms a game sends to the coils of a DualSense go to
//! its sound card, and a stand-in made this way has none.
//!
//! A stand-in has to pass on what the real controller's sticks, triggers and buttons say,
//! because the game hears nothing else. They go from the kernel to the kernel and nowhere
//! else: nothing of them is kept, written down or sent anywhere.

use std::io;
use std::os::fd::RawFd;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::mpsc;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use dualsense_proto::{self as ds, Asked, Controls, Effect, Link, button, zone};
use haptic_signal::{Place, Takes};

use crate::discover::{Pad, STAND_IN_PHYS, ff};
use crate::evdev::{Inputs, Said, code, scaled};
use crate::journal::Journal;
use crate::rig::{self, Actuator, KERNEL_ACTUATORS, KERNEL_GROUP, Rig};
use crate::uhid::{self, Device, Event, Identity};
use crate::ward::Ward;
use crate::{Args, stopping, told};

/// A DualSense on a cable says where its sticks are 250 times a second, and a game takes
/// its pace from that. A change is said at once, without waiting for the next turn.
const REPORT_EVERY: Duration = Duration::from_millis(4);
/// The motors are told a change no more often than this. A game may say a new rumble with
/// every picture it draws; a vendor channel is not made for that many words.
const APPLY_EVERY: Duration = Duration::from_millis(10);
/// A level that lasts is said again this often: the kernel ends a rumble by itself after a
/// while, and it is not known whether every vendor channel keeps one going.
const RENEW_EVERY: Duration = Duration::from_secs(1);
/// A motor that has run at one level for this long without a word from any program was
/// most likely left behind by a program that ended badly, and is switched off. Programs
/// that keep a rumble going say it again every two seconds or far more often. A real
/// DualSense has no such limit and shakes until it is told to stop.
const SILENCE_OFF: Duration = Duration::from_secs(10);
/// How often the real controller is looked after while its motors run, and how long it is
/// listened to each time: enough to take in what it answered.
const LOOK_AFTER: Duration = Duration::from_millis(100);
const LISTEN: Duration = Duration::from_millis(2);
/// How long the side that plays sleeps when nothing runs and nothing is asked.
const IDLE: Duration = Duration::from_secs(1);
/// How long the motor at a trigger runs for one moment of an effect: the trigger giving
/// way, or the finger meeting something that pushes back. Long enough for a small motor to
/// get going at all.
const TICK: Duration = Duration::from_millis(60);
/// How often a controller that went away is looked for.
const LOOK_FOR: Duration = Duration::from_secs(1);
/// What a stand-in says its version is, as a DualSense on a cable does.
const VERSION: u32 = 0x0100;

/// Drivers that number the two upper face buttons by where they sit, as the kernel's
/// documentation asks (Documentation/input/gamepad.rst): with them 0x133 is the upper one
/// and 0x134 the left one. Every other driver is taken to number them the way the driver
/// for Xbox controllers does, by the letter printed on such a controller, which makes
/// 0x133 the left one. Nothing a driver reports says which of the two it does, so their
/// names cannot be avoided; `--swap-upper` turns a wrong guess around.
const NUMBERS_BY_PLACE: [&str; 3] = ["playstation", "sony", "nintendo"];

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What the effect of a trigger is on a motor. A DualSense pushes back against the finger,
/// which a motor cannot do. What a motor can do is shake where the effect shakes, and tick
/// at the moment the finger would have felt the trigger change.
#[derive(Debug)]
struct Cue {
    effect: Effect,
    /// The stretch of its way the trigger was in when it was last looked at.
    was: Option<usize>,
    tick: f32,
    tick_until: Option<Instant>,
}

impl Cue {
    fn new() -> Cue {
        Cue { effect: Effect::Off, was: None, tick: 0.0, tick_until: None }
    }

    fn set(&mut self, effect: Effect) {
        if effect != self.effect {
            self.effect = effect;
            self.tick_until = None;
        }
    }

    fn ticking(&self, now: Instant) -> bool {
        self.tick_until.is_some_and(|until| now < until)
    }

    /// How hard the motor runs at `now` with the trigger at `reading`, 0 to 1.
    fn level(&mut self, reading: u8, now: Instant) -> f32 {
        let here = zone(reading);
        let was = self.was.replace(here);
        let strength = |steps: u8| f32::from(steps.min(8)) / 8.0;
        let mut steady = 0.0;
        let mut tick = None;
        match self.effect {
            Effect::Off | Effect::Other(_) => {}
            Effect::Vibration { zones, .. } => steady = strength(zones[here]),
            Effect::Feedback { zones } => {
                // The finger meets more push than a moment ago.
                if was.is_some_and(|was| here > was && zones[here] > zones[was]) {
                    tick = Some(strength(zones[here]));
                }
            }
            Effect::Weapon { end, strength: steps, .. } => {
                // The trigger gives way where the step ends.
                let end = usize::from(end);
                if was.is_some_and(|was| was < end && here >= end) {
                    tick = Some(strength(steps));
                }
            }
        }
        if let Some(tick) = tick {
            self.tick = tick;
            self.tick_until = Some(now + TICK);
        }
        steady.max(if self.ticking(now) { self.tick } else { 0.0 })
    }
}

/// What programs have asked of the stand-in and where the triggers stand: all that the side
/// that plays needs to know.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Wish {
    /// The heavy and the light motor, 0 to 255.
    rumble: (u8, u8),
    /// What the left and the right trigger are to do.
    effects: [Effect; 2],
    /// How far the triggers are pressed, while an effect depends on it.
    triggers: [u8; 2],
    /// Counts what programs said, so that the same words said again are noticed.
    said: u64,
}

impl Wish {
    const NONE: Wish = Wish { rumble: (0, 0), effects: [Effect::Off; 2], triggers: [0; 2], said: 0 };

    fn take(&mut self, asked: &Asked) {
        self.rumble = asked.rumble;
        if let Some(effect) = asked.left_trigger {
            self.effects[0] = effect;
        }
        if let Some(effect) = asked.right_trigger {
            self.effects[1] = effect;
        }
        self.said += 1;
    }

    /// Whether what a trigger is to do depends on where it stands.
    fn follows_triggers(&self) -> bool {
        self.effects.iter().any(|effect| !matches!(effect, Effect::Off | Effect::Other(_)))
    }
}

/// Which part of what a program asked for an actuator plays.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Part {
    /// The heavy motor of the rumble, and the light one.
    Heavy,
    Light,
    /// What is asked for at these places, the most of it.
    Places(&'static [Place]),
}

/// The actuators of a controller that a stand-in drives, with the part each plays: those of
/// the way with the most motors that take a strength. Coils are left out: what is asked of
/// a stand-in is a strength, never a waveform.
fn choose(actuators: &[Actuator]) -> Vec<(usize, Part)> {
    let mut groups: Vec<&str> = Vec::new();
    for actuator in actuators {
        if !groups.contains(&actuator.group) {
            groups.push(actuator.group);
        }
    }
    let size = |group: &str| actuators.iter().filter(|a| a.group == group).count();
    let best = groups
        .iter()
        .filter(|group| actuators.iter().filter(|a| a.group == **group).all(|a| a.takes == Takes::Strength))
        // The first of the largest: `max_by_key` would take the last.
        .fold(None::<&str>, |best, group| match best {
            Some(best) if size(best) >= size(group) => Some(best),
            _ => Some(group),
        });
    let Some(best) = best else {
        return Vec::new();
    };
    actuators
        .iter()
        .enumerate()
        .filter(|(_, a)| a.group == best)
        .map(|(index, a)| {
            // The kernel's pair is the rumble itself: its two motors are the two a program
            // asks for, one to one.
            let part = if a.group != KERNEL_GROUP {
                Part::Places(a.carries)
            } else if a.id == KERNEL_ACTUATORS[0].id {
                Part::Heavy
            } else {
                Part::Light
            };
            (index, part)
        })
        .collect()
}

/// Plays what programs ask of the stand-in on the real controller.
struct Player {
    rig: Box<dyn Rig>,
    parts: Vec<(usize, Part)>,
    /// How many actuators the controller has in all.
    count: usize,
    most: u8,
    cues: [Cue; 2],
    said: Option<u64>,
    /// What every actuator is wanted at, and since when without a word from a program.
    held: Vec<(u8, Instant)>,
    applied: Vec<u8>,
    applied_at: Option<Instant>,
    renewed: Instant,
    looked: Instant,
    /// Something runs or is about to, so the next look is soon.
    busy: bool,
    /// For the record: how often the motors were told something, and the most each ran.
    changes: u64,
    peaks: Vec<u8>,
}

impl Player {
    fn new(rig: Box<dyn Rig>, most: u8, now: Instant) -> Result<Player, String> {
        let actuators = rig.actuators();
        let parts = choose(&actuators);
        if parts.is_empty() {
            return Err(format!("{} has no motor that takes a strength", rig.title()));
        }
        Ok(Player {
            rig,
            parts,
            count: actuators.len(),
            most: most.min(100),
            cues: [Cue::new(), Cue::new()],
            said: None,
            held: vec![(0, now); actuators.len()],
            applied: vec![0; actuators.len()],
            applied_at: None,
            renewed: now,
            looked: now,
            busy: false,
            changes: 0,
            peaks: vec![0; actuators.len()],
        })
    }

    /// What it drives, in words.
    fn describe(&self) -> String {
        let actuators = self.rig.actuators();
        let names: Vec<&str> = self.parts.iter().map(|(index, _)| actuators[*index].id).collect();
        let group = self.parts.first().map_or("", |(index, _)| actuators[*index].group);
        let at_triggers = self.parts.iter().any(|(_, part)| {
            matches!(part, Part::Places(places)
                if places.iter().any(|place| matches!(place, Place::LeftTrigger | Place::RightTrigger)))
        });
        let triggers = if at_triggers {
            ""
        } else {
            "; no motor at a trigger can be reached, so what a game asks of the triggers is not played"
        };
        format!("{}, {group}: {}{triggers}", self.rig.title(), names.join(", "))
    }

    /// Bring the motors in line with `wish`. An error means that the controller is gone.
    fn step(&mut self, wish: &Wish, now: Instant) -> Result<(), String> {
        if self.said != Some(wish.said) {
            // A program spoke: everything that is asked for is meant.
            self.said = Some(wish.said);
            for held in &mut self.held {
                held.1 = now;
            }
        }
        for (cue, effect) in self.cues.iter_mut().zip(wish.effects) {
            cue.set(effect);
        }
        let heavy = f32::from(wish.rumble.0) / 255.0;
        let light = f32::from(wish.rumble.1) / 255.0;
        let at_trigger =
            [self.cues[0].level(wish.triggers[0], now), self.cues[1].level(wish.triggers[1], now)];
        let at = |place: &Place| match place {
            Place::LeftGrip => heavy,
            Place::RightGrip => light,
            Place::LeftTrigger => at_trigger[0],
            Place::RightTrigger => at_trigger[1],
        };
        let mut levels = vec![0u8; self.count];
        for (index, part) in &self.parts {
            let level = match part {
                Part::Heavy => heavy,
                Part::Light => light,
                Part::Places(places) => places.iter().map(at).fold(0.0, f32::max),
            };
            let wanted = (level * f32::from(self.most)).round() as u8;
            let held = &mut self.held[*index];
            if held.0 != wanted {
                *held = (wanted, now);
            }
            let left_behind = now.saturating_duration_since(held.1) >= SILENCE_OFF;
            levels[*index] = if left_behind { 0 } else { wanted };
        }
        if levels != self.applied
            && self.applied_at.is_none_or(|at| now.saturating_duration_since(at) >= APPLY_EVERY)
        {
            self.rig.apply(&levels)?;
            for (peak, level) in self.peaks.iter_mut().zip(&levels) {
                *peak = (*peak).max(*level);
            }
            self.applied.clone_from(&levels);
            self.applied_at = Some(now);
            self.renewed = now;
            self.changes += 1;
        } else if self.applied.iter().any(|level| *level > 0)
            && now.saturating_duration_since(self.renewed) >= RENEW_EVERY
        {
            self.rig.renew()?;
            self.renewed = now;
        }
        let ticking = self.cues.iter().any(|cue| cue.ticking(now));
        self.busy = ticking || levels != self.applied || self.applied.iter().any(|level| *level > 0);
        let look_every = if self.busy { LOOK_AFTER } else { IDLE };
        if now.saturating_duration_since(self.looked) >= look_every {
            self.looked = now;
            self.rig.poll(LISTEN)?;
        }
        Ok(())
    }

    /// Play what `shared` holds until it closes. `Some` when the controller went away.
    fn run(&mut self, shared: &Shared) -> Option<String> {
        let mut seen: Option<Wish> = None;
        loop {
            let rest = if self.busy { APPLY_EVERY } else { IDLE };
            let wish = {
                let state = lock(&shared.state);
                let (state, _) = shared
                    .changed
                    .wait_timeout_while(state, rest, |state| !state.closing && Some(state.wish) == seen)
                    .unwrap_or_else(PoisonError::into_inner);
                if state.closing {
                    return None;
                }
                state.wish
            };
            seen = Some(wish);
            if let Err(why) = self.step(&wish, Instant::now()) {
                return Some(why);
            }
        }
    }

    fn summary(&self) -> String {
        let actuators = self.rig.actuators();
        let peaks: Vec<String> = self
            .parts
            .iter()
            .map(|(index, _)| format!("{} up to {}", actuators[*index].id, self.peaks[*index]))
            .collect();
        format!("the motors were told {} times; {}", self.changes, peaks.join(", "))
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        self.rig.stop();
    }
}

/// What the side that hears and the side that plays share.
struct Shared {
    state: Mutex<State>,
    changed: Condvar,
}

struct State {
    wish: Wish,
    closing: bool,
    /// Why the side that plays gave up, when it did.
    failed: Option<String>,
    /// What it did, once it has ended.
    summary: String,
}

/// The side that plays, as the side that hears sees it.
trait Plays {
    fn wish(&mut self, wish: &Wish);
    /// Why it gave up, when the controller went away.
    fn failed(&mut self) -> Option<String>;
    /// Switch everything off and say what was done.
    fn finish(self: Box<Self>) -> String;
}

/// The side that plays on a thread of its own. A controller may take tens of milliseconds
/// to take one word, because its vendor channel wants a pause between two; the sticks and
/// buttons must not wait for that.
struct Motors {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

impl Motors {
    /// Start it with the controller `make` opens, which happens on the new thread. Gives
    /// what it drives, in words, beside itself.
    fn start(
        make: impl FnOnce() -> Result<Box<dyn Rig>, String> + Send + 'static,
        most: u8,
        wish: Wish,
    ) -> Result<(Motors, String), String> {
        let shared = Arc::new(Shared {
            state: Mutex::new(State { wish, closing: false, failed: None, summary: String::new() }),
            changed: Condvar::new(),
        });
        let (tell, told) = mpsc::sync_channel(1);
        let theirs = Arc::clone(&shared);
        let thread = thread::Builder::new()
            .name("motors".to_string())
            .spawn(move || {
                let mut player = match make().and_then(|rig| Player::new(rig, most, Instant::now())) {
                    Ok(player) => player,
                    Err(why) => {
                        let _ = tell.send(Err(why));
                        return;
                    }
                };
                let _ = tell.send(Ok(player.describe()));
                let failed = player.run(&theirs);
                let summary = player.summary();
                // The motors are off before anybody hears that this side has ended.
                drop(player);
                let mut state = lock(&theirs.state);
                state.failed = failed;
                state.summary = summary;
            })
            .map_err(|e| format!("cannot start a thread for the motors: {e}"))?;
        let mut motors = Motors { shared, thread: Some(thread) };
        match told.recv() {
            Ok(Ok(describe)) => Ok((motors, describe)),
            Ok(Err(why)) => {
                motors.close();
                Err(why)
            }
            Err(_) => Err("the thread for the motors ended at once".to_string()),
        }
    }

    fn close(&mut self) {
        lock(&self.shared.state).closing = true;
        self.shared.changed.notify_one();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Plays for Motors {
    fn wish(&mut self, wish: &Wish) {
        let mut state = lock(&self.shared.state);
        if state.wish != *wish {
            state.wish = *wish;
            drop(state);
            self.shared.changed.notify_one();
        }
    }

    fn failed(&mut self) -> Option<String> {
        if let Some(why) = lock(&self.shared.state).failed.clone() {
            return Some(why);
        }
        // A thread that ended without a word met something it was not made for.
        let ended = self.thread.as_ref().is_some_and(JoinHandle::is_finished);
        ended.then(|| "the side that plays the motors ended".to_string())
    }

    fn finish(mut self: Box<Self>) -> String {
        self.close();
        lock(&self.shared.state).summary.clone()
    }
}

impl Drop for Motors {
    fn drop(&mut self) {
        self.close();
    }
}

/// What a controller's own driver says about it, to whoever passes it on.
trait Source {
    /// What was said since the last call. An error means that the controller is gone.
    fn said(&mut self) -> io::Result<Vec<Said>>;
    /// Where an axis stands and its least and largest reading, if the controller has it.
    fn axis(&self, axis: u16) -> Option<(i32, i32, i32)>;
    fn keys_down(&self) -> io::Result<Vec<u16>>;
    /// What to wait on for it to say something, if there is such a thing.
    fn fd(&self) -> Option<RawFd> {
        None
    }
}

impl Source for Inputs {
    fn said(&mut self) -> io::Result<Vec<Said>> {
        Inputs::said(self)
    }

    fn axis(&self, axis: u16) -> Option<(i32, i32, i32)> {
        Inputs::axis(self, axis)
    }

    fn keys_down(&self) -> io::Result<Vec<u16>> {
        Inputs::keys_down(self)
    }

    fn fd(&self) -> Option<RawFd> {
        Some(Inputs::fd(self))
    }
}

/// Which axes of a controller are its sticks and its triggers, by what it has.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Layout {
    /// Left stick and right stick, across before along.
    sticks: [u16; 4],
    /// Left and right trigger, when they say how far they are pressed.
    triggers: Option<[u16; 2]>,
}

impl Layout {
    fn of(source: &dyn Source) -> Layout {
        let has = |axis: u16| source.axis(axis).is_some();
        let both = |pair: [u16; 2]| has(pair[0]) && has(pair[1]);
        const RX_RY: [u16; 2] = [code::ABS_RX, code::ABS_RY];
        const Z_RZ: [u16; 2] = [code::ABS_Z, code::ABS_RZ];
        // The right stick is on RX and RY where a controller has those. One that has not,
        // and has Z and RZ, follows the older custom of having it there; its triggers are
        // buttons then.
        let right = if !both(RX_RY) && both(Z_RZ) { Z_RZ } else { RX_RY };
        // The triggers are where the kernel's documentation puts them, else on Z and RZ,
        // where most drivers have them.
        const BY_THE_BOOK: [u16; 2] = [code::ABS_HAT2Y, code::ABS_HAT2X];
        let triggers = if both(BY_THE_BOOK) {
            Some(BY_THE_BOOK)
        } else if right != Z_RZ && both(Z_RZ) {
            Some(Z_RZ)
        } else {
            None
        };
        Layout { sticks: [code::ABS_X, code::ABS_Y, right[0], right[1]], triggers }
    }
}

/// What the real controller says, turned into what a DualSense would say.
#[derive(Debug)]
struct Bridge {
    /// The driver numbers the upper face buttons by where they sit.
    by_place: bool,
    layout: Layout,
    /// Least and largest reading of the four stick axes and of the two triggers.
    sticks: [Option<(i32, i32)>; 4],
    triggers: [Option<(i32, i32)>; 2],
    controls: Controls,
    /// The directional pad as an axis across and one along, and as four buttons: up, down,
    /// left, right. A controller has one or the other.
    hat: [i32; 2],
    arrows: [bool; 4],
    /// The triggers as buttons, for a controller that has no more than that.
    pulled: [bool; 2],
}

impl Bridge {
    /// Start from how the controller stands right now.
    fn new(by_place: bool, source: &dyn Source) -> io::Result<Bridge> {
        let layout = Layout::of(source);
        let mut bridge = Bridge {
            by_place,
            layout,
            sticks: [None; 4],
            triggers: [None; 2],
            controls: Controls::REST,
            hat: [0; 2],
            arrows: [false; 4],
            pulled: [false; 2],
        };
        for (at, axis) in layout.sticks.into_iter().enumerate() {
            if let Some((value, least, most)) = source.axis(axis) {
                bridge.sticks[at] = Some((least, most));
                bridge.take((code::ABS, axis, value));
            }
        }
        for (at, axis) in layout.triggers.into_iter().flatten().enumerate() {
            if let Some((value, least, most)) = source.axis(axis) {
                bridge.triggers[at] = Some((least, most));
                bridge.take((code::ABS, axis, value));
            }
        }
        for axis in [code::ABS_HAT0X, code::ABS_HAT0Y] {
            if let Some((value, ..)) = source.axis(axis) {
                bridge.take((code::ABS, axis, value));
            }
        }
        for key in source.keys_down()? {
            bridge.take((code::KEY, key, 1));
        }
        Ok(bridge)
    }

    /// The bit of a DualSense button for the number of a key, by where the button sits.
    fn button(&self, key: u16) -> Option<u32> {
        let (left, top) =
            if self.by_place { (code::BTN_WEST, code::BTN_NORTH) } else { (code::BTN_NORTH, code::BTN_WEST) };
        Some(match key {
            code::BTN_SOUTH => button::CROSS,
            code::BTN_EAST => button::CIRCLE,
            key if key == left => button::SQUARE,
            key if key == top => button::TRIANGLE,
            code::BTN_TL => button::L1,
            code::BTN_TR => button::R1,
            code::BTN_SELECT => button::CREATE,
            code::BTN_START => button::OPTIONS,
            code::BTN_MODE => button::PS,
            code::BTN_THUMBL => button::L3,
            code::BTN_THUMBR => button::R3,
            _ => return None,
        })
    }

    /// Take in one thing the controller said. Whether events were lost on the way, so
    /// that everything has to be asked for again.
    fn take(&mut self, (kind, which, value): Said) -> bool {
        match kind {
            code::SYN => return which == code::SYN_DROPPED,
            code::KEY => {
                let down = value != 0;
                if let Some(bit) = self.button(which) {
                    if down {
                        self.controls.buttons |= bit;
                    } else {
                        self.controls.buttons &= !bit;
                    }
                }
                match which {
                    code::BTN_TL2 => self.pulled[0] = down,
                    code::BTN_TR2 => self.pulled[1] = down,
                    code::BTN_DPAD_UP => self.arrows[0] = down,
                    code::BTN_DPAD_DOWN => self.arrows[1] = down,
                    code::BTN_DPAD_LEFT => self.arrows[2] = down,
                    code::BTN_DPAD_RIGHT => self.arrows[3] = down,
                    _ => {}
                }
            }
            code::ABS => {
                if let Some(at) = self.layout.sticks.iter().position(|axis| *axis == which)
                    && let Some((least, most)) = self.sticks[at]
                {
                    self.controls.sticks[at] = scaled(value, least, most);
                }
                if let Some(at) =
                    self.layout.triggers.and_then(|axes| axes.iter().position(|axis| *axis == which))
                    && let Some((least, most)) = self.triggers[at]
                {
                    self.controls.triggers[at] = scaled(value, least, most);
                }
                match which {
                    code::ABS_HAT0X => self.hat[0] = value.signum(),
                    code::ABS_HAT0Y => self.hat[1] = value.signum(),
                    _ => {}
                }
            }
            _ => {}
        }
        false
    }

    /// What a DualSense in the same state would report.
    fn controls(&self) -> Controls {
        let mut controls = self.controls;
        for (side, bit) in [button::L2, button::R2].into_iter().enumerate() {
            // A trigger that is only a button is all the way down when it is pressed.
            if self.triggers[side].is_none() && self.pulled[side] {
                controls.triggers[side] = u8::MAX;
            }
            if controls.triggers[side] > 0 || self.pulled[side] {
                controls.buttons |= bit;
            }
        }
        let across = self.hat[0] + i32::from(self.arrows[3]) - i32::from(self.arrows[2]);
        let along = self.hat[1] + i32::from(self.arrows[1]) - i32::from(self.arrows[0]);
        // Up is 0, and from there clockwise in eighths of a turn.
        controls.hat = match (across.signum(), along.signum()) {
            (0, -1) => Some(0),
            (1, -1) => Some(1),
            (1, 0) => Some(2),
            (1, 1) => Some(3),
            (0, 1) => Some(4),
            (-1, 1) => Some(5),
            (-1, 0) => Some(6),
            (-1, -1) => Some(7),
            _ => None,
        };
        controls
    }
}

/// The DualSense that is not there, as the kernel sees it.
struct StandIn<D: Device> {
    device: D,
    link: Link,
    address: [u8; 6],
    /// The kernel's driver has taken it on, so reports can be given.
    started: bool,
    born: Instant,
    reports: u32,
    asked: u64,
    answered: Vec<u8>,
    refused: Vec<u8>,
}

fn address_text(address: [u8; 6]) -> String {
    address.map(|byte| format!("{byte:02x}")).join(":")
}

impl<D: Device> StandIn<D> {
    fn create(mut device: D, link: Link, address: [u8; 6], now: Instant) -> Result<StandIn<D>, String> {
        let descriptor = ds::descriptor(link);
        let identity = Identity {
            name: ds::NAME,
            phys: STAND_IN_PHYS,
            uniq: &address_text(address),
            bus: link.bus(),
            vendor: ds::VENDOR,
            product: ds::DUALSENSE,
            version: VERSION,
            descriptor: &descriptor,
        };
        device
            .write(&uhid::create(&identity)?)
            .map_err(|e| format!("the kernel did not take the stand-in: {e}"))?;
        Ok(StandIn {
            device,
            link,
            address,
            started: false,
            born: now,
            reports: 0,
            asked: 0,
            answered: Vec::new(),
            refused: Vec::new(),
        })
    }

    /// Take in everything the kernel has to say right now and answer its questions. Gives
    /// what programs asked of the controller meanwhile, oldest first.
    fn hear(&mut self) -> io::Result<Vec<Asked>> {
        let mut asked = Vec::new();
        while let Some(event) = self.device.read()? {
            match uhid::read(&event) {
                Some(Event::Start) => self.started = true,
                Some(Event::Stop) => self.started = false,
                Some(Event::Output { data, .. }) => asked.extend(ds::asked(self.link, &data)),
                Some(Event::Get { request, report, kind }) => {
                    // The three things the kernel's driver asks a new controller. A stand-in
                    // has no firmware to update and no pairing to change, so every other
                    // question is one it cannot answer.
                    let answer = (kind == uhid::report::FEATURE)
                        .then(|| ds::feature(self.link, report, self.address))
                        .flatten();
                    let list = if answer.is_some() { &mut self.answered } else { &mut self.refused };
                    if !list.contains(&report) {
                        list.push(report);
                    }
                    self.device.write(&uhid::answer(request, answer.as_deref()))?;
                }
                Some(Event::Set { request, kind, data, .. }) => {
                    // An output report may come this way as well. Nothing else is taken.
                    let report =
                        (kind == uhid::report::OUTPUT).then(|| ds::asked(self.link, &data)).flatten();
                    asked.extend(report);
                    self.device.write(&uhid::taken(request, report.is_some()))?;
                }
                Some(Event::Open | Event::Close | Event::Other(_)) | None => {}
            }
        }
        self.asked += asked.len() as u64;
        Ok(asked)
    }

    /// Say where the sticks, triggers and buttons are. Nothing is said before the kernel's
    /// driver has taken the stand-in on: nobody would hear it.
    fn report(&mut self, controls: &Controls, now: Instant) -> io::Result<()> {
        if !self.started {
            return Ok(());
        }
        let micros = now.saturating_duration_since(self.born).as_micros() as u64;
        self.reports = self.reports.wrapping_add(1);
        self.device.write(&uhid::input(&ds::input(self.link, controls, self.reports, micros)))
    }
}

impl<D: Device> Drop for StandIn<D> {
    fn drop(&mut self) {
        let _ = self.device.write(&uhid::destroy());
    }
}

/// The real controller: what it says, and its motors.
struct Real {
    source: Box<dyn Source>,
    bridge: Bridge,
    motors: Box<dyn Plays>,
}

/// A stand-in at work: the real controller's sticks and buttons go to it, and what is asked
/// of it goes to the real controller's motors. When the real controller goes away, as a
/// wireless one does when it falls asleep, the stand-in stays and rests until it is back.
struct Session<D: Device> {
    stand_in: StandIn<D>,
    real: Option<Real>,
    wish: Wish,
    reported: Controls,
    next_report: Instant,
    /// Why the real controller went away, until somebody has been told.
    lost: Option<String>,
    /// What its motors did, of every time it was there.
    played: Vec<String>,
}

impl<D: Device> Session<D> {
    fn start(
        device: D,
        real: Real,
        link: Link,
        address: [u8; 6],
        now: Instant,
    ) -> Result<Session<D>, String> {
        let stand_in = StandIn::create(device, link, address, now)?;
        Ok(Session {
            stand_in,
            real: Some(real),
            wish: Wish::NONE,
            reported: Controls::REST,
            next_report: now,
            lost: None,
            played: Vec::new(),
        })
    }

    fn attached(&self) -> bool {
        self.real.is_some()
    }

    /// Go on with a controller that is back.
    fn attach(&mut self, real: Real) {
        self.real = Some(real);
    }

    fn fd(&self) -> Option<RawFd> {
        self.real.as_ref().and_then(|real| real.source.fd())
    }

    /// Do what is due at `now`. An error ends the stand-in: the kernel's side of it is gone.
    fn step(&mut self, now: Instant) -> Result<(), String> {
        if let Some(real) = &mut self.real {
            let gone = match real.source.said() {
                Ok(said) => {
                    let mut lost = false;
                    for event in said {
                        lost |= real.bridge.take(event);
                    }
                    // Events were lost: everything is asked for again.
                    let again = lost.then(|| Bridge::new(real.bridge.by_place, &*real.source));
                    match again {
                        Some(Ok(bridge)) => {
                            real.bridge = bridge;
                            None
                        }
                        Some(Err(e)) => Some(e.to_string()),
                        None => None,
                    }
                }
                Err(e) => Some(e.to_string()),
            };
            if let Some(why) = gone.or_else(|| real.motors.failed())
                && let Some(real) = self.real.take()
            {
                self.played.push(real.motors.finish());
                self.lost = Some(why);
            }
        }
        for asked in self.stand_in.hear().map_err(|e| format!("the stand-in is gone: {e}"))? {
            self.wish.take(&asked);
        }
        // With no controller behind it the stand-in rests: nothing is held down.
        let controls = self.real.as_ref().map_or(Controls::REST, |real| real.bridge.controls());
        // Where the triggers stand is only passed on while something depends on it, so the
        // side that plays is not woken by every pull.
        self.wish.triggers = if self.wish.follows_triggers() { controls.triggers } else { [0; 2] };
        if controls != self.reported || now >= self.next_report {
            self.stand_in.report(&controls, now).map_err(|e| format!("the stand-in is gone: {e}"))?;
            self.reported = controls;
            self.next_report = now + REPORT_EVERY;
        }
        if let Some(real) = &mut self.real {
            real.motors.wish(&self.wish);
        }
        Ok(())
    }

    /// End it and say what was done.
    fn finish(mut self) -> String {
        if let Some(real) = self.real.take() {
            self.played.push(real.motors.finish());
        }
        format!(
            "{} reports given, {} taken; the kernel was answered {:02x?} and refused {:02x?}; {}",
            self.stand_in.reports,
            self.stand_in.asked,
            self.stand_in.answered,
            self.stand_in.refused,
            self.played.join("; ")
        )
    }
}

/// An address that no controller has: marked as one that was made up, and made from where
/// the real controller sits, so the same controller gives the same stand-in every time.
fn address_for(key: &Path) -> [u8; 6] {
    // FNV-1a, 64 bits: small, and good enough to tell a handful of controllers apart.
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in key.as_os_str().as_encoded_bytes() {
        hash = (hash ^ u64::from(*byte)).wrapping_mul(0x0000_0100_0000_01b3);
    }
    let bytes = hash.to_le_bytes();
    // The second bit of the first byte says "not given out by a maker".
    [0x02, bytes[0], bytes[1], bytes[2], bytes[3], bytes[4]]
}

/// What the kernel says about the input device behind `node`.
fn input_dir(node: &Path) -> Option<PathBuf> {
    Some(Path::new("/sys/class/input").join(node.file_name()?).join("device"))
}

/// Whether the two upper face buttons of a controller are numbered by where they sit and
/// not by their letter. That is so for the drivers of [`NUMBERS_BY_PLACE`]. `swap` is the
/// word of whoever holds a controller for which that guess is wrong.
fn upper_by_place(driver: Option<&str>, swap: bool) -> bool {
    driver.is_some_and(|driver| NUMBERS_BY_PLACE.contains(&driver)) != swap
}

/// The name of the driver that makes the input device `node`.
fn driver_of(node: &Path) -> Option<String> {
    let driver = std::fs::canonicalize(input_dir(node)?.join("device/driver")).ok()?;
    Some(driver.file_name()?.to_str()?.to_string())
}

/// Vendor and product of the input device `node`, as the kernel shows them.
fn ids_of(node: &Path) -> Option<(u16, u16)> {
    let read = |name: &str| {
        let text = std::fs::read_to_string(input_dir(node)?.join("id").join(name)).ok()?;
        u16::from_str_radix(text.trim(), 16).ok()
    };
    Some((read("vendor")?, read("product")?))
}

/// The variable by which programs built on SDL, Wine's controller support among them, are
/// told which controllers to pass over. With the real controller on it, a game sees the
/// stand-in only and not the same controller twice.
const PASS_OVER: &str = "SDL_GAMECONTROLLER_IGNORE_DEVICES";

/// `PASS_OVER` with the controller added to what it holds already.
fn pass_over(held: Option<String>, (vendor, product): (u16, u16)) -> (String, String) {
    let own = format!("0x{vendor:04x}/0x{product:04x}");
    let value = match held.filter(|held| !held.trim().is_empty()) {
        Some(held) => format!("{held},{own}"),
        None => own,
    };
    (PASS_OVER.to_string(), value)
}

/// Wait until one of `fds` has something to read, or until `until`.
fn wait(fds: &[RawFd], until: Instant) {
    let mut waits: Vec<libc::pollfd> =
        fds.iter().map(|fd| libc::pollfd { fd: *fd, events: libc::POLLIN, revents: 0 }).collect();
    let left = until.saturating_duration_since(Instant::now());
    let ms = left.as_micros().div_ceil(1_000).min(1_000) as libc::c_int;
    // SAFETY: `waits` holds valid entries and stays alive for the call. A signal ends the
    // wait early, which is what is wanted: the caller looks at the stop flag next.
    unsafe { libc::poll(waits.as_mut_ptr(), waits.len() as libc::nfds_t, ms) };
}

const NO_ACCESS: &str = "\
A stand-in is made through /dev/uhid, which only root may open on this computer.
A udev rule opens it to the person at the seat: ./install.sh --stand-in
It lets your programs make HID devices of any kind, as /dev/uinput lets them make input
devices. docs/guide.md says what that means.";

fn tell(beside: bool, text: &str) {
    if beside {
        eprintln!("pad-haptics: {text}");
    } else {
        println!("{text}");
    }
}

/// Which controller a stand-in stands in front of, and how.
struct Which {
    /// What the person asked for by name.
    wanted: Option<String>,
    /// The name of the controller that was found, to find the same one again.
    name: Option<String>,
    swap_upper: bool,
    most: u8,
    journal: Journal,
}

/// The one controller that is meant.
fn find(which: &Which) -> Result<Pad, String> {
    let mut pads = rig::pads(which.wanted.as_deref());
    if let Some(name) = &which.name {
        pads.retain(|pad| &pad.name == name);
    }
    if pads.len() > 1 {
        let names: Vec<&str> = pads.iter().map(|pad| pad.name.as_str()).collect();
        return Err(format!("several controllers are connected, pick one with --pad: {}", names.join(", ")));
    }
    pads.pop().ok_or_else(|| {
        "no game controller found (a wireless one only shows up while it is awake)".to_string()
    })
}

/// The real controller, opened, with what it drives in words and the numbers it goes by.
struct Opened {
    real: Real,
    describe: String,
    ids: Option<(u16, u16)>,
}

fn open_real(pad: &Pad, which: &Which, wish: Wish) -> Result<Opened, String> {
    if pad.channels.iter().any(|c| c.id.is_some_and(|id| ds::is_dualsense(id.vendor, id.product))) {
        return Err(format!("{} is a DualSense itself and needs no stand-in", pad.name));
    }
    // The device with the rumble is the one with the sticks and buttons.
    let Some(node) = pad.ff.iter().find(|f| f.caps.has(ff::RUMBLE)).map(|f| f.node.clone()) else {
        return Err(format!("{} shows no device with sticks and rumble", pad.name));
    };
    let cannot = |what: &str, e: io::Error| format!("cannot {what} {}: {e}", node.display());
    let inputs = Inputs::open(&node).map_err(|e| cannot("open", e))?;
    // The kernel's sign for a game controller whose buttons are numbered by what they are
    // is that it has the lower face button. Without it nothing says which button is which.
    if !inputs.keys_there().map_err(|e| cannot("ask", e))?.contains(&code::BTN_SOUTH) {
        return Err(format!(
            "{} does not say which of its buttons is which, so a stand-in cannot pass them on",
            pad.name
        ));
    }
    // From here on other programs hear the controller through the stand-in only.
    inputs.keep_to_self().map_err(|e| match e.raw_os_error() {
        Some(libc::EBUSY) => {
            format!("{} is held by another program; is a stand-in running already?", pad.name)
        }
        _ => cannot("keep to this program", e),
    })?;
    let by_place = upper_by_place(driver_of(&node).as_deref(), which.swap_upper);
    let bridge = Bridge::new(by_place, &inputs).map_err(|e| cannot("read", e))?;
    let (theirs, journal) = (pad.clone(), which.journal.clone());
    let (motors, describe) = Motors::start(move || rig::open_pad(&theirs, &journal), which.most, wish)?;
    Ok(Opened {
        real: Real { source: Box::new(inputs), bridge, motors: Box::new(motors) },
        describe,
        ids: ids_of(&node),
    })
}

/// A stand-in that runs, with what the loop around it needs.
struct Running {
    session: Session<uhid::Node>,
    /// What the kernel's side is waited on.
    fd: RawFd,
    describe: String,
    ids: Option<(u16, u16)>,
}

fn start(which: &mut Which, link: Link) -> Result<Running, String> {
    let pad = find(which)?;
    // The kernel's side first: without it the controller is not touched at all.
    let device = uhid::Node::open().map_err(|e| match e.kind() {
        io::ErrorKind::PermissionDenied => NO_ACCESS.to_string(),
        _ => format!("cannot open {}: {e}", uhid::NODE),
    })?;
    let fd = device.fd();
    let opened = open_real(&pad, which, Wish::NONE)?;
    which.name = Some(pad.name.clone());
    let session = Session::start(device, opened.real, link, address_for(&pad.key), Instant::now())?;
    Ok(Running { session, fd, describe: opened.describe, ids: opened.ids })
}

/// `pad-haptics stand-in`.
pub fn run(mut args: Args) -> Result<ExitCode, String> {
    let command = args.after_dashes();
    let wanted = args.text("--pad")?;
    let most = args.number::<u8>("--max")?.unwrap_or(100);
    let link = if args.flag("--bluetooth") { Link::Bluetooth } else { Link::Usb };
    let swap_upper = args.flag("--swap-upper");
    args.finish()?;
    if !(10..=100).contains(&most) {
        return Err("--max is 10 to 100 percent".to_string());
    }
    let beside = command.is_some();
    let mut journal = Journal::create("stand-in");
    let mut which = Which { wanted, name: None, swap_upper, most, journal: journal.clone() };
    let running = start(&mut which, link);

    // The command comes first: whatever goes wrong with the stand-in, it runs.
    let set: Vec<(String, String)> = match &running {
        Ok(Running { ids: Some(ids), .. }) => vec![pass_over(std::env::var(PASS_OVER).ok(), *ids)],
        _ => Vec::new(),
    };
    let mut ward = command.as_deref().map(|command| Ward::start(command, &set)).transpose()?;
    let mut running = match running {
        Ok(running) => running,
        Err(why) => {
            let Some(ward) = ward else {
                return Err(why);
            };
            tell(true, &format!("{why}\nThe command goes on without a stand-in."));
            return Ok(ward.see_out(told));
        }
    };

    let name = which.name.clone().unwrap_or_default();
    tell(beside, &format!("a DualSense stands in for {}", running.describe));
    journal.note("stand-in", &running.describe);
    if let Some(path) = journal.path() {
        tell(beside, &format!("journal: {}", path.display()));
    }
    if !beside {
        tell(false, "Ctrl+C ends it. A game has to be started after this, with Steam Input off for it.");
    }
    let started = Instant::now();
    let mut look_at = started;
    let outcome = loop {
        if stopping() || ward.as_mut().is_some_and(|ward| ward.has_ended()) {
            break Ok(());
        }
        let now = Instant::now();
        if let Some(why) = running.session.lost.take() {
            let line = format!("{name} is gone ({why}). The stand-in rests until it is back.");
            journal.note("gone", &line);
            tell(beside, &line);
            look_at = now + LOOK_FOR;
        }
        if !running.session.attached() && now >= look_at {
            look_at = now + LOOK_FOR;
            // What programs asked for while it was away is what it goes on with.
            let back = find(&which).and_then(|pad| open_real(&pad, &which, running.session.wish));
            if let Ok(opened) = back {
                running.session.attach(opened.real);
                journal.note("back", &opened.describe);
                tell(beside, &format!("{name} is back"));
            }
        }
        if let Err(why) = running.session.step(now) {
            break Err(why);
        }
        let fds = [Some(running.fd), running.session.fd()];
        wait(&fds.into_iter().flatten().collect::<Vec<_>>(), running.session.next_report);
    };
    // The motors are switched off and the stand-in is taken away before the command is
    // waited for.
    let line = format!("after {:.0} s: {}", started.elapsed().as_secs_f64(), running.session.finish());
    journal.note("end", &line);
    tell(beside, &line);
    match ward.take() {
        None => outcome.map(|()| ExitCode::SUCCESS),
        Some(ward) => {
            if let Err(why) = outcome {
                tell(true, &format!("{why}\nThe command goes on without a stand-in."));
            }
            Ok(ward.see_out(told))
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::VecDeque;
    use std::rc::Rc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use dualsense_proto::{Trigger, ZONES};

    use super::*;
    use crate::rig::Sensors;

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    fn shake(from: usize, amplitude: u8) -> Effect {
        let mut zones = [0; ZONES];
        zones[from..].fill(amplitude);
        Effect::Vibration { zones, hz: 40 }
    }

    fn push(from: usize, strength: u8) -> Effect {
        let mut zones = [0; ZONES];
        zones[from..].fill(strength);
        Effect::Feedback { zones }
    }

    fn step(start: u8, end: u8, strength: u8) -> Effect {
        Effect::Weapon { start, end, strength }
    }

    fn rumble(heavy: u8, light: u8) -> Asked {
        Asked { rumble: (heavy, light), left_trigger: None, right_trigger: None }
    }

    // ---- what a trigger's effect is on a motor

    #[test]
    fn a_trigger_that_shakes_runs_the_motor_where_the_game_put_the_shake() {
        let (mut cue, t) = (Cue::new(), Instant::now());
        assert_eq!(cue.level(255, t), 0.0, "no effect, no motor");
        cue.set(shake(5, 4));
        assert_eq!(cue.level(0, t), 0.0);
        assert_eq!(cue.level(127, t), 0.0, "just before the shake begins");
        assert_eq!(cue.level(128, t), 0.5);
        assert_eq!(cue.level(255, t), 0.5);
        cue.set(shake(0, 8));
        assert_eq!(cue.level(0, t), 1.0, "a shake at rest shakes at rest");
        // A strength beyond the scale is the most, not more.
        cue.set(shake(0, 200));
        assert_eq!(cue.level(0, t), 1.0);
        cue.set(Effect::Other(0xfc));
        assert_eq!(cue.level(255, t), 0.0, "a mode this project does not act on");
    }

    #[test]
    fn a_trigger_that_gives_way_ticks_once_when_it_is_pulled_through() {
        let (mut cue, t) = (Cue::new(), Instant::now());
        cue.set(step(2, 5, 4));
        assert_eq!(cue.level(0, t), 0.0);
        assert_eq!(cue.level(100, t + ms(1)), 0.0, "inside the step");
        assert_eq!(cue.level(140, t + ms(2)), 0.5, "through its end");
        assert_eq!(cue.level(255, t + ms(30)), 0.5, "the tick lasts");
        assert_eq!(cue.level(255, t + ms(2) + TICK), 0.0, "and ends, also with the trigger held");
        assert_eq!(cue.level(0, t + ms(100)), 0.0, "letting go is no tick");
        assert_eq!(cue.level(255, t + ms(110)), 0.5, "through again, in one go");
        // A trigger that is down already when it is first looked at was not pulled through.
        let mut held = Cue::new();
        held.set(step(2, 5, 8));
        assert_eq!(held.level(255, t), 0.0);
    }

    #[test]
    fn a_trigger_that_pushes_back_ticks_where_the_push_begins() {
        let (mut cue, t) = (Cue::new(), Instant::now());
        cue.set(push(4, 8));
        assert_eq!(cue.level(0, t), 0.0);
        assert_eq!(cue.level(90, t + ms(1)), 0.0, "nothing pushes here yet");
        assert_eq!(cue.level(110, t + ms(2)), 1.0, "the finger meets the push");
        assert_eq!(cue.level(200, t + ms(2) + TICK), 0.0, "further in it pushes no harder");
        assert_eq!(cue.level(0, t + ms(200)), 0.0);
        // A push that grows is met again where it grows.
        let mut zones = [0; ZONES];
        zones[3..6].fill(2);
        zones[6..].fill(6);
        cue.set(Effect::Feedback { zones });
        assert_eq!(cue.level(0, t + ms(300)), 0.0);
        assert_eq!(cue.level(100, t + ms(310)), 0.25);
        assert_eq!(cue.level(180, t + ms(400)), 0.75);
        // A push in the middle of the way is met on the way in and not on the way back.
        let mut zones = [0; ZONES];
        zones[3..6].fill(4);
        cue.set(Effect::Feedback { zones });
        assert_eq!(cue.level(255, t + ms(500)), 0.0, "pulled past it in one go");
        assert_eq!(cue.level(110, t + ms(600)), 0.0, "back into it");
        assert_eq!(cue.level(0, t + ms(700)), 0.0);
        assert_eq!(cue.level(110, t + ms(800)), 0.5, "and in again");
    }

    #[test]
    fn a_new_effect_ends_what_the_old_one_was_doing() {
        let (mut cue, t) = (Cue::new(), Instant::now());
        cue.set(step(2, 5, 8));
        cue.level(0, t);
        assert_eq!(cue.level(255, t + ms(1)), 1.0);
        cue.set(Effect::Off);
        assert_eq!(cue.level(255, t + ms(2)), 0.0);
        // The same effect said again does not.
        cue.set(step(2, 5, 8));
        cue.level(0, t + ms(3));
        assert_eq!(cue.level(255, t + ms(4)), 1.0);
        cue.set(step(2, 5, 8));
        assert_eq!(cue.level(255, t + ms(5)), 1.0);
    }

    #[test]
    fn what_a_program_asks_adds_up_to_one_wish() {
        let mut wish = Wish::NONE;
        assert!(!wish.follows_triggers());
        wish.take(&Asked { rumble: (9, 8), left_trigger: Some(shake(0, 1)), right_trigger: None });
        wish.take(&rumble(7, 6));
        assert_eq!(wish.rumble, (7, 6));
        assert_eq!(
            wish.effects,
            [shake(0, 1), Effect::Off],
            "a trigger that is not spoken of stays as it was"
        );
        assert_eq!(wish.said, 2);
        assert!(wish.follows_triggers());
        wish.take(&Asked {
            rumble: (0, 0),
            left_trigger: Some(Effect::Off),
            right_trigger: Some(Effect::Other(3)),
        });
        assert!(!wish.follows_triggers(), "nothing that is acted on depends on the triggers");
    }

    // ---- the side that plays

    const GROUP: &str = "Made-up channel";

    const fn motor(id: &'static str, carries: &'static [Place]) -> Actuator {
        Actuator { id, label: id, place: id, group: GROUP, carries, takes: Takes::Strength }
    }

    /// Four motors of its own and the kernel's pair beside them, as a controller with a
    /// vendor channel shows itself.
    fn four_and_the_pair() -> Vec<Actuator> {
        let mut all = vec![
            motor("lg", &[Place::LeftGrip]),
            motor("rg", &[Place::RightGrip]),
            motor("lt", &[Place::LeftTrigger]),
            motor("rt", &[Place::RightTrigger]),
        ];
        all.extend(KERNEL_ACTUATORS);
        all
    }

    type Log = Arc<Mutex<Vec<String>>>;

    struct FakeRig {
        actuators: Vec<Actuator>,
        log: Log,
        gone: Arc<AtomicBool>,
    }

    impl Rig for FakeRig {
        fn title(&self) -> String {
            "Made-up pad".to_string()
        }

        fn actuators(&self) -> Vec<Actuator> {
            self.actuators.clone()
        }

        fn apply(&mut self, levels: &[u8]) -> Result<(), String> {
            if self.gone.load(Ordering::SeqCst) {
                return Err("unplugged".to_string());
            }
            lock(&self.log).push(format!("apply {levels:?}"));
            Ok(())
        }

        fn renew(&mut self) -> Result<(), String> {
            lock(&self.log).push("renew".to_string());
            Ok(())
        }

        fn stop(&mut self) {
            lock(&self.log).push("stop".to_string());
        }

        fn poll(&mut self, _budget: Duration) -> Result<(), String> {
            if self.gone.load(Ordering::SeqCst) {
                return Err("unplugged".to_string());
            }
            Ok(())
        }

        fn facts(&self) -> Vec<(String, String)> {
            Vec::new()
        }

        fn sensors(&self) -> Option<Sensors> {
            None
        }
    }

    fn fake(actuators: Vec<Actuator>) -> (Box<dyn Rig>, Log, Arc<AtomicBool>) {
        let (log, gone) = (Log::default(), Arc::new(AtomicBool::new(false)));
        let rig = FakeRig { actuators, log: Arc::clone(&log), gone: Arc::clone(&gone) };
        (Box::new(rig), log, gone)
    }

    fn taken(log: &Log) -> Vec<String> {
        std::mem::take(&mut *lock(log))
    }

    #[test]
    fn on_the_kernels_pair_the_rumble_is_passed_on_one_to_one() {
        let (rig, log, _) = fake(KERNEL_ACTUATORS.to_vec());
        let t = Instant::now();
        let mut player = Player::new(rig, 100, t).unwrap();
        assert!(player.describe().contains("no motor at a trigger"), "{}", player.describe());
        // Nothing is asked: the motors are not told anything.
        player.step(&Wish::NONE, t).unwrap();
        assert!(taken(&log).is_empty());
        let mut wish = Wish::NONE;
        wish.take(&Asked { rumble: (255, 51), left_trigger: None, right_trigger: Some(shake(0, 8)) });
        wish.triggers = [0, 255];
        player.step(&wish, t + ms(20)).unwrap();
        assert_eq!(
            taken(&log),
            ["apply [100, 20]"],
            "the heavy motor and the light one, nothing of the trigger"
        );
        wish.take(&rumble(0, 0));
        player.step(&wish, t + ms(40)).unwrap();
        assert_eq!(taken(&log), ["apply [0, 0]"]);
        assert!(player.summary().contains("kernel-strong up to 100"), "{}", player.summary());
        drop(player);
        assert_eq!(taken(&log), ["stop"], "switched off on the way out");
    }

    #[test]
    fn with_motors_at_the_triggers_a_game_is_played_where_it_asks() {
        let (rig, log, _) = fake(four_and_the_pair());
        let t = Instant::now();
        let mut player = Player::new(rig, 100, t).unwrap();
        assert!(!player.describe().contains("no motor at a trigger"), "{}", player.describe());
        let mut wish = Wish::NONE;
        wish.take(&Asked { rumble: (255, 0), left_trigger: None, right_trigger: Some(shake(5, 4)) });
        wish.triggers = [0, 100];
        player.step(&wish, t).unwrap();
        assert_eq!(taken(&log), ["apply [100, 0, 0, 0, 0, 0]"], "the shake begins further in");
        wish.triggers = [255, 200];
        player.step(&wish, t + ms(10)).unwrap();
        assert_eq!(
            taken(&log),
            ["apply [100, 0, 0, 50, 0, 0]"],
            "the right trigger, and the kernel's pair stays out"
        );
        wish.take(&Asked {
            rumble: (0, 128),
            left_trigger: Some(shake(0, 8)),
            right_trigger: Some(Effect::Off),
        });
        player.step(&wish, t + ms(20)).unwrap();
        assert_eq!(taken(&log), ["apply [0, 50, 100, 0, 0, 0]"]);
    }

    #[test]
    fn the_most_a_motor_is_driven_can_be_set() {
        let (rig, log, _) = fake(four_and_the_pair());
        let t = Instant::now();
        let mut player = Player::new(rig, 40, t).unwrap();
        let mut wish = Wish::NONE;
        wish.take(&Asked { rumble: (255, 128), left_trigger: Some(shake(0, 8)), right_trigger: None });
        player.step(&wish, t).unwrap();
        assert_eq!(taken(&log), ["apply [40, 20, 40, 0, 0, 0]"]);
        // More than all there is cannot be asked for.
        let (rig, log, _) = fake(KERNEL_ACTUATORS.to_vec());
        let mut player = Player::new(rig, 250, t).unwrap();
        player.step(&wish, t).unwrap();
        assert_eq!(taken(&log), ["apply [100, 50]"]);
    }

    #[test]
    fn coils_are_left_out_and_a_controller_of_coils_alone_is_refused() {
        const fn coil(id: &'static str, place: Place) -> Actuator {
            let carries: &'static [Place] = match place {
                Place::LeftGrip => &[Place::LeftGrip],
                _ => &[Place::RightGrip],
            };
            Actuator { id, label: id, place: id, group: "Coils and more", carries, takes: Takes::Waveform }
        }
        // Three of one way, one of them a motor, and the kernel's pair: the way with the
        // coils is the larger one and is still not taken.
        let mut mixed = vec![coil("lc", Place::LeftGrip), coil("rc", Place::RightGrip)];
        mixed.push(Actuator { group: "Coils and more", ..motor("rt", &[Place::RightTrigger]) });
        mixed.extend(KERNEL_ACTUATORS);
        let (rig, log, _) = fake(mixed);
        let t = Instant::now();
        let mut player = Player::new(rig, 100, t).unwrap();
        let mut wish = Wish::NONE;
        wish.take(&Asked { rumble: (255, 255), left_trigger: None, right_trigger: Some(shake(0, 8)) });
        player.step(&wish, t).unwrap();
        assert_eq!(taken(&log), ["apply [0, 0, 0, 100, 100]"]);

        let (rig, _, _) = fake(vec![coil("lc", Place::LeftGrip), coil("rc", Place::RightGrip)]);
        let error = Player::new(rig, 100, t).map(|_| ()).unwrap_err();
        assert!(error.contains("no motor that takes a strength"), "{error}");
    }

    #[test]
    fn of_two_ways_with_as_many_motors_the_first_is_taken() {
        let own = [motor("lg", &[Place::LeftGrip]), motor("rg", &[Place::RightGrip])];
        let mut first_own = own.to_vec();
        first_own.extend(KERNEL_ACTUATORS);
        assert_eq!(
            choose(&first_own),
            [(0, Part::Places(&[Place::LeftGrip])), (1, Part::Places(&[Place::RightGrip]))]
        );
        let mut first_kernel = KERNEL_ACTUATORS.to_vec();
        first_kernel.extend(own);
        assert_eq!(choose(&first_kernel), [(0, Part::Heavy), (1, Part::Light)]);
        assert!(choose(&[]).is_empty());
    }

    #[test]
    fn the_motors_are_not_told_too_often_and_a_level_that_lasts_is_said_again() {
        let (rig, log, _) = fake(KERNEL_ACTUATORS.to_vec());
        let t = Instant::now();
        let mut player = Player::new(rig, 100, t).unwrap();
        let mut wish = Wish::NONE;
        wish.take(&rumble(255, 255));
        player.step(&wish, t).unwrap();
        assert_eq!(taken(&log), ["apply [100, 100]"]);
        // A game that says something new with every picture.
        wish.take(&rumble(128, 128));
        player.step(&wish, t + ms(3)).unwrap();
        assert!(taken(&log).is_empty(), "too soon after the last word");
        assert!(player.busy, "and the next look is soon");
        player.step(&wish, t + APPLY_EVERY).unwrap();
        assert_eq!(taken(&log), ["apply [50, 50]"]);
        player.step(&wish, t + ms(900)).unwrap();
        assert!(taken(&log).is_empty());
        player.step(&wish, t + APPLY_EVERY + RENEW_EVERY).unwrap();
        assert_eq!(taken(&log), ["renew"]);
        // With nothing running there is nothing to say again, and no hurry.
        wish.take(&rumble(0, 0));
        player.step(&wish, t + ms(2_000)).unwrap();
        assert_eq!(taken(&log), ["apply [0, 0]"]);
        assert!(!player.busy);
        player.step(&wish, t + ms(5_000)).unwrap();
        assert!(taken(&log).is_empty());
    }

    #[test]
    fn a_level_nobody_speaks_of_any_more_is_switched_off_and_a_trigger_still_ticks() {
        let (rig, log, _) = fake(four_and_the_pair());
        let t = Instant::now();
        let mut player = Player::new(rig, 100, t).unwrap();
        let mut wish = Wish::NONE;
        let asked = Asked { rumble: (255, 0), left_trigger: None, right_trigger: Some(step(2, 5, 8)) };
        wish.take(&asked);
        player.step(&wish, t).unwrap();
        assert_eq!(taken(&log), ["apply [100, 0, 0, 0, 0, 0]"]);
        player.step(&wish, t + SILENCE_OFF - ms(1)).unwrap();
        assert_eq!(taken(&log), ["renew"], "still meant");
        player.step(&wish, t + SILENCE_OFF).unwrap();
        assert_eq!(taken(&log), ["apply [0, 0, 0, 0, 0, 0]"], "whoever asked for it is not heard of");
        // The effect of the trigger was set once and is used long after.
        wish.triggers = [0, 255];
        player.step(&wish, t + ms(60_000)).unwrap();
        assert_eq!(taken(&log), ["apply [0, 0, 0, 100, 0, 0]"], "the tick plays and the rumble stays off");
        player.step(&wish, t + ms(60_000) + TICK).unwrap();
        assert_eq!(taken(&log), ["apply [0, 0, 0, 0, 0, 0]"]);
        // The same words again: the rumble is meant after all.
        wish.take(&asked);
        player.step(&wish, t + ms(61_000)).unwrap();
        assert_eq!(taken(&log), ["apply [100, 0, 0, 0, 0, 0]"]);
        // A level that changes is spoken of by whoever changes it.
        wish.take(&rumble(128, 0));
        player.step(&wish, t + ms(70_000)).unwrap();
        assert_eq!(taken(&log), ["apply [50, 0, 0, 0, 0, 0]"]);
        player.step(&wish, t + ms(79_999)).unwrap();
        assert_eq!(taken(&log), ["renew"]);
    }

    #[test]
    fn a_controller_that_is_gone_ends_the_playing() {
        let (rig, log, gone) = fake(KERNEL_ACTUATORS.to_vec());
        let t = Instant::now();
        let mut player = Player::new(rig, 100, t).unwrap();
        let mut wish = Wish::NONE;
        wish.take(&rumble(255, 255));
        gone.store(true, Ordering::SeqCst);
        assert_eq!(player.step(&wish, t), Err("unplugged".to_string()));
        // Also when nothing is asked of it: it is looked after now and then.
        let (rig, _, gone) = fake(KERNEL_ACTUATORS.to_vec());
        let mut player = Player::new(rig, 100, t).unwrap();
        player.step(&Wish::NONE, t + ms(999)).unwrap();
        gone.store(true, Ordering::SeqCst);
        assert_eq!(player.step(&Wish::NONE, t + IDLE), Err("unplugged".to_string()));
        assert!(taken(&log).is_empty());
    }

    fn wait_for(mut what: impl FnMut() -> bool) -> bool {
        let end = Instant::now() + Duration::from_secs(10);
        while Instant::now() < end {
            if what() {
                return true;
            }
            thread::sleep(ms(2));
        }
        false
    }

    #[test]
    fn what_is_asked_reaches_the_motors_on_a_thread_of_their_own() {
        let (log, gone) = (Log::default(), Arc::new(AtomicBool::new(false)));
        let (theirs, flag) = (Arc::clone(&log), Arc::clone(&gone));
        let make = move || {
            Ok(Box::new(FakeRig { actuators: KERNEL_ACTUATORS.to_vec(), log: theirs, gone: flag })
                as Box<dyn Rig>)
        };
        let (mut motors, describe) = Motors::start(make, 100, Wish::NONE).unwrap();
        assert!(describe.starts_with("Made-up pad"), "{describe}");
        let mut wish = Wish::NONE;
        wish.take(&rumble(255, 255));
        motors.wish(&wish);
        assert!(wait_for(|| lock(&log).contains(&"apply [100, 100]".to_string())));
        wish.take(&rumble(0, 0));
        motors.wish(&wish);
        assert!(wait_for(|| lock(&log).contains(&"apply [0, 0]".to_string())));
        assert_eq!(motors.failed(), None);
        let summary = Box::new(motors).finish();
        assert!(summary.contains("told 2 times"), "{summary}");
        assert_eq!(lock(&log).last().map(String::as_str), Some("stop"), "off when it ends");
    }

    #[test]
    fn a_controller_that_comes_back_goes_on_with_what_was_asked_meanwhile() {
        let log = Log::default();
        let theirs = Arc::clone(&log);
        let make = move || {
            let gone = Arc::new(AtomicBool::new(false));
            Ok(Box::new(FakeRig { actuators: KERNEL_ACTUATORS.to_vec(), log: theirs, gone }) as Box<dyn Rig>)
        };
        let mut wish = Wish::NONE;
        wish.take(&rumble(51, 0));
        let (motors, _) = Motors::start(make, 100, wish).unwrap();
        assert!(wait_for(|| lock(&log).contains(&"apply [20, 0]".to_string())), "without another word");
        drop(motors);
        assert_eq!(lock(&log).last().map(String::as_str), Some("stop"));
    }

    #[test]
    fn a_controller_that_cannot_be_opened_or_goes_away_is_said() {
        let outcome = Motors::start(|| Err("no such channel".to_string()), 100, Wish::NONE);
        assert_eq!(outcome.err().as_deref(), Some("no such channel"));

        let (log, gone) = (Log::default(), Arc::new(AtomicBool::new(false)));
        let (theirs, flag) = (Arc::clone(&log), Arc::clone(&gone));
        let make = move || {
            Ok(Box::new(FakeRig { actuators: KERNEL_ACTUATORS.to_vec(), log: theirs, gone: flag })
                as Box<dyn Rig>)
        };
        let (mut motors, _) = Motors::start(make, 100, Wish::NONE).unwrap();
        assert_eq!(motors.failed(), None);
        gone.store(true, Ordering::SeqCst);
        let mut wish = Wish::NONE;
        wish.take(&rumble(255, 255));
        motors.wish(&wish);
        assert!(wait_for(|| motors.failed().is_some()));
        assert_eq!(motors.failed().as_deref(), Some("unplugged"));
        assert_eq!(lock(&log).last().map(String::as_str), Some("stop"), "told to stop all the same");
    }

    // ---- what the real controller says

    #[derive(Default)]
    struct PadState {
        said: VecDeque<Vec<Said>>,
        axes: Vec<(u16, (i32, i32, i32))>,
        down: Vec<u16>,
        gone: bool,
    }

    #[derive(Clone, Default)]
    struct FakePad(Rc<RefCell<PadState>>);

    impl FakePad {
        fn says(&self, said: &[Said]) {
            self.0.borrow_mut().said.push_back(said.to_vec());
        }
    }

    impl Source for FakePad {
        fn said(&mut self) -> io::Result<Vec<Said>> {
            let mut state = self.0.borrow_mut();
            if state.gone {
                return Err(io::Error::other("no such device"));
            }
            Ok(state.said.pop_front().unwrap_or_default())
        }

        fn axis(&self, axis: u16) -> Option<(i32, i32, i32)> {
            self.0.borrow().axes.iter().find(|(known, _)| *known == axis).map(|(_, stands)| *stands)
        }

        fn keys_down(&self) -> io::Result<Vec<u16>> {
            Ok(self.0.borrow().down.clone())
        }
    }

    const STICK: (i32, i32, i32) = (0, -32_768, 32_767);

    /// A controller as the driver for Xbox controllers shows it: sticks on X, Y, RX and RY,
    /// triggers on Z and RZ, the directional pad as a hat.
    fn xbox_like() -> FakePad {
        let pad = FakePad::default();
        pad.0.borrow_mut().axes = vec![
            (code::ABS_X, STICK),
            (code::ABS_Y, STICK),
            (code::ABS_RX, STICK),
            (code::ABS_RY, STICK),
            (code::ABS_Z, (0, 0, 1_023)),
            (code::ABS_RZ, (0, 0, 1_023)),
            (code::ABS_HAT0X, (0, -1, 1)),
            (code::ABS_HAT0Y, (0, -1, 1)),
        ];
        pad
    }

    #[test]
    fn sticks_triggers_and_buttons_become_those_of_a_dualsense() {
        let pad = xbox_like();
        let mut bridge = Bridge::new(false, &pad).unwrap();
        assert_eq!(bridge.controls(), Controls::REST);
        for said in [
            (code::ABS, code::ABS_X, -32_768),
            (code::ABS, code::ABS_Y, 32_767),
            (code::ABS, code::ABS_RX, 32_767),
            (code::ABS, code::ABS_RY, -32_768),
            (code::ABS, code::ABS_Z, 1_023),
            (code::ABS, code::ABS_RZ, 511),
            (code::KEY, code::BTN_SOUTH, 1),
            (code::KEY, code::BTN_EAST, 1),
            (code::KEY, code::BTN_TL, 1),
            (code::KEY, code::BTN_TR, 1),
            (code::KEY, code::BTN_SELECT, 1),
            (code::KEY, code::BTN_START, 1),
            (code::KEY, code::BTN_MODE, 1),
            (code::KEY, code::BTN_THUMBL, 1),
            (code::KEY, code::BTN_THUMBR, 1),
            (code::ABS, code::ABS_HAT0X, 1),
            (code::ABS, code::ABS_HAT0Y, -1),
            (code::SYN, 0, 0),
        ] {
            assert!(!bridge.take(said));
        }
        let controls = bridge.controls();
        assert_eq!(controls.sticks, [0, 255, 255, 0]);
        assert_eq!(controls.triggers, [255, 127]);
        assert_eq!(controls.hat, Some(1), "up and to the right");
        let all = button::CROSS
            | button::CIRCLE
            | button::L1
            | button::R1
            | button::CREATE
            | button::OPTIONS
            | button::PS
            | button::L3
            | button::R3;
        assert_eq!(
            controls.buttons,
            all | button::L2 | button::R2,
            "a trigger that is pulled is also a button"
        );
        // Let go of everything.
        for said in [
            (code::ABS, code::ABS_Z, 0),
            (code::ABS, code::ABS_RZ, 0),
            (code::KEY, code::BTN_SOUTH, 0),
            (code::ABS, code::ABS_HAT0X, 0),
            (code::ABS, code::ABS_HAT0Y, 1),
        ] {
            bridge.take(said);
        }
        let controls = bridge.controls();
        assert_eq!(controls.triggers, [0, 0]);
        assert_eq!(controls.hat, Some(4), "down");
        assert_eq!(controls.buttons, all & !button::CROSS);
        // A driver that says both how far a trigger is pulled and that it is: how far counts.
        bridge.take((code::ABS, code::ABS_Z, 100));
        bridge.take((code::KEY, code::BTN_TL2, 1));
        assert_eq!(bridge.controls().triggers, [25, 0]);
        bridge.take((code::ABS, code::ABS_Z, 0));
        bridge.take((code::KEY, code::BTN_TL2, 0));
        // The eight ways of a directional pad, clockwise from up, and none.
        let ways = [(0, -1), (1, -1), (1, 0), (1, 1), (0, 1), (-1, 1), (-1, 0), (-1, -1)];
        for (eighth, (across, along)) in ways.into_iter().enumerate() {
            bridge.take((code::ABS, code::ABS_HAT0X, across));
            bridge.take((code::ABS, code::ABS_HAT0Y, along));
            assert_eq!(bridge.controls().hat, Some(eighth as u8));
        }
        bridge.take((code::ABS, code::ABS_HAT0X, 0));
        bridge.take((code::ABS, code::ABS_HAT0Y, 0));
        assert_eq!(bridge.controls().hat, None);
    }

    #[test]
    fn the_two_upper_face_buttons_go_by_the_letter_or_by_the_place() {
        let pad = xbox_like();
        // By the letter, as the driver for Xbox controllers numbers them: 0x133 is X, which
        // sits on the left.
        let mut by_letter = Bridge::new(false, &pad).unwrap();
        by_letter.take((code::KEY, 0x133, 1));
        assert_eq!(by_letter.controls().buttons, button::SQUARE);
        by_letter.take((code::KEY, 0x133, 0));
        by_letter.take((code::KEY, 0x134, 1));
        assert_eq!(by_letter.controls().buttons, button::TRIANGLE);
        // By the place: 0x133 is the upper one.
        let mut by_place = Bridge::new(true, &pad).unwrap();
        by_place.take((code::KEY, 0x133, 1));
        assert_eq!(by_place.controls().buttons, button::TRIANGLE);
        by_place.take((code::KEY, 0x134, 1));
        assert_eq!(by_place.controls().buttons, button::TRIANGLE | button::SQUARE);
    }

    #[test]
    fn the_driver_says_how_the_upper_buttons_are_numbered() {
        assert!(!upper_by_place(Some("xpad"), false));
        assert!(upper_by_place(Some("playstation"), false));
        assert!(upper_by_place(Some("nintendo"), false));
        // A driver nobody has heard of, and no driver at all: by the letter, as most do.
        assert!(!upper_by_place(Some("pad-of-tomorrow"), false));
        assert!(!upper_by_place(None, false));
        // Whoever holds the controller has the last word.
        assert!(upper_by_place(Some("xpad"), true));
        assert!(upper_by_place(None, true));
        assert!(!upper_by_place(Some("playstation"), true));
    }

    #[test]
    fn a_controller_is_read_by_the_axes_it_has() {
        // The older custom: the right stick on Z and RZ, triggers and directional pad as
        // buttons. One trigger is held while the stand-in starts.
        let pad = FakePad::default();
        let small = (128, 0, 255);
        pad.0.borrow_mut().axes =
            vec![(code::ABS_X, small), (code::ABS_Y, small), (code::ABS_Z, small), (code::ABS_RZ, small)];
        pad.0.borrow_mut().down = vec![code::BTN_TR2];
        let mut bridge = Bridge::new(true, &pad).unwrap();
        let sticks = [code::ABS_X, code::ABS_Y, code::ABS_Z, code::ABS_RZ];
        assert_eq!(bridge.layout, Layout { sticks, triggers: None });
        let controls = bridge.controls();
        assert_eq!((controls.sticks, controls.triggers), ([128; 4], [0, 255]));
        assert_eq!(controls.buttons, button::R2);
        for said in [
            (code::ABS, code::ABS_Z, 255),
            (code::KEY, code::BTN_TL2, 1),
            (code::KEY, code::BTN_TR2, 0),
            (code::KEY, code::BTN_DPAD_LEFT, 1),
            (code::KEY, code::BTN_DPAD_DOWN, 1),
        ] {
            bridge.take(said);
        }
        let controls = bridge.controls();
        assert_eq!((controls.sticks, controls.triggers), ([128, 128, 255, 128], [255, 0]));
        assert_eq!((controls.buttons, controls.hat), (button::L2, Some(5)));
        bridge.take((code::KEY, code::BTN_DPAD_LEFT, 0));
        bridge.take((code::KEY, code::BTN_DPAD_UP, 1));
        assert_eq!(bridge.controls().hat, None, "up and down at once point nowhere");
        bridge.take((code::KEY, code::BTN_DPAD_DOWN, 0));
        bridge.take((code::KEY, code::BTN_DPAD_RIGHT, 1));
        assert_eq!(bridge.controls().hat, Some(1));

        // By the kernel's book: the triggers on the third hat, left on its second axis.
        let pad = xbox_like();
        pad.0.borrow_mut().axes.extend([(code::ABS_HAT2X, (0, 0, 255)), (code::ABS_HAT2Y, (200, 0, 255))]);
        let mut bridge = Bridge::new(false, &pad).unwrap();
        assert_eq!(bridge.layout.triggers, Some([code::ABS_HAT2Y, code::ABS_HAT2X]));
        assert_eq!(bridge.layout.sticks[2..], [code::ABS_RX, code::ABS_RY]);
        assert_eq!(bridge.controls().triggers, [200, 0], "where it stands when the stand-in starts");
        bridge.take((code::ABS, code::ABS_HAT2X, 255));
        bridge.take((code::ABS, code::ABS_Z, 1_023));
        assert_eq!(bridge.controls().triggers, [200, 255]);

        // No sticks at all: everything rests.
        let bare = Bridge::new(false, &FakePad::default()).unwrap();
        assert_eq!(bare.controls(), Controls::REST);
    }

    // ---- the kernel's side

    #[derive(Default)]
    struct Kernel {
        says: VecDeque<Vec<u8>>,
        heard: Vec<Vec<u8>>,
        broken: bool,
    }

    #[derive(Clone, Default)]
    struct FakeNode(Rc<RefCell<Kernel>>);

    impl Device for FakeNode {
        fn write(&mut self, event: &[u8]) -> io::Result<()> {
            let mut kernel = self.0.borrow_mut();
            if kernel.broken {
                return Err(io::Error::other("no such device"));
            }
            kernel.heard.push(event.to_vec());
            Ok(())
        }

        fn read(&mut self) -> io::Result<Option<Vec<u8>>> {
            Ok(self.0.borrow_mut().says.pop_front())
        }
    }

    impl FakeNode {
        fn says(&self, event: Vec<u8>) {
            self.0.borrow_mut().says.push_back(event);
        }

        /// Every input report the stand-in gave.
        fn reports(&self) -> Vec<Vec<u8>> {
            self.0
                .borrow()
                .heard
                .iter()
                .filter(|event| kind(event) == 12)
                .map(|event| event[6..].to_vec())
                .collect()
        }

        /// Every answer the stand-in gave: the kind of event, the request, the error, the data.
        fn answers(&self) -> Vec<(u32, u32, u16, Vec<u8>)> {
            let heard = &self.0.borrow().heard;
            let short = |event: &[u8], at: usize| u16::from_le_bytes([event[at], event[at + 1]]);
            heard
                .iter()
                .filter(|event| matches!(kind(event), 10 | 14))
                .map(|event| {
                    let request = u32::from_le_bytes(event[4..8].try_into().unwrap());
                    let data = if kind(event) == 10 {
                        event[12..12 + usize::from(short(event, 10))].to_vec()
                    } else {
                        Vec::new()
                    };
                    (kind(event), request, short(event, 8), data)
                })
                .collect()
        }
    }

    fn kind(event: &[u8]) -> u32 {
        u32::from_le_bytes(event[..4].try_into().unwrap())
    }

    // What the kernel says, laid out as `linux/uhid.h` has it.
    fn kernel_says(kind: u32) -> Vec<u8> {
        let mut event = vec![0u8; uhid::EVENT_MOST];
        event[..4].copy_from_slice(&kind.to_le_bytes());
        event
    }

    const START: u32 = 2;
    const STOP: u32 = 3;

    fn output(data: &[u8]) -> Vec<u8> {
        let mut event = kernel_says(6);
        event[4..4 + data.len()].copy_from_slice(data);
        event[4100..4102].copy_from_slice(&(data.len() as u16).to_le_bytes());
        event[4102] = 1;
        event
    }

    fn get(request: u32, report: u8, kind: u8) -> Vec<u8> {
        let mut event = kernel_says(9);
        event[4..8].copy_from_slice(&request.to_le_bytes());
        event[8] = report;
        event[9] = kind;
        event
    }

    fn set(request: u32, report: u8, kind: u8, data: &[u8]) -> Vec<u8> {
        let mut event = kernel_says(13);
        event[4..8].copy_from_slice(&request.to_le_bytes());
        event[8] = report;
        event[9] = kind;
        event[10..12].copy_from_slice(&(data.len() as u16).to_le_bytes());
        event[12..12 + data.len()].copy_from_slice(data);
        event
    }

    /// A report as a program writes it to a DualSense on a cable to make it rumble.
    fn rumble_report(heavy: u8, light: u8) -> Vec<u8> {
        let mut report = vec![0u8; 48];
        report[0] = 0x02;
        report[1] = 0x03;
        report[3] = light;
        report[4] = heavy;
        report
    }

    #[test]
    fn a_stand_in_says_it_is_a_dualsense_and_is_taken_away_when_it_ends() {
        for (link, bus) in [(Link::Usb, 3u16), (Link::Bluetooth, 5)] {
            let node = FakeNode::default();
            let stand_in =
                StandIn::create(node.clone(), link, [2, 1, 0xab, 3, 4, 5], Instant::now()).unwrap();
            {
                let kernel = node.0.borrow();
                let made = &kernel.heard[0];
                assert_eq!(kind(made), 11);
                assert!(made[4..].starts_with(b"DualSense Wireless Controller\0"));
                assert!(made[132..].starts_with(STAND_IN_PHYS.as_bytes()), "it says whose it is");
                assert!(made[196..].starts_with(b"02:01:ab:03:04:05\0"));
                assert_eq!(made[262..264], bus.to_le_bytes());
                assert_eq!(made[264..268], 0x054cu32.to_le_bytes());
                assert_eq!(made[268..272], 0x0ce6u32.to_le_bytes());
                assert_eq!(made[280..], ds::descriptor(link));
                assert_eq!(kernel.heard.len(), 1);
            }
            drop(stand_in);
            assert_eq!(node.0.borrow().heard.last().map(|event| kind(event)), Some(1));
        }
    }

    #[test]
    fn the_three_questions_of_the_kernel_are_answered_and_every_other_is_refused() {
        for link in [Link::Usb, Link::Bluetooth] {
            let node = FakeNode::default();
            let address = [2, 9, 8, 7, 6, 5];
            let mut stand_in = StandIn::create(node.clone(), link, address, Instant::now()).unwrap();
            for event in [
                get(1, 0x09, 0),
                get(2, 0x20, 0),
                get(3, 0x05, 0),
                // A report of the firmware, a question of another kind, and reports a program
                // tries to set: a feature, and an output report that is none.
                get(4, 0xf5, 0),
                get(5, 0x09, 2),
                set(6, 0xf4, 0, &[0xf4, 1, 2]),
                set(7, 0x02, 1, &[0x02, 1]),
                // A feature that looks like a rumble report is still a feature.
                set(8, 0x02, 0, &rumble_report(9, 9)),
                // And the firmware once more: it is answered again and noted once.
                get(9, 0x20, 0),
            ] {
                node.says(event);
            }
            assert!(stand_in.hear().unwrap().is_empty());
            let answers = node.answers();
            let known = |id: u8| ds::feature(link, id, address).unwrap();
            assert_eq!(
                answers,
                [
                    (10, 1, 0, known(0x09)),
                    (10, 2, 0, known(0x20)),
                    (10, 3, 0, known(0x05)),
                    (10, 4, 5, Vec::new()),
                    (10, 5, 5, Vec::new()),
                    (14, 6, 5, Vec::new()),
                    (14, 7, 5, Vec::new()),
                    (14, 8, 5, Vec::new()),
                    (10, 9, 0, known(0x20)),
                ]
            );
            assert_eq!(answers[0].3[1..7], address);
            assert_eq!((answers[0].3.len(), answers[1].3.len(), answers[2].3.len()), (20, 64, 41));
            assert_eq!(stand_in.answered, [0x09, 0x20, 0x05]);
            assert_eq!(stand_in.refused, [0xf5, 0x09]);
        }
    }

    #[test]
    fn what_a_program_asks_is_heard_whichever_way_it_comes() {
        let node = FakeNode::default();
        let mut stand_in = StandIn::create(node.clone(), Link::Usb, [2; 6], Instant::now()).unwrap();
        // As the kernel's driver writes it, which is longer, and as another program does.
        let mut long = rumble_report(200, 100);
        long.resize(63, 0);
        node.says(output(&long));
        node.says(set(7, 0x02, 1, &rumble_report(1, 2)));
        // Something that is no report of a DualSense, and one for its triggers alone.
        node.says(output(&[0x05, 1, 2]));
        let pull = Trigger::Vibration { from: 3, amplitude: 8, hz: 30 };
        node.says(output(ds::triggers(Link::Usb, 0, None, Some(pull)).unwrap().bytes()));
        let asked = stand_in.hear().unwrap();
        assert_eq!(asked.iter().map(|asked| asked.rumble).collect::<Vec<_>>(), [(200, 100), (1, 2), (0, 0)]);
        assert_eq!(asked[2].left_trigger, None);
        assert!(matches!(asked[2].right_trigger, Some(Effect::Vibration { hz: 30, .. })));
        assert_eq!(node.answers(), [(14, 7, 0, Vec::new())], "the one that wanted an answer has it");
        assert_eq!(stand_in.asked, 3);
    }

    #[test]
    fn nothing_is_reported_before_the_kernel_has_taken_the_stand_in_on() {
        let node = FakeNode::default();
        let t = Instant::now();
        let mut stand_in = StandIn::create(node.clone(), Link::Usb, [2; 6], t).unwrap();
        stand_in.report(&Controls::REST, t).unwrap();
        assert!(node.reports().is_empty());
        node.says(kernel_says(START));
        stand_in.hear().unwrap();
        let controls = Controls { sticks: [1, 2, 3, 4], triggers: [5, 6], hat: Some(2), buttons: button::PS };
        stand_in.report(&controls, t + ms(8)).unwrap();
        stand_in.report(&controls, t + ms(12)).unwrap();
        assert_eq!(
            node.reports(),
            [ds::input(Link::Usb, &controls, 1, 8_000), ds::input(Link::Usb, &controls, 2, 12_000)],
            "numbered, and with the time since it was made"
        );
        node.says(kernel_says(STOP));
        stand_in.hear().unwrap();
        stand_in.report(&controls, t + ms(16)).unwrap();
        assert_eq!(node.reports().len(), 2);
    }

    // ---- both sides together

    type Wishes = Rc<RefCell<Vec<Wish>>>;
    type Failed = Rc<RefCell<Option<String>>>;

    struct FakeMotors(Wishes, Failed);

    impl Plays for FakeMotors {
        fn wish(&mut self, wish: &Wish) {
            let mut wishes = self.0.borrow_mut();
            if wishes.last() != Some(wish) {
                wishes.push(*wish);
            }
        }

        fn failed(&mut self) -> Option<String> {
            self.1.borrow().clone()
        }

        fn finish(self: Box<Self>) -> String {
            format!("played {} wishes", self.0.borrow().len())
        }
    }

    fn real(pad: &FakePad, wishes: &Wishes, failed: &Failed) -> Real {
        Real {
            source: Box::new(pad.clone()),
            bridge: Bridge::new(false, pad).unwrap(),
            motors: Box::new(FakeMotors(Rc::clone(wishes), Rc::clone(failed))),
        }
    }

    struct Bench {
        node: FakeNode,
        pad: FakePad,
        wishes: Wishes,
        failed: Failed,
        session: Session<FakeNode>,
        t: Instant,
    }

    /// A stand-in that the kernel has just taken on, in front of an Xbox-style controller.
    fn bench() -> Bench {
        let (node, pad) = (FakeNode::default(), xbox_like());
        let (wishes, failed) = (Wishes::default(), Failed::default());
        let t = Instant::now();
        let real = real(&pad, &wishes, &failed);
        let mut session = Session::start(node.clone(), real, Link::Usb, [2, 0, 0, 0, 0, 1], t).unwrap();
        node.says(kernel_says(START));
        session.step(t).unwrap();
        Bench { node, pad, wishes, failed, session, t }
    }

    /// The buttons and the directional pad of an input report on a cable.
    fn buttons_of(report: &[u8]) -> (u32, u8) {
        let bits = u32::from(report[8]) | u32::from(report[9]) << 8 | u32::from(report[10]) << 16;
        (bits & button::ALL, report[8] & 0x0f)
    }

    #[test]
    fn a_press_is_reported_at_once_and_a_resting_controller_250_times_a_second() {
        let mut b = bench();
        assert_eq!(b.node.reports().len(), 1, "the first one as soon as the kernel listens");
        b.session.step(b.t + ms(1)).unwrap();
        assert_eq!(b.node.reports().len(), 1, "nothing new and not yet time");
        b.pad.says(&[(code::KEY, code::BTN_SOUTH, 1), (code::ABS, code::ABS_X, 32_767), (code::SYN, 0, 0)]);
        b.session.step(b.t + ms(2)).unwrap();
        let reports = b.node.reports();
        assert_eq!(reports.len(), 2, "a change does not wait");
        assert_eq!(buttons_of(&reports[1]), (button::CROSS, 8));
        assert_eq!(reports[1][1], 255, "the left stick, all the way to the right");
        b.session.step(b.t + ms(5)).unwrap();
        assert_eq!(b.node.reports().len(), 2);
        b.session.step(b.t + ms(2) + REPORT_EVERY).unwrap();
        assert_eq!(b.node.reports().len(), 3, "four milliseconds after the last one");
        assert_eq!(b.session.next_report, b.t + ms(2) + REPORT_EVERY * 2);
    }

    #[test]
    fn what_a_game_asks_goes_to_the_motors_and_the_triggers_only_while_something_follows_them() {
        let mut b = bench();
        assert_eq!(*b.wishes.borrow(), [Wish::NONE]);
        b.node.says(output(&rumble_report(255, 7)));
        b.session.step(b.t + ms(1)).unwrap();
        let wanted = Wish { rumble: (255, 7), said: 1, ..Wish::NONE };
        assert_eq!(b.wishes.borrow().last(), Some(&wanted));
        // A pull on a trigger that nothing depends on wakes nobody.
        b.pad.says(&[(code::ABS, code::ABS_RZ, 1_023)]);
        b.session.step(b.t + ms(2)).unwrap();
        assert_eq!(b.wishes.borrow().len(), 2);
        // An effect on the trigger: from now on where it stands is passed on.
        let pull = Trigger::Vibration { from: 3, amplitude: 8, hz: 30 };
        b.node.says(output(ds::triggers(Link::Usb, 0, None, Some(pull)).unwrap().bytes()));
        b.session.step(b.t + ms(3)).unwrap();
        let last = *b.wishes.borrow().last().unwrap();
        assert_eq!((last.rumble, last.triggers, last.said), ((0, 0), [0, 255], 2));
        assert!(matches!(last.effects, [Effect::Off, Effect::Vibration { .. }]));
        b.pad.says(&[(code::ABS, code::ABS_RZ, 0)]);
        b.session.step(b.t + ms(4)).unwrap();
        assert_eq!(b.wishes.borrow().last().unwrap().triggers, [0, 0]);
    }

    #[test]
    fn a_controller_that_falls_asleep_leaves_the_stand_in_resting_until_it_is_back() {
        let mut b = bench();
        b.pad.says(&[(code::KEY, code::BTN_EAST, 1), (code::ABS, code::ABS_Y, 32_767)]);
        b.session.step(b.t + ms(1)).unwrap();
        assert_eq!(buttons_of(b.node.reports().last().unwrap()).0, button::CIRCLE);
        b.pad.0.borrow_mut().gone = true;
        b.session.step(b.t + ms(2)).unwrap();
        assert!(!b.session.attached());
        assert_eq!(b.session.lost.take().as_deref(), Some("no such device"));
        let resting = b.node.reports().last().unwrap().clone();
        let rest = ds::input(Link::Usb, &Controls::REST, 0, 0);
        // Sticks and triggers, then the directional pad and the buttons; between them the
        // reports are counted.
        assert_eq!((&resting[1..7], &resting[8..11]), (&rest[1..7], &rest[8..11]), "nothing is held down");
        // The game does not know, and asks for more.
        b.node.says(output(&rumble_report(9, 9)));
        b.session.step(b.t + ms(3)).unwrap();
        assert_eq!(b.wishes.borrow().len(), 1, "nobody to tell");
        assert_eq!(b.node.reports().len(), 3);
        b.session.step(b.t + ms(2) + REPORT_EVERY).unwrap();
        assert_eq!(b.node.reports().len(), 4, "it goes on saying that it rests");
        // It wakes up and goes on with what was asked meanwhile.
        let (wishes, failed) = (Wishes::default(), Failed::default());
        b.session.attach(real(&xbox_like(), &wishes, &failed));
        b.session.step(b.t + ms(8)).unwrap();
        assert_eq!(*wishes.borrow(), [Wish { rumble: (9, 9), said: 1, ..Wish::NONE }]);
        let summary = b.session.finish();
        assert!(summary.contains("1 taken"), "{summary}");
        assert!(summary.ends_with("played 1 wishes; played 1 wishes"), "{summary}");
    }

    #[test]
    fn motors_that_gave_up_and_events_that_were_lost_are_dealt_with() {
        let mut b = bench();
        // Events were lost, and with them the word that a button was let go of.
        b.pad.says(&[(code::KEY, code::BTN_EAST, 1)]);
        b.session.step(b.t + ms(1)).unwrap();
        b.pad.says(&[(code::SYN, code::SYN_DROPPED, 0)]);
        b.pad.0.borrow_mut().down = vec![code::BTN_TL];
        b.session.step(b.t + ms(2)).unwrap();
        assert_eq!(buttons_of(b.node.reports().last().unwrap()).0, button::L1, "asked again, not guessed");
        assert!(b.session.attached());
        // The motors' side says the controller is gone before its buttons do.
        *b.failed.borrow_mut() = Some("unplugged".to_string());
        b.session.step(b.t + ms(3)).unwrap();
        assert!(!b.session.attached());
        assert_eq!(b.session.lost.as_deref(), Some("unplugged"));
        assert_eq!(buttons_of(b.node.reports().last().unwrap()).0, 0);
    }

    #[test]
    fn when_the_kernels_side_is_gone_the_stand_in_ends() {
        let mut b = bench();
        b.node.0.borrow_mut().broken = true;
        let error = b.session.step(b.t + REPORT_EVERY).unwrap_err();
        assert!(error.starts_with("the stand-in is gone"), "{error}");
    }

    #[test]
    fn the_address_of_a_stand_in_is_made_up_and_stays_the_same_for_a_controller() {
        let here = address_for(Path::new("/sys/devices/somewhere/usb9/9-2"));
        assert_eq!(here, address_for(Path::new("/sys/devices/somewhere/usb9/9-2")));
        assert_ne!(here, address_for(Path::new("/sys/devices/somewhere/usb9/9-3")));
        assert_eq!(here[0] & 0x03, 0x02, "made up, and of one device");
        assert_eq!(address_text([2, 0xab, 0, 1, 0x10, 0xff]), "02:ab:00:01:10:ff");
    }

    #[test]
    fn a_command_is_told_to_pass_the_real_controller_over() {
        let name = "SDL_GAMECONTROLLER_IGNORE_DEVICES".to_string();
        assert_eq!(pass_over(None, (0x1a2b, 0x00c4)), (name.clone(), "0x1a2b/0x00c4".to_string()));
        assert_eq!(pass_over(Some("  ".to_string()), (0x1a2b, 0x00c4)).1, "0x1a2b/0x00c4");
        let held = Some("0x1234/0x5678".to_string());
        assert_eq!(pass_over(held, (0x1a2b, 0x00c4)), (name, "0x1234/0x5678,0x1a2b/0x00c4".to_string()));
    }
}
