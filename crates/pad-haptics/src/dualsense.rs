//! A DualSense as a [`Rig`]: its two coils through its sound card, its two triggers over the
//! raw HID channel, and the kernel's rumble where the coils cannot be reached.
//!
//! On a cable the controller is also a sound card with four channels, and the last two of
//! them move the coils in the grips. A waveform played there is felt as it is, next to
//! whatever a game plays on the same channels. Over Bluetooth there is no sound card, so
//! the grips are left to the kernel's rumble.
//!
//! Experimental: see `docs/controllers.md`.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use dualsense_proto::{Cleared, Link, Trigger, back_to_sound, is_dualsense, triggers, written};
use haptic_signal::{Place, Takes};
use hid_topology::Reports;

use crate::discover::{Channel, Pad, ff};
use crate::evdev::{Rumble, Triggers};
use crate::hidraw::Out;
use crate::journal::{Dir, Journal};
use crate::magnitude;
use crate::rig::{
    Actuator, KERNEL_ACTUATORS, KERNEL_EFFECT_MS, KnownRumble, Pressed, Reads, Rig, Sensors, TRIGGER_AXES,
    Watching, WaveOut, presses_of, watching,
};
use crate::sound::{self, Output, Player};

/// The channels of the controller's sound card that move its coils, counted from 0: the
/// third moves the left one and the fourth the right one; the first two are its headphone
/// jack and speaker. This is a fact about this one sound card that cannot be asked of it:
/// a sound card says how many channels it has, not what they are connected to. It is only
/// written here.
const COIL_CHANNELS: [usize; 2] = [2, 3];

/// How often a second a trigger shakes when it stands for a sudden sound. A first choice
/// that nobody has felt yet.
const TRIGGER_HZ: u8 = 60;
/// A trigger shakes with one of this many amplitudes.
const AMPLITUDES: u8 = 8;

const WITH_COILS: &str = "Coils and triggers";
const WITHOUT_COILS: &str = "Rumble and triggers";

const fn actuator(
    id: &'static str,
    label: &'static str,
    group: &'static str,
    carries: &'static [Place],
    takes: Takes,
) -> Actuator {
    Actuator { id, label, place: id, group, carries, takes }
}

/// One coil in every grip, each with the waveform of its own side.
const COILS: [Actuator; 2] = [
    actuator("left-grip", "Left grip (coil)", WITH_COILS, &[Place::LeftGrip], Takes::Waveform),
    actuator("right-grip", "Right grip (coil)", WITH_COILS, &[Place::RightGrip], Takes::Waveform),
];

/// The same two coils when only the kernel's rumble reaches them. The controller then
/// plays the part of a heavy motor on the left and of a light one on the right.
const GRIPS_BY_RUMBLE: [Actuator; 2] = [
    actuator("left-grip", "Left grip (as a heavy motor)", WITHOUT_COILS, &[Place::LeftGrip], Takes::Strength),
    actuator(
        "right-grip",
        "Right grip (as a light motor)",
        WITHOUT_COILS,
        &[Place::RightGrip],
        Takes::Strength,
    ),
];

const fn trigger_pair(group: &'static str) -> [Actuator; 2] {
    [
        actuator("left-trigger", "Left trigger", group, &[Place::LeftTrigger], Takes::Strength),
        actuator("right-trigger", "Right trigger", group, &[Place::RightTrigger], Takes::Strength),
    ]
}

/// What one actuator is, for [`Rig::apply`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Slot {
    /// Takes a waveform; a level means nothing to it.
    Coil,
    /// The left (0) or the right (1) trigger.
    Trigger(usize),
    Strong,
    Weak,
}

/// Where reports for the controller go.
pub trait Wire {
    fn send(&mut self, report: &Cleared) -> Result<(), String>;
}

impl Wire for Out {
    fn send(&mut self, report: &Cleared) -> Result<(), String> {
        self.write(report).map_err(|e| format!("writing to the controller failed: {e}"))
    }
}

/// The way to the coils.
pub trait CoilWay {
    /// Start taking waveforms: one for the left coil and one for the right, in this order.
    fn open(&mut self) -> Result<Box<dyn WaveOut>, String>;
    /// Where they go and what stands in their way, as name and value.
    fn facts(&self) -> Vec<(String, String)>;
}

/// The coils as channels of the controller's own sound output.
struct BySound(Output);

impl CoilWay for BySound {
    fn open(&mut self) -> Result<Box<dyn WaveOut>, String> {
        Ok(Box::new(Player::start(&self.0, &COIL_CHANNELS)?))
    }

    fn facts(&self) -> Vec<(String, String)> {
        let mut facts = vec![(
            "Coils".to_string(),
            format!("channels {} and {} of {}", COIL_CHANNELS[0] + 1, COIL_CHANNELS[1] + 1, self.0.name),
        )];
        // The sound card has one volume for all of its channels, the coils included.
        if self.0.muted {
            facts.push(("Volume".to_string(), "the output is muted: the coils do not move".to_string()));
        } else if let Some(shown) = self.0.shown_volume().filter(|shown| *shown < 100) {
            facts.push((
                "Volume".to_string(),
                format!("the output is at {shown} %: the coils move that much less; all the way up is full strength"),
            ));
        }
        facts
    }
}

pub struct DualSenseRig {
    title: String,
    node: PathBuf,
    wire: Box<dyn Wire>,
    link: Link,
    journal: Journal,
    /// Counts the reports that were sent.
    count: u32,
    coils: Option<Box<dyn CoilWay>>,
    /// Why the coils cannot be reached, when they cannot.
    no_coils: Option<String>,
    kernel: Option<Box<dyn KnownRumble>>,
    watch: Option<Box<dyn Watching>>,
    reads: Option<Box<dyn Reads>>,
    /// The input device that games read.
    input: Option<PathBuf>,
    /// The amplitude each trigger was told last, 0 for none, left then right.
    told: [u8; 2],
    /// Whether a trigger was ever told to shake.
    triggers_used: bool,
    rumble: (u8, u8),
    /// The controller was last told to rumble, so its coils do not follow the sound.
    away_from_sound: bool,
    game_rumbled: bool,
    checked: Instant,
}

/// The amplitude of a trigger for a level in percent: none for 0, and at least the weakest
/// for anything above.
fn amplitude(level: u8) -> u8 {
    let level = u32::from(level.min(100));
    (level * u32::from(AMPLITUDES)).div_ceil(100) as u8
}

/// The transport takes a frame of this protocol once the protocol has cleared it.
impl crate::hidraw::Cleared for dualsense_proto::Cleared {
    fn bytes(&self) -> &[u8] {
        self.bytes()
    }
}

/// Whether a raw channel belongs to a DualSense.
pub fn is_channel(channel: &Channel) -> bool {
    channel.id.is_some_and(|id| is_dualsense(id.vendor, id.product))
}

/// Whether the reports a channel declares include the one this program writes: under the
/// same id and with room for all of it.
fn takes_what_is_written(reports: &Reports, link: Link) -> bool {
    let (id, length) = written(link);
    reports.output.iter().any(|(declared, room)| *declared == id && *room >= length)
}

/// Open `pad` as a DualSense. `None` when it is not one.
pub fn open(pad: &Pad, journal: &Journal) -> Option<Result<DualSenseRig, String>> {
    let (channel, id) = pad
        .channels
        .iter()
        .find_map(|c| c.id.filter(|id| is_dualsense(id.vendor, id.product)).map(|id| (c, id)))?;
    let link = Link::from_bus(id.bus)?;
    if !channel.usable {
        return Some(Err(format!(
            "{} cannot be opened by this user, so the triggers and coils of {} are out of reach",
            channel.node.display(),
            pad.name
        )));
    }
    // The numbers of a DualSense are not enough: nothing is written to a channel that does
    // not declare the report it would be given.
    if !channel.declares().is_some_and(|reports| takes_what_is_written(&reports, link)) {
        return Some(Err(format!(
            "{} does not declare the report a DualSense takes; nothing was sent",
            channel.node.display()
        )));
    }
    let wire = match Out::open(&channel.node) {
        Ok(wire) => wire,
        Err(e) => return Some(Err(format!("cannot open {}: {e}", channel.node.display()))),
    };
    let mut rig =
        DualSenseRig::new(pad.name.clone(), channel.node.clone(), Box::new(wire), link, journal.clone());
    if let Some(f) = pad.ff.iter().find(|f| f.caps.has(ff::RUMBLE) && f.usable)
        && let Ok(rumble) = Rumble::open(&f.node)
    {
        rig.kernel = Some(Box::new(rumble));
        rig.watch = watching(&f.node);
        rig.reads = Triggers::open(&f.node).ok().map(|t| Box::new(t) as Box<dyn Reads>);
        rig.input = Some(f.node.clone());
    }
    match find_coils(pad, link) {
        Ok(output) => rig.coils = Some(Box::new(BySound(output))),
        Err(why) => rig.no_coils = Some(why),
    }
    Some(Ok(rig))
}

/// How long the sound system is given to list the channels of a sound card that has just
/// appeared.
const CARD_SETTLES: Duration = Duration::from_millis(1_500);

/// The sound output that carries the coils of `pad`, or why there is none.
fn find_coils(pad: &Pad, link: Link) -> Result<Output, String> {
    if link != Link::Usb {
        return Err("over Bluetooth the controller is not a sound card; its coils take a cable".to_string());
    }
    if !sound::has_card(&pad.key) {
        return Err("the controller shows no sound card".to_string());
    }
    let needed = COIL_CHANNELS.iter().max().map_or(0, |last| last + 1);
    let start = Instant::now();
    loop {
        let outputs = sound::list()?;
        let own = sound::part_of(&outputs, &pad.key);
        if let Some(output) = own.iter().find(|o| o.channels.len() >= needed) {
            return Ok((*output).clone());
        }
        if start.elapsed() >= CARD_SETTLES {
            return Err(if own.is_empty() {
                "PipeWire has no output for the controller's sound card".to_string()
            } else {
                format!(
                    "the controller's sound output has {} channels and the coils are on the last two of {needed}: \
                     choose the profile with all channels for it (Direct, or Pro Audio)",
                    own.iter().map(|o| o.channels.len()).max().unwrap_or(0)
                )
            });
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

impl DualSenseRig {
    fn new(title: String, node: PathBuf, wire: Box<dyn Wire>, link: Link, journal: Journal) -> DualSenseRig {
        DualSenseRig {
            title,
            node,
            wire,
            link,
            journal,
            count: 0,
            coils: None,
            no_coils: None,
            kernel: None,
            watch: None,
            reads: None,
            input: None,
            told: [0; 2],
            triggers_used: false,
            rumble: (0, 0),
            away_from_sound: false,
            game_rumbled: false,
            checked: Instant::now(),
        }
    }

    /// What every actuator is, in the order of [`Rig::actuators`].
    fn slots(&self) -> Vec<Slot> {
        let mut slots = Vec::new();
        if self.coils.is_some() {
            slots.extend([Slot::Coil, Slot::Coil, Slot::Trigger(0), Slot::Trigger(1)]);
            if self.kernel.is_some() {
                slots.extend([Slot::Strong, Slot::Weak]);
            }
        } else {
            if self.kernel.is_some() {
                slots.extend([Slot::Strong, Slot::Weak]);
            }
            slots.extend([Slot::Trigger(0), Slot::Trigger(1)]);
        }
        slots
    }

    fn send(&mut self, report: &Cleared, name: &str) -> Result<(), String> {
        self.journal.frame(Dir::Tx, name, report.bytes(), "");
        self.count = self.count.wrapping_add(1);
        self.wire.send(report)
    }

    /// Tell the triggers their amplitudes, 0 for none. A trigger that keeps its amplitude
    /// is not mentioned, so whatever else it was told stays.
    fn tell_triggers(&mut self, amplitudes: [u8; 2]) -> Result<(), String> {
        let say = |side: usize| {
            (amplitudes[side] != self.told[side]).then(|| match amplitudes[side] {
                0 => Trigger::Off,
                amplitude => Trigger::Vibration { from: 0, amplitude, hz: TRIGGER_HZ },
            })
        };
        let (left, right) = (say(0), say(1));
        if left.is_none() && right.is_none() {
            return Ok(());
        }
        let report = triggers(self.link, self.count as u8, left, right).map_err(|e| e.to_string())?;
        self.send(&report, "triggers")?;
        self.told = amplitudes;
        self.triggers_used = true;
        Ok(())
    }

    fn set_rumble(&mut self, strong: u8, weak: u8) -> Result<(), String> {
        let Some(kernel) = self.kernel.as_mut() else {
            return Ok(());
        };
        if (strong, weak) == self.rumble {
            return Ok(());
        }
        if strong == 0 && weak == 0 {
            kernel.stop();
            self.rumble = (0, 0);
            self.give_coils_back();
            return Ok(());
        }
        self.away_from_sound = true;
        kernel.play(magnitude(strong), magnitude(weak), KERNEL_EFFECT_MS)?;
        self.rumble = (strong, weak);
        Ok(())
    }

    /// After a rumble has ended, let the coils follow the sound channels again. The kernel
    /// leaves them with the motor values, where a waveform is not felt.
    fn give_coils_back(&mut self) {
        if self.away_from_sound && self.coils.is_some() && self.rumble == (0, 0) && !self.game_rumbled {
            let report = back_to_sound(self.link, self.count as u8);
            // On a way out this must not fail; a controller that is gone needs nothing.
            let _ = self.send(&report, "back to sound");
            self.away_from_sound = false;
        }
    }
}

impl Rig for DualSenseRig {
    fn title(&self) -> String {
        self.title.clone()
    }

    fn actuators(&self) -> Vec<Actuator> {
        let mut all = Vec::new();
        if self.coils.is_some() {
            all.extend(COILS);
            all.extend(trigger_pair(WITH_COILS));
            if self.kernel.is_some() {
                all.extend(KERNEL_ACTUATORS);
            }
        } else {
            if self.kernel.is_some() {
                all.extend(GRIPS_BY_RUMBLE);
            }
            all.extend(trigger_pair(WITHOUT_COILS));
        }
        all
    }

    fn apply(&mut self, levels: &[u8]) -> Result<(), String> {
        let slots = self.slots();
        if levels.len() != slots.len() {
            return Err(format!("this controller has {} channels, {} were given", slots.len(), levels.len()));
        }
        let mut amplitudes = [0u8; 2];
        let (mut strong, mut weak) = (0, 0);
        for (slot, &level) in slots.iter().zip(levels) {
            match slot {
                Slot::Coil => {}
                Slot::Trigger(side) => amplitudes[*side] = amplitude(level),
                Slot::Strong => strong = level,
                Slot::Weak => weak = level,
            }
        }
        self.tell_triggers(amplitudes)?;
        self.set_rumble(strong, weak)
    }

    fn renew(&mut self) -> Result<(), String> {
        // A trigger keeps what it was told. The kernel ends a rumble by itself.
        let (strong, weak) = self.rumble;
        match self.kernel.as_mut() {
            Some(kernel) if strong != 0 || weak != 0 => {
                kernel.play(magnitude(strong), magnitude(weak), KERNEL_EFFECT_MS)
            }
            _ => Ok(()),
        }
    }

    fn stop(&mut self) {
        // Nothing is written to a controller whose triggers were never started.
        if self.triggers_used {
            if let Ok(report) = triggers(self.link, self.count as u8, Some(Trigger::Off), Some(Trigger::Off))
            {
                let _ = self.send(&report, "triggers off");
            }
            self.told = [0; 2];
            self.triggers_used = false;
        }
        if self.rumble != (0, 0)
            && let Some(kernel) = self.kernel.as_mut()
        {
            kernel.stop();
        }
        self.rumble = (0, 0);
        self.give_coils_back();
    }

    fn rest(&mut self) -> Result<String, String> {
        self.stop();
        // A trigger keeps the last effect it was given, also after the program that gave it
        // has ended. So both are set free here whether this program touched them or not.
        let free = triggers(self.link, self.count as u8, Some(Trigger::Off), Some(Trigger::Off))
            .map_err(|e| e.to_string())?;
        self.send(&free, "triggers off")?;
        if self.coils.is_none() {
            return Ok("both triggers were set free".to_string());
        }
        // And after a rumble the coils stay deaf to the sound until they are told otherwise.
        let report = back_to_sound(self.link, self.count as u8);
        self.send(&report, "back to sound")?;
        self.away_from_sound = false;
        Ok("both triggers were set free and its coils follow the sound again".to_string())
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
        let cable = match self.link {
            Link::Usb => "a cable",
            Link::Bluetooth => "Bluetooth",
        };
        let mut facts =
            vec![("Reached through".to_string(), format!("{cable}; triggers over {}", self.node.display()))];
        match (&self.coils, &self.no_coils) {
            (Some(coils), _) => facts.extend(coils.facts()),
            (None, Some(why)) => {
                facts.push(("Coils".to_string(), format!("left to the kernel's rumble: {why}")))
            }
            (None, None) => {}
        }
        facts.push(("Reports sent".to_string(), self.count.to_string()));
        facts
    }

    fn sensors(&self) -> Option<Sensors> {
        let [left, right] = self.reads.as_ref()?.triggers()?;
        Some(Sensors { axes: vec![(TRIGGER_AXES[0], left), (TRIGGER_AXES[1], right)], buttons: Vec::new() })
    }

    fn wave(&mut self) -> Result<Option<Box<dyn WaveOut>>, String> {
        if self.coils.is_none() {
            return Ok(None);
        }
        // A game may have rumbled the controller before this program came, and the coils
        // only follow the sound when the last word was not a rumble.
        self.away_from_sound = true;
        self.give_coils_back();
        self.coils.as_mut().map(|coils| coils.open()).transpose()
    }

    fn presses(&mut self) -> Result<Pressed, String> {
        presses_of(self.input.as_deref().ok_or("its buttons cannot be seen")?)
    }

    fn game(&mut self, now: Instant) -> Option<[bool; 4]> {
        // What a game does through the kernel can be watched. What it writes to the raw
        // channel itself, as Steam does, cannot: the controller then mutes the sound on its
        // coils on its own for as long as the game rumbles.
        let own = self.kernel.as_ref().and_then(|kernel| kernel.id());
        let rumbles = self.watch.as_mut()?.driven(own, now).ok()?;
        let ended = self.game_rumbled && !rumbles;
        self.game_rumbled = rumbles;
        if rumbles {
            self.away_from_sound = true;
        } else if ended {
            self.give_coils_back();
        }
        // A rumble has two motors and both are in the grips: the triggers stay with
        // whoever fills in.
        Some([rumbles, rumbles, false, false])
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use dualsense_proto::{Asked, Effect, asked};

    use super::*;

    /// What a controller that is not there has been told.
    #[derive(Default)]
    struct Told {
        reports: Vec<Vec<u8>>,
        kernel: (u16, u16),
        kernel_stops: u32,
        game: bool,
        triggers: [u8; 2],
        waves_opened: u32,
        refuses: bool,
    }

    type State = Rc<RefCell<Told>>;

    struct FakeWire(State);
    impl Wire for FakeWire {
        fn send(&mut self, report: &Cleared) -> Result<(), String> {
            if self.0.borrow().refuses {
                return Err("the controller is gone".to_string());
            }
            self.0.borrow_mut().reports.push(report.bytes().to_vec());
            Ok(())
        }
    }

    struct FakeRumble(State);
    impl KnownRumble for FakeRumble {
        fn play(&mut self, strong: u16, weak: u16, _ms: u16) -> Result<(), String> {
            self.0.borrow_mut().kernel = (strong, weak);
            Ok(())
        }
        fn stop(&mut self) {
            let mut state = self.0.borrow_mut();
            state.kernel = (0, 0);
            state.kernel_stops += 1;
        }
        fn id(&self) -> Option<u16> {
            Some(0)
        }
    }

    struct FakeGame(State);
    impl Watching for FakeGame {
        fn driven(&mut self, _own: Option<u16>, _now: Instant) -> Result<bool, String> {
            Ok(self.0.borrow().game)
        }
    }

    struct FakeReads(State);
    impl Reads for FakeReads {
        fn triggers(&self) -> Option<[u8; 2]> {
            Some(self.0.borrow().triggers)
        }
    }

    struct Nowhere;
    impl WaveOut for Nowhere {
        fn write(&mut self, _samples: &[f32]) {}
    }

    struct FakeCoils(State);
    impl CoilWay for FakeCoils {
        fn open(&mut self) -> Result<Box<dyn WaveOut>, String> {
            self.0.borrow_mut().waves_opened += 1;
            Ok(Box::new(Nowhere))
        }
        fn facts(&self) -> Vec<(String, String)> {
            vec![("Coils".to_string(), "nowhere".to_string())]
        }
    }

    fn rig(link: Link, coils: bool, kernel: bool) -> (DualSenseRig, State) {
        let state = State::default();
        let mut rig = DualSenseRig::new(
            "A controller that is not there".to_string(),
            PathBuf::from("/dev/null"),
            Box::new(FakeWire(state.clone())),
            link,
            Journal::off(),
        );
        if coils {
            rig.coils = Some(Box::new(FakeCoils(state.clone())));
        } else {
            rig.no_coils = Some("made up".to_string());
        }
        if kernel {
            rig.kernel = Some(Box::new(FakeRumble(state.clone())));
            rig.watch = Some(Box::new(FakeGame(state.clone())));
            rig.reads = Some(Box::new(FakeReads(state.clone())));
        }
        (rig, state)
    }

    /// Every report that was sent, as a game's report would be read.
    fn sent(state: &State, link: Link) -> Vec<Asked> {
        state
            .borrow()
            .reports
            .iter()
            .map(|report| asked(link, report).expect("only whole output reports are sent"))
            .collect()
    }

    fn shaking(amplitude: u8) -> Option<Effect> {
        Some(Effect::Vibration { zones: [amplitude; 10], hz: TRIGGER_HZ })
    }

    const NOTHING: Asked = Asked { rumble: (0, 0), left_trigger: None, right_trigger: None };

    #[test]
    fn levels_become_one_of_eight_amplitudes() {
        assert_eq!(amplitude(0), 0);
        assert_eq!(amplitude(1), 1, "anything above nothing is felt");
        assert_eq!(amplitude(12), 1);
        assert_eq!(amplitude(13), 2);
        assert_eq!(amplitude(50), 4);
        assert_eq!(amplitude(88), 8);
        assert_eq!(amplitude(100), 8);
        assert_eq!(amplitude(255), 8);
    }

    #[test]
    fn on_a_cable_it_has_two_coils_two_triggers_and_the_rumble_to_compare() {
        let (rig, _) = rig(Link::Usb, true, true);
        let all = rig.actuators();
        let ids: Vec<&str> = all.iter().map(|a| a.id).collect();
        assert_eq!(
            ids,
            ["left-grip", "right-grip", "left-trigger", "right-trigger", "kernel-strong", "kernel-weak"]
        );
        let takes: Vec<Takes> = all.iter().map(|a| a.takes).collect();
        assert_eq!(takes[..4], [Takes::Waveform, Takes::Waveform, Takes::Strength, Takes::Strength]);
        assert_eq!(rig.slots().len(), all.len());
        // The four of its own are one way to reach it, and every place has one of them.
        let own: Vec<&Actuator> = all.iter().filter(|a| a.group == WITH_COILS).collect();
        let carried: Vec<Place> = own.iter().flat_map(|a| a.carries.iter().copied()).collect();
        assert_eq!(carried, [Place::LeftGrip, Place::RightGrip, Place::LeftTrigger, Place::RightTrigger]);
    }

    #[test]
    fn without_its_coils_the_rumble_stands_for_the_grips() {
        let (rig, _) = rig(Link::Bluetooth, false, true);
        let all = rig.actuators();
        let ids: Vec<&str> = all.iter().map(|a| a.id).collect();
        assert_eq!(ids, ["left-grip", "right-grip", "left-trigger", "right-trigger"]);
        assert!(all.iter().all(|a| a.takes == Takes::Strength && a.group == WITHOUT_COILS));
        assert_eq!(rig.slots(), [Slot::Strong, Slot::Weak, Slot::Trigger(0), Slot::Trigger(1)]);
        assert!(rig.facts().iter().any(|(name, value)| name == "Coils" && value.contains("made up")));

        // And with neither, the triggers are what is left.
        let (bare, _) = super::tests::rig(Link::Bluetooth, false, false);
        assert_eq!(
            bare.actuators().iter().map(|a| a.id).collect::<Vec<_>>(),
            ["left-trigger", "right-trigger"]
        );
    }

    #[test]
    fn a_trigger_is_told_when_its_amplitude_changes_and_only_then() {
        let (mut rig, state) = rig(Link::Usb, true, true);
        assert!(state.borrow().reports.is_empty(), "opening writes nothing");
        // A level for a coil means nothing: coils take waveforms.
        rig.apply(&[90, 90, 0, 0, 0, 0]).unwrap();
        assert!(state.borrow().reports.is_empty());

        rig.apply(&[0, 0, 100, 0, 0, 0]).unwrap();
        rig.apply(&[0, 0, 100, 0, 0, 0]).unwrap();
        rig.apply(&[0, 0, 95, 0, 0, 0]).unwrap();
        assert_eq!(
            sent(&state, Link::Usb),
            [Asked { left_trigger: shaking(8), ..NOTHING }],
            "said once: the same amplitude is not said again, and the right trigger is not mentioned"
        );
        rig.apply(&[0, 0, 40, 20, 0, 0]).unwrap();
        rig.apply(&[0, 0, 0, 20, 0, 0]).unwrap();
        let all = sent(&state, Link::Usb);
        assert_eq!(all[1], Asked { left_trigger: shaking(4), right_trigger: shaking(2), ..NOTHING });
        assert_eq!(all[2], Asked { left_trigger: Some(Effect::Off), ..NOTHING });
        assert_eq!(all.len(), 3);
        assert_eq!(state.borrow().kernel, (0, 0), "the rumble was never touched");
    }

    #[test]
    fn everything_is_off_on_the_way_out_and_nothing_is_written_to_what_never_ran() {
        let (mut rig, state) = rig(Link::Usb, true, true);
        rig.stop();
        assert!(state.borrow().reports.is_empty());
        assert_eq!(state.borrow().kernel_stops, 0);

        rig.apply(&[0, 0, 0, 70, 0, 0]).unwrap();
        rig.stop();
        let all = sent(&state, Link::Usb);
        assert_eq!(
            all.last(),
            Some(&Asked { left_trigger: Some(Effect::Off), right_trigger: Some(Effect::Off), ..NOTHING })
        );
        let so_far = all.len();
        rig.stop();
        assert_eq!(state.borrow().reports.len(), so_far, "one stop is enough");

        // A controller that is gone does not keep the way out from finishing.
        rig.apply(&[0, 0, 50, 0, 0, 0]).unwrap();
        state.borrow_mut().refuses = true;
        rig.stop();
        assert!(rig.apply(&[0, 0, 50, 0, 0, 0]).is_err());
    }

    #[test]
    fn a_channel_has_to_declare_the_report_it_is_given() {
        use dualsense_proto::descriptor;
        use hid_topology::report_lengths;
        let of = |link| report_lengths(&descriptor(link)).unwrap();
        assert!(takes_what_is_written(&of(Link::Usb), Link::Usb));
        assert!(takes_what_is_written(&of(Link::Bluetooth), Link::Bluetooth));
        // Each way of connecting has a report of its own.
        assert!(!takes_what_is_written(&of(Link::Usb), Link::Bluetooth));
        assert!(!takes_what_is_written(&of(Link::Bluetooth), Link::Usb));
        // Room to spare is room enough; too little is not, and neither is the same length
        // under another id or coming the other way.
        let out = |id, room| Reports { output: vec![(id, room)], ..Reports::default() };
        assert!(takes_what_is_written(&out(0x02, 63), Link::Usb));
        assert!(!takes_what_is_written(&out(0x02, 46), Link::Usb));
        assert!(!takes_what_is_written(&out(0x03, 47), Link::Usb));
        assert!(!takes_what_is_written(
            &Reports { input: vec![(0x02, 47)], ..Reports::default() },
            Link::Usb
        ));
        assert!(!takes_what_is_written(&Reports::default(), Link::Usb));
    }

    #[test]
    fn nothing_is_opened_on_a_channel_that_only_has_the_numbers_of_a_dualsense() {
        use crate::discover::HidId;
        use crate::discover::tests::declaring;
        use dualsense_proto::descriptor;
        let id = HidId { bus: Link::Usb.bus(), vendor: 0x054c, product: 0x0ce6 };
        let open = |channel: &Channel| {
            let pad = Pad {
                key: PathBuf::new(),
                name: "Pad".to_string(),
                ff: Vec::new(),
                channels: vec![channel.clone()],
            };
            match super::open(&pad, &Journal::off()) {
                Some(Ok(_)) => "opened".to_string(),
                Some(Err(why)) => why,
                None => "not a DualSense".to_string(),
            }
        };
        // A device with the numbers of a DualSense whose one report is of another kind.
        let other = [0x06, 0xa0, 0xff, 0x09, 0x01, 0xa1, 0x01, 0x75, 0x08, 0x95, 0x20, 0x91, 0x02, 0xc0];
        let (channel, root) = declaring("dualsense-other", id, Vec::new(), &other);
        assert!(open(&channel).contains("does not declare"), "{}", open(&channel));
        std::fs::remove_dir_all(&root).unwrap();
        // With the report of a DualSense it gets as far as the node, which is not there.
        let (channel, root) = declaring("dualsense-own", id, Vec::new(), &descriptor(Link::Usb));
        assert!(open(&channel).contains("cannot open"), "{}", open(&channel));
        // The same device said to be on Bluetooth declares the wrong report for that.
        let mut by_air = channel.clone();
        by_air.id = Some(HidId { bus: Link::Bluetooth.bus(), ..id });
        assert!(open(&by_air).contains("does not declare"), "{}", open(&by_air));
        std::fs::remove_dir_all(&root).unwrap();
        // Another maker's numbers: not looked at at all.
        let mut theirs = channel;
        theirs.id = Some(HidId { vendor: 0x1234, ..id });
        assert_eq!(open(&theirs), "not a DualSense");
    }

    #[test]
    fn resting_sets_the_triggers_free_also_when_this_program_never_touched_them() {
        let (mut rig, state) = rig(Link::Usb, true, true);
        let said = rig.rest().unwrap();
        assert!(said.contains("triggers") && said.contains("sound"), "{said}");
        let free = Asked { left_trigger: Some(Effect::Off), right_trigger: Some(Effect::Off), ..NOTHING };
        assert_eq!(sent(&state, Link::Usb), [free, NOTHING], "the triggers, then the coils");

        // Without coils there is no sound to go back to.
        let (mut rig, state) = super::tests::rig(Link::Bluetooth, false, true);
        let said = rig.rest().unwrap();
        assert!(!said.contains("sound"), "{said}");
        assert_eq!(sent(&state, Link::Bluetooth), [free]);
    }

    #[test]
    fn after_a_rumble_the_coils_are_given_back_to_the_sound() {
        let (mut rig, state) = rig(Link::Usb, true, true);
        rig.apply(&[0, 0, 0, 0, 50, 100]).unwrap();
        assert_eq!(state.borrow().kernel, (32_768, 65_535));
        assert!(state.borrow().reports.is_empty(), "while it rumbles nothing is said");
        rig.renew().unwrap();
        rig.apply(&[0, 0, 0, 0, 0, 0]).unwrap();
        assert_eq!(state.borrow().kernel_stops, 1);
        assert_eq!(sent(&state, Link::Usb), [NOTHING], "one report that asks for nothing");
        rig.apply(&[0, 0, 0, 0, 0, 0]).unwrap();
        rig.stop();
        assert_eq!(state.borrow().reports.len(), 1, "and it is not said again");

        // Stopping in the middle of a rumble ends it and gives the coils back as well.
        rig.apply(&[0, 0, 0, 0, 30, 0]).unwrap();
        rig.stop();
        assert_eq!((state.borrow().kernel, state.borrow().kernel_stops), ((0, 0), 2));
        assert_eq!(sent(&state, Link::Usb), [NOTHING, NOTHING]);
    }

    #[test]
    fn without_coils_nothing_is_given_back() {
        let (mut rig, state) = rig(Link::Bluetooth, false, true);
        rig.apply(&[60, 20, 0, 0]).unwrap();
        assert_eq!(state.borrow().kernel, (magnitude(60), magnitude(20)));
        rig.apply(&[0, 0, 0, 100]).unwrap();
        rig.stop();
        let all = sent(&state, Link::Bluetooth);
        assert_eq!(all[0], Asked { right_trigger: shaking(8), ..NOTHING });
        assert_eq!(
            all[1],
            Asked { left_trigger: Some(Effect::Off), right_trigger: Some(Effect::Off), ..NOTHING }
        );
        assert_eq!(all.len(), 2);
    }

    #[test]
    fn waveforms_are_taken_once_the_coils_follow_the_sound() {
        let (mut rig, state) = rig(Link::Usb, true, true);
        assert!(rig.wave().unwrap().is_some());
        assert_eq!(state.borrow().waves_opened, 1);
        assert_eq!(sent(&state, Link::Usb), [NOTHING], "first the report that ends a rumble from before");

        let (mut rig, state) = super::tests::rig(Link::Bluetooth, false, true);
        assert!(rig.wave().unwrap().is_none());
        assert!(state.borrow().reports.is_empty());
    }

    #[test]
    fn a_game_that_rumbles_has_the_grips_and_the_coils_come_back_after_it() {
        let (mut rig, state) = rig(Link::Usb, true, true);
        let now = Instant::now();
        assert_eq!(rig.game(now), Some([false; 4]));
        assert!(state.borrow().reports.is_empty());
        state.borrow_mut().game = true;
        assert_eq!(rig.game(now), Some([true, true, false, false]));
        assert_eq!(rig.game(now), Some([true, true, false, false]));
        assert!(state.borrow().reports.is_empty(), "nothing is said while the game rumbles");
        state.borrow_mut().game = false;
        assert_eq!(rig.game(now), Some([false; 4]));
        assert_eq!(sent(&state, Link::Usb), [NOTHING]);
        assert_eq!(rig.game(now), Some([false; 4]));
        assert_eq!(state.borrow().reports.len(), 1, "once");

        let (mut bare, _) = super::tests::rig(Link::Usb, true, false);
        assert_eq!(bare.game(now), None, "nothing to watch");
    }

    #[test]
    fn the_coils_are_not_given_back_while_anything_still_rumbles() {
        let now = Instant::now();
        // The game goes on after this program's own rumble has ended.
        let (mut rig, state) = rig(Link::Usb, true, true);
        state.borrow_mut().game = true;
        rig.game(now);
        rig.apply(&[0, 0, 0, 0, 50, 0]).unwrap();
        rig.apply(&[0, 0, 0, 0, 0, 0]).unwrap();
        assert!(state.borrow().reports.is_empty(), "the game's rumble would be cut short");
        state.borrow_mut().game = false;
        rig.game(now);
        assert_eq!(sent(&state, Link::Usb), [NOTHING]);

        // This program's own rumble goes on after the game's has ended.
        let (mut rig, state) = super::tests::rig(Link::Usb, true, true);
        rig.apply(&[0, 0, 0, 0, 50, 0]).unwrap();
        state.borrow_mut().game = true;
        rig.game(now);
        state.borrow_mut().game = false;
        rig.game(now);
        assert!(state.borrow().reports.is_empty(), "its own rumble would be cut short");
        rig.apply(&[0, 0, 0, 0, 0, 0]).unwrap();
        assert_eq!(sent(&state, Link::Usb), [NOTHING]);

        // Asking for the waveforms while a game rumbles waits for the game as well.
        let (mut rig, state) = super::tests::rig(Link::Usb, true, true);
        state.borrow_mut().game = true;
        rig.game(now);
        assert!(rig.wave().unwrap().is_some());
        assert!(state.borrow().reports.is_empty());
        state.borrow_mut().game = false;
        rig.game(now);
        assert_eq!(sent(&state, Link::Usb), [NOTHING]);
    }

    #[test]
    fn nothing_that_is_ever_sent_asks_for_rumble_or_sets_anything_but_a_trigger() {
        for link in [Link::Usb, Link::Bluetooth] {
            let (mut rig, state) = rig(link, true, true);
            rig.wave().unwrap();
            for step in 0..60u8 {
                let level = |shift: u8| (step.wrapping_mul(37).wrapping_add(shift)) % 101;
                rig.apply(&[level(1), level(2), level(3), level(4), level(5) / 2, 0]).unwrap();
                state.borrow_mut().game = step % 7 == 0;
                rig.game(Instant::now());
            }
            rig.stop();
            let reports = state.borrow().reports.clone();
            assert!(reports.len() > 20);
            let (at, length) = if link == Link::Usb { (1, 48) } else { (3, 78) };
            for report in &reports {
                assert_eq!(report.len(), length);
                assert_eq!(report[at] & !0x0c, 0, "only the two trigger blocks count");
                assert_eq!(report[at + 1], 0);
                assert_eq!(report[at + 38], 0);
                let asked = asked(link, report).unwrap();
                assert_eq!(asked.rumble, (0, 0));
                for effect in [asked.left_trigger, asked.right_trigger].into_iter().flatten() {
                    assert!(matches!(effect, Effect::Off | Effect::Vibration { .. }), "{effect:?}");
                }
            }
        }
    }

    #[test]
    fn the_triggers_are_read_for_whoever_needs_to_know_if_they_are_held() {
        let (rig, state) = rig(Link::Usb, true, true);
        state.borrow_mut().triggers = [7, 200];
        assert_eq!(rig.sensors().unwrap().triggers(), Some([7, 200]));
        let (bare, _) = super::tests::rig(Link::Usb, true, false);
        assert_eq!(bare.sensors(), None);
    }

    #[test]
    fn a_wrong_number_of_levels_is_refused() {
        let (mut rig, state) = rig(Link::Usb, true, true);
        assert!(rig.apply(&[0, 0, 0, 0]).is_err());
        assert!(rig.apply(&[]).is_err());
        assert!(state.borrow().reports.is_empty());
    }
}
