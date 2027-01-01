//! What can be driven on one controller, whatever is behind it: the kernel's rumble for any
//! controller, and a vendor channel where one is known.

use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use haptic_signal::{Place, Takes, Touch};

use crate::discover::{self, Pad, ff};
use crate::evdev::{Presses, Rumble, Triggers, Watch};
use crate::journal::Journal;
use crate::{magnitude, protocols};

/// One motor, or motor-like channel, of a controller.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Actuator {
    /// Stable name for programs and records.
    pub id: &'static str,
    pub label: &'static str,
    /// Where the vibration is expected: the id of one of [`PLACES`].
    pub place: &'static str,
    /// The way it is reached. Actuators of one group are shown together.
    pub group: &'static str,
    /// The places of the shared signal it stands for when a source drives it.
    pub carries: &'static [Place],
    /// What it can be told: how strong, or a waveform.
    pub takes: Takes,
}

/// Places on a controller where vibration can be felt, id and label.
pub const PLACES: [(&str, &str); 4] = [
    ("left-trigger", "Left trigger"),
    ("right-trigger", "Right trigger"),
    ("left-grip", "Left grip"),
    ("right-grip", "Right grip"),
];

pub const KERNEL_GROUP: &str = "Kernel rumble (what games use)";

/// The two channels of kernel rumble. By convention the strong motor is the left one.
///
/// Of the shared signal the heavy motor takes the low end of both sides and the light one the
/// sudden sounds of both. That is what each of them is good at, and neither is at a trigger.
pub const KERNEL_ACTUATORS: [Actuator; 2] = [
    Actuator {
        id: "kernel-strong",
        label: "Strong, low",
        place: "left-grip",
        group: KERNEL_GROUP,
        carries: &[Place::LeftGrip, Place::RightGrip],
        takes: Takes::Strength,
    },
    Actuator {
        id: "kernel-weak",
        label: "Weak, high",
        place: "right-grip",
        group: KERNEL_GROUP,
        carries: &[Place::LeftTrigger, Place::RightTrigger],
        takes: Takes::Strength,
    },
];

/// Longest the kernel is asked to play one effect. The engine stops sooner; this is what is
/// left if a stop never arrives.
pub const KERNEL_EFFECT_MS: u16 = 6_000;

/// What the controller reads from its own sticks, triggers and buttons.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Sensors {
    /// Name and reading, 0 to 255.
    pub axes: Vec<(&'static str, u8)>,
    pub buttons: Vec<&'static str>,
}

/// The names under which the two triggers are reported in [`Sensors::axes`], left first.
pub const TRIGGER_AXES: [&str; 2] = ["LT", "RT"];

impl Sensors {
    /// How far the left and the right trigger are pressed, 0 to 255, when both are reported.
    pub fn triggers(&self) -> Option<[u8; 2]> {
        let reading = |name: &str| self.axes.iter().find(|(axis, _)| *axis == name).map(|&(_, value)| value);
        Some([reading(TRIGGER_AXES[0])?, reading(TRIGGER_AXES[1])?])
    }
}

/// Instants in a second of every waveform given to a [`WaveOut`].
pub const WAVE_RATE: u32 = 48_000;

/// Where the waveforms go for the actuators that take one.
pub trait WaveOut: Send {
    /// One sample for every such actuator at every instant, in the order of the actuators.
    /// Never waits: what cannot be taken now is lost, because a waveform that arrives late
    /// is worse than a gap.
    fn write(&mut self, samples: &[f32]);
    /// How it went, as name and value, for the record.
    fn facts(&self) -> Vec<(String, String)> {
        Vec::new()
    }
}

/// The kernel's rumble of a controller: the way to turn its grip motors that is known to
/// work for every controller, and the yardstick for every other way.
pub trait KnownRumble {
    fn play(&mut self, strong: u16, weak: u16, ms: u16) -> Result<(), String>;
    fn stop(&mut self);
    /// The number the kernel gave the effect, while there is one.
    fn id(&self) -> Option<u16>;
}

impl KnownRumble for Rumble {
    fn id(&self) -> Option<u16> {
        Rumble::id(self)
    }

    fn play(&mut self, strong: u16, weak: u16, ms: u16) -> Result<(), String> {
        Rumble::play(self, strong, weak, ms).map_err(|e| format!("kernel rumble failed: {e}"))
    }

    fn stop(&mut self) {
        let _ = Rumble::stop(self);
    }
}

/// Where the triggers of a controller stand, 0 to 255, left then right.
pub trait Reads {
    fn triggers(&self) -> Option<[u8; 2]>;
}

impl Reads for Triggers {
    fn triggers(&self) -> Option<[u8; 2]> {
        self.read().ok()
    }
}

/// What other programs do with the kernel rumble of a controller.
pub trait Watching {
    /// Whether a program other than this one is rumbling it at `now`. `own` is the effect
    /// of this program. An error means the controller is gone.
    fn driven(&mut self, own: Option<u16>, now: Instant) -> Result<bool, String>;
}

impl Watching for Watch {
    fn driven(&mut self, own: Option<u16>, now: Instant) -> Result<bool, String> {
        Watch::driven(self, own, now).map_err(|e| format!("watching the rumble failed: {e}"))
    }
}

/// A watcher of what other programs do with the rumble of `node`. A controller is driven
/// without one too, but then nothing can give way to a game, so why there is none is said
/// and not kept quiet: a watcher the kernel refused went unnoticed once.
pub fn watching(node: &Path) -> Option<Box<dyn Watching>> {
    match Watch::open(node) {
        Ok(watch) => Some(Box::new(watch)),
        Err(e) => {
            eprintln!("cannot see what a game does with the rumble of {}: {e}", node.display());
            None
        }
    }
}

/// Answers what was done with a controller since the last question.
pub type Pressed = Box<dyn FnMut() -> io::Result<Touch>>;

/// Ask `node`, the input device that games read, about presses.
pub fn presses_of(node: &Path) -> Result<Pressed, String> {
    let mut presses =
        Presses::open(node).map_err(|e| format!("cannot see the buttons of {}: {e}", node.display()))?;
    Ok(Box::new(move || presses.touch()))
}

/// One controller with everything on it that can be driven.
pub trait Rig {
    fn title(&self) -> String;
    fn actuators(&self) -> Vec<Actuator>;
    /// Set every actuator, in percent, in the order of `actuators`.
    fn apply(&mut self, levels: &[u8]) -> Result<(), String>;
    /// Say again what was applied last. A motor that is driven for a long time needs it: the
    /// kernel ends an effect by itself, and it is not known whether a vendor channel does.
    fn renew(&mut self) -> Result<(), String>;
    /// Switch everything off. Never fails: this runs on every way out.
    fn stop(&mut self);
    /// Put back what a program that ended badly may have left on the controller, also what
    /// this program never started. Says what was done.
    fn rest(&mut self) -> Result<String, String> {
        self.stop();
        Ok("a rumble through the kernel ends with the program that started it, so nothing was left to put back"
            .to_string())
    }
    /// Spend `budget` listening to the controller. An error means it is gone.
    fn poll(&mut self, budget: Duration) -> Result<(), String>;
    /// What is known about the controller, as name and value.
    fn facts(&self) -> Vec<(String, String)>;
    fn sensors(&self) -> Option<Sensors>;
    /// Where waveforms go, when the controller has actuators that take one. Asked for once
    /// by whoever has a waveform to give.
    fn wave(&mut self) -> Result<Option<Box<dyn WaveOut>>, String> {
        Ok(None)
    }
    /// A way to tell what was done with the controller since the last question.
    fn presses(&mut self) -> Result<Pressed, String> {
        Err("its buttons cannot be seen".to_string())
    }
    /// The places a game vibrates right now by itself, without this program in between,
    /// in the order of [`Place::ALL`]. `None` when there is no way to tell.
    fn game(&mut self, _now: Instant) -> Option<[bool; 4]> {
        None
    }
}

/// The kernel's rumble of a controller nothing more is known about.
pub struct KernelRig {
    title: String,
    node: PathBuf,
    rumble: Rumble,
    applied: (u8, u8),
    /// Why nothing better than kernel rumble is offered, when there is a reason.
    note: Option<String>,
    checked: Instant,
    /// What a game does with the same rumble, when that can be watched.
    watch: Option<Box<dyn Watching>>,
}

impl Rig for KernelRig {
    fn title(&self) -> String {
        self.title.clone()
    }

    fn actuators(&self) -> Vec<Actuator> {
        KERNEL_ACTUATORS.to_vec()
    }

    fn apply(&mut self, levels: &[u8]) -> Result<(), String> {
        let &[strong, weak] = levels else {
            return Err(format!("kernel rumble has two channels, {} were given", levels.len()));
        };
        if (strong, weak) == self.applied {
            return Ok(());
        }
        if strong == 0 && weak == 0 {
            self.stop();
            return Ok(());
        }
        self.rumble
            .play(magnitude(strong), magnitude(weak), KERNEL_EFFECT_MS)
            .map_err(|e| format!("kernel rumble failed: {e}"))?;
        self.applied = (strong, weak);
        Ok(())
    }

    fn renew(&mut self) -> Result<(), String> {
        let (strong, weak) = self.applied;
        if strong == 0 && weak == 0 {
            return Ok(());
        }
        self.rumble
            .play(magnitude(strong), magnitude(weak), KERNEL_EFFECT_MS)
            .map_err(|e| format!("kernel rumble failed: {e}"))
    }

    fn stop(&mut self) {
        let _ = self.rumble.stop();
        self.applied = (0, 0);
    }

    fn poll(&mut self, budget: Duration) -> Result<(), String> {
        std::thread::sleep(budget);
        if self.checked.elapsed() >= Duration::from_secs(1) {
            self.checked = Instant::now();
            if !self.node.exists() {
                return Err(format!("{} is gone", self.node.display()));
            }
        }
        Ok(())
    }

    fn facts(&self) -> Vec<(String, String)> {
        let mut facts =
            vec![("Reached through".to_string(), format!("kernel rumble, {}", self.node.display()))];
        if let Some(note) = &self.note {
            facts.push(("Note".to_string(), note.clone()));
        }
        facts
    }

    fn sensors(&self) -> Option<Sensors> {
        None
    }

    fn presses(&mut self) -> Result<Pressed, String> {
        presses_of(&self.node)
    }

    fn game(&mut self, now: Instant) -> Option<[bool; 4]> {
        let own = self.rumble.id();
        // The two motors stand for every place, so a game that rumbles has all of them.
        let driven = self.watch.as_mut()?.driven(own, now).ok()?;
        Some([driven; 4])
    }
}

const NOTHING_FOUND: &str = "No game controller found.\n\
     A wireless controller only shows up while it is awake: press a button on it.";

/// The controllers that are connected and whose name contains `wanted`.
pub fn pads(wanted: Option<&str>) -> Vec<Pad> {
    let wanted = wanted.map(str::to_lowercase);
    let mut all = discover::pads();
    all.retain(|pad| wanted.as_ref().is_none_or(|w| pad.name.to_lowercase().contains(w)));
    all
}

/// The maker's own way to drive `pad`, where this program knows one. `None` when it knows
/// none for this controller.
fn open_by_maker(pad: &Pad, journal: &Journal) -> Option<Result<Box<dyn Rig>, String>> {
    protocols::open(&protocols::ALL, pad, journal)
}

/// The kernel's rumble of `pad`: the way that every controller has. `note` says why
/// nothing better is offered.
fn open_by_kernel(pad: &Pad, note: Option<String>, problems: &mut Vec<String>) -> Option<Box<dyn Rig>> {
    for f in pad.ff.iter().filter(|f| f.caps.has(ff::RUMBLE)) {
        if !f.usable {
            problems.push(format!("{} cannot be opened by this user", f.node.display()));
            continue;
        }
        match Rumble::open(&f.node) {
            Ok(rumble) => {
                return Some(Box::new(KernelRig {
                    title: format!("{} on {}", pad.name, f.node.display()),
                    node: f.node.clone(),
                    rumble,
                    applied: (0, 0),
                    note,
                    checked: Instant::now(),
                    watch: watching(&f.node),
                }));
            }
            Err(e) => problems.push(format!("cannot open {}: {e}", f.node.display())),
        }
    }
    None
}

/// Open the best way to drive a controller: a vendor channel where one is known and open,
/// otherwise the kernel's rumble. `wanted` narrows the choice to controllers whose name
/// contains it.
pub fn open(journal: &Journal, wanted: Option<&str>) -> Result<Box<dyn Rig>, String> {
    let pads = pads(wanted);
    if pads.is_empty() {
        return Err(NOTHING_FOUND.to_string());
    }
    let mut problems: Vec<String> = Vec::new();
    for pad in &pads {
        match open_by_maker(pad, journal) {
            Some(Ok(rig)) => return Ok(rig),
            Some(Err(problem)) => problems.push(problem),
            None => {}
        }
    }
    for pad in &pads {
        let note = problems.first().cloned();
        if let Some(rig) = open_by_kernel(pad, note, &mut problems) {
            return Ok(rig);
        }
    }
    if problems.is_empty() {
        let names: Vec<&str> = pads.iter().map(|p| p.name.as_str()).collect();
        return Err(format!("Found {}, but nothing on it that can vibrate.", names.join(", ")));
    }
    Err(problems.join("\n"))
}

/// Open this one controller by the way that reaches the most of it. Unlike [`open`], a
/// maker's way that fails is the answer: what it cannot reach, the kernel's rumble cannot
/// put back either.
pub fn open_pad(pad: &Pad, journal: &Journal) -> Result<Box<dyn Rig>, String> {
    if let Some(opened) = open_by_maker(pad, journal) {
        return opened;
    }
    let mut problems = Vec::new();
    match open_by_kernel(pad, None, &mut problems) {
        Some(rig) => Ok(rig),
        None if problems.is_empty() => Err("nothing on it can vibrate".to_string()),
        None => Err(problems.join("; ")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_kernel_pair_carries_the_whole_signal_between_them() {
        let mut carried: Vec<Place> =
            KERNEL_ACTUATORS.iter().flat_map(|a| a.carries.iter().copied()).collect();
        carried.sort_by_key(|place| place.index());
        assert_eq!(carried, Place::ALL);
        // Both sit in a grip, so neither waits for a trigger to be held.
        for actuator in KERNEL_ACTUATORS {
            assert!(matches!(Place::from_id(actuator.place), Some(Place::LeftGrip | Place::RightGrip)));
        }
    }

    #[test]
    fn every_place_of_the_signal_is_a_place_on_the_page() {
        for place in Place::ALL {
            assert!(PLACES.iter().any(|(id, _)| *id == place.id()), "{place:?}");
        }
    }

    #[test]
    fn triggers_are_read_by_name() {
        let sensors = Sensors { axes: vec![("LX", 128), ("LT", 7), ("RT", 200)], buttons: vec![] };
        assert_eq!(sensors.triggers(), Some([7, 200]));
        let sensors = Sensors { axes: vec![("LX", 128), ("LT", 7)], buttons: vec![] };
        assert_eq!(sensors.triggers(), None);
    }
}
