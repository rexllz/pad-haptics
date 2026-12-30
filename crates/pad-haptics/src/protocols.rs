//! The vendor protocols this program speaks. Makers are named in this file and in each
//! protocol's own module, and nowhere else in the program: everything general goes through
//! this list and decides by what a controller declares.

use crate::discover::{Channel, Pad};
use crate::journal::Journal;
use crate::rig::Rig;
use crate::{Args, dualsense, flydigi, quad};

/// What runs the tools a protocol brings for `pad-haptics channel`, and their usage.
pub type Tools = (fn(Args) -> Result<(), String>, &'static str);

/// A controller opened for driving, or why it could not be. `None` when the controller is
/// not one of the protocol that was asked.
pub type Opened = Option<Result<Box<dyn Rig>, String>>;

/// One vendor protocol, as the general parts see it.
pub struct Protocol {
    /// Whether a raw channel speaks it.
    pub speaks: fn(&Channel) -> bool,
    /// What `probe` says under such a channel: what the protocol reaches, and the command
    /// that uses it.
    pub reaches: &'static str,
    /// What `probe` says under the controller's own sound card, where the protocol plays
    /// waveforms through it.
    pub through_card: Option<&'static str>,
    pub open: fn(&Pad, &Journal) -> Opened,
    pub tools: Option<Tools>,
}

fn boxed<R: Rig + 'static>(opened: Result<R, String>) -> Result<Box<dyn Rig>, String> {
    opened.map(|rig| Box::new(rig) as Box<dyn Rig>)
}

fn open_quad(pad: &Pad, journal: &Journal) -> Opened {
    quad::rig::open(pad, journal).map(boxed)
}

fn open_dualsense(pad: &Pad, journal: &Journal) -> Opened {
    dualsense::open(pad, journal).map(boxed)
}

fn open_flydigi(pad: &Pad, journal: &Journal) -> Opened {
    flydigi::open(pad, journal).map(boxed)
}

/// Every protocol, in the order they are tried. A new one is added here and nowhere else.
pub const ALL: [Protocol; 3] = [
    Protocol {
        speaks: quad::is_channel,
        reaches: "four motors over this channel (grips and triggers): pad-haptics channel verify",
        through_card: None,
        open: open_quad,
        tools: Some((quad::run, quad::USAGE)),
    },
    Protocol {
        speaks: dualsense::is_channel,
        reaches: "DualSense, a motor in each trigger: pad-haptics listen",
        through_card: Some("its last two channels move the coils in the grips: pad-haptics listen"),
        open: open_dualsense,
        tools: None,
    },
    Protocol {
        speaks: flydigi::is_channel,
        reaches: "Flydigi Apex 6, coils in the grips where it says it has them: pad-haptics listen",
        through_card: None,
        open: open_flydigi,
        tools: None,
    },
];

/// Whether any protocol of `protocols` speaks `channel`.
pub fn known(protocols: &[Protocol], channel: &Channel) -> bool {
    protocols.iter().any(|protocol| (protocol.speaks)(channel))
}

/// The tools that serve what is connected: those of the first protocol that brings some and
/// whose channel one of `pads` has.
pub fn tools_for(protocols: &[Protocol], pads: &[Pad]) -> Option<Tools> {
    protocols
        .iter()
        .filter(|protocol| pads.iter().flat_map(|pad| pad.channels.iter()).any(protocol.speaks))
        .find_map(|protocol| protocol.tools)
}

/// The way of the first protocol that takes `pad` to drive it. `None` when none does.
pub fn open(protocols: &[Protocol], pad: &Pad, journal: &Journal) -> Opened {
    protocols.iter().find_map(|protocol| (protocol.open)(pad, journal))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_controller_is_opened_by_the_first_protocol_that_takes_it() {
        fn passes(_: &Pad, _: &Journal) -> Opened {
            None
        }
        fn takes(_: &Pad, _: &Journal) -> Opened {
            Some(Err("second".to_string()))
        }
        fn too_late(_: &Pad, _: &Journal) -> Opened {
            Some(Err("third".to_string()))
        }
        fn never(_: &Channel) -> bool {
            false
        }
        let protocol = |open: fn(&Pad, &Journal) -> Opened| Protocol {
            speaks: never,
            reaches: "",
            through_card: None,
            open,
            tools: None,
        };
        let pad = Pad {
            key: std::path::PathBuf::from("/sys/devices/made-up"),
            name: "made-up".to_string(),
            ff: Vec::new(),
            channels: Vec::new(),
        };
        let journal = Journal::off();
        let which = |protocols: &[Protocol]| open(protocols, &pad, &journal).map(|opened| opened.err());
        let three = [protocol(passes), protocol(takes), protocol(too_late)];
        assert_eq!(which(&three), Some(Some("second".to_string())));
        assert_eq!(which(&[protocol(passes)]), None, "a controller that no protocol takes");
        assert_eq!(which(&[]), None);
    }

    #[test]
    fn every_tool_is_reached_through_the_general_command() {
        for (_, usage) in ALL.iter().filter_map(|protocol| protocol.tools) {
            assert!(usage.starts_with("pad-haptics channel <command>"), "{usage}");
        }
        for protocol in &ALL {
            assert!(protocol.reaches.contains(": pad-haptics "), "{} names no command", protocol.reaches);
        }
    }
}
