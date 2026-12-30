//! The vendor channel of Flydigi's Apex 6 controllers, as far as vibration needs it.
//!
//! Unofficial and not connected with Flydigi. What is here comes from public descriptions
//! by people who measured their own controllers; `docs/protocol-flydigi.md` names them.
//! None of it has been tried on a controller by this project.
//!
//! Four things can be built, and nothing else:
//!
//! - two questions: what are you ([`ask_info`]), and has another program taken you over
//!   ([`ask_status`]);
//! - a switch: what the coils follow, the game's rumble or a stream ([`follow`]);
//! - one report of that stream ([`wave`]).
//!
//! The switch is kept in the controller's memory only. It is gone after a power cycle and
//! nothing is written to the controller's storage. While the grips follow the stream the
//! controller does not play a game's rumble, so whoever switches them over has to switch
//! them back on every way out.
//!
//! The same channel also stores settings and profiles, starts firmware updates, calibrates
//! and resets the controller. None of that has a builder here, and a frame that was not
//! built here cannot be sent: [`Cleared`] has no other way to come into being.

#![forbid(unsafe_code)]

/// USB vendor id of Flydigi.
pub const VENDOR: u32 = 0x37d7;
/// Product id of the Apex 6 family, on a cable and through its receiver alike.
pub const APEX_6: u32 = 0x2502;
/// Usage page and usage of the only collection on the channel's interface.
pub const CHANNEL: (u16, u16) = (0xffa0, 0x01);
/// Length of every report on the channel, in both directions. The reports carry no id.
pub const BODY: usize = 32;

/// Instants in one report of the stream.
pub const INSTANTS: usize = 8;
/// Instants the controller plays in a second.
pub const RATE: u32 = 1_000;
/// The stream starts this many milliseconds after the switch: the pause the vendor's own
/// program leaves.
pub const SETTLE_MS: u64 = 94;
/// The controller drops a request that is the same as the one before it and comes sooner
/// than this many milliseconds. Reports of the stream are exempt.
pub const SAME_AGAIN_MS: u64 = 100;

/// The strongest sample a grip is given, as a distance from rest out of 127. It is the
/// strongest the vendor's own program was seen to send. Nobody has published what the
/// coils take for long, so this project does not go further.
pub const GRIP_MOST: u8 = 122;
/// The same for the triggers, whose coils are smaller.
pub const TRIGGER_MOST: u8 = 46;

const HEAD: [u8; 2] = [0x5a, 0xa5];
/// Where the payload of a request starts.
const PAYLOAD: usize = 4;
/// The last byte: the sum of everything between the head and itself.
const SUM: usize = BODY - 1;
/// A sample at which a coil rests.
const REST: u8 = 128;

/// The commands of the channel that this crate knows. There are many more.
mod command {
    pub const INFO: u8 = 0x01;
    pub const STATUS: u8 = 0x10;
    pub const FOLLOW: u8 = 0x53;
    pub const WAVE: u8 = 0x57;
}

/// A frame that may be sent: only the builders of this crate make one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cleared {
    /// What is written to the raw node: a zero for "no report id", then the report.
    bytes: [u8; 1 + BODY],
}

impl Cleared {
    /// The bytes to write to a raw HID node.
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// The report itself, as the controller sees it.
    pub fn body(&self) -> &[u8] {
        &self.bytes[1..]
    }

    /// Whether this is a report of the stream in which every coil rests.
    pub fn rests(&self) -> bool {
        let body = self.body();
        body[2] == command::WAVE && body[PAYLOAD + 1..PAYLOAD + 1 + 3 * INSTANTS].iter().all(|s| *s == REST)
    }
}

fn sum(body: &[u8]) -> u8 {
    body[2..SUM].iter().fold(0u8, |sum, byte| sum.wrapping_add(*byte))
}

/// `payload` is never longer than what a report holds: every caller is in this file.
fn frame(command: u8, payload: &[u8]) -> Cleared {
    let mut bytes = [0u8; 1 + BODY];
    let body = &mut bytes[1..];
    body[..2].copy_from_slice(&HEAD);
    body[2] = command;
    body[3] = payload.len() as u8 + 2;
    body[PAYLOAD..PAYLOAD + payload.len()].copy_from_slice(payload);
    body[SUM] = sum(body);
    Cleared { bytes }
}

/// Ask the controller what it is. It answers with what [`Info::read`] reads.
pub fn ask_info() -> Cleared {
    frame(command::INFO, &[])
}

/// Ask whether another program has taken the controller over. It answers with
/// [`Answer::Status`].
pub fn ask_status() -> Cleared {
    frame(command::STATUS, &[])
}

/// The two pairs of coils.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Coils {
    Grips,
    Triggers,
}

/// What a pair of coils follows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Follow {
    /// What the controller has stored for them. Out of the box that is the game's rumble.
    Stored,
    /// The stream of [`wave`].
    Stream,
}

/// Say what a pair of coils follows from now on, until the next such word or until the
/// controller is switched off.
///
/// Each of the four frames is sent as the vendor's own program sends it. What the bytes
/// after the first three mean is not published; they are not varied.
pub fn follow(coils: Coils, what: Follow) -> Cleared {
    // The first byte says "for now": the same command with a zero there changes what the
    // controller has stored, and is never built.
    const FOR_NOW: u8 = 0x01;
    const BOTH_TRIGGERS: u8 = 0x02;
    const BOTH_GRIPS: u8 = 0x12;
    match (coils, what) {
        (Coils::Grips, Follow::Stream) => frame(command::FOLLOW, &[FOR_NOW, BOTH_GRIPS, 0x02, 0x40, 0x00]),
        (Coils::Grips, Follow::Stored) => frame(command::FOLLOW, &[FOR_NOW, BOTH_GRIPS, 0x00]),
        (Coils::Triggers, Follow::Stream) => {
            frame(command::FOLLOW, &[FOR_NOW, BOTH_TRIGGERS, 0x03, 0x00, 0x40])
        }
        (Coils::Triggers, Follow::Stored) => frame(command::FOLLOW, &[FOR_NOW, BOTH_TRIGGERS, 0x00]),
    }
}

/// The first byte of a stream report, as the vendor's own program sends it: both grips
/// carry a waveform and the triggers do not.
const GRIPS_ONLY: u8 = 0x98;
/// The same with the trigger column, played by both triggers. Newer firmware plays it on
/// both whatever is asked, so both is what is always asked.
const GRIPS_AND_TRIGGERS: u8 = 0x9e;

/// Whether a sample for a grip is so small that the coil rests.
pub fn grip_rests(value: f32) -> bool {
    sample(value, GRIP_MOST) == REST
}

/// Whether a sample for the triggers is so small that the coils rest.
pub fn trigger_rests(value: f32) -> bool {
    sample(value, TRIGGER_MOST) == REST
}

/// A sample from -1 to 1 as the byte the controller takes, no further from rest than `most`.
fn sample(value: f32, most: u8) -> u8 {
    let value = if value.is_finite() { value.clamp(-1.0, 1.0) } else { 0.0 };
    (f32::from(REST) + (value * f32::from(most)).round()) as u8
}

fn wave_of(control: u8, triples: &[[u8; 3]; INSTANTS]) -> Cleared {
    let mut payload = [0u8; 1 + 3 * INSTANTS];
    payload[0] = control;
    for (at, triple) in triples.iter().enumerate() {
        payload[1 + 3 * at..4 + 3 * at].copy_from_slice(triple);
    }
    frame(command::WAVE, &payload)
}

/// One report of the stream: eight instants of the left and the right grip, and of the one
/// waveform both triggers share when `triggers` is given. Samples are -1 to 1; anything
/// else is brought into that range, and what is not a number is rest.
///
/// It only does something after [`follow`] has switched the coils to the stream.
pub fn wave(grips: &[[f32; 2]; INSTANTS], triggers: Option<&[f32; INSTANTS]>) -> Cleared {
    let mut triples = [[REST; 3]; INSTANTS];
    for (at, triple) in triples.iter_mut().enumerate() {
        if let Some(triggers) = triggers {
            triple[0] = sample(triggers[at], TRIGGER_MOST);
        }
        triple[1] = sample(grips[at][0], GRIP_MOST);
        triple[2] = sample(grips[at][1], GRIP_MOST);
    }
    wave_of(if triggers.is_some() { GRIPS_AND_TRIGGERS } else { GRIPS_ONLY }, &triples)
}

/// Whether the controller runs on its battery.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Power {
    Battery,
    Charging,
    Full,
    Other(u8),
}

/// What a controller says about itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Info {
    /// The number of the model and edition.
    pub model: u8,
    /// On a cable, as opposed to through the receiver.
    pub by_cable: bool,
    /// How full the battery is, 0 to 10.
    pub battery: u8,
    pub power: Power,
    /// Version of the main firmware, one digit in every four bits.
    pub firmware: u16,
    /// One bit for everything the controller has.
    pub has: u8,
}

/// Bits of [`Info::has`].
mod has {
    /// Coils in the triggers that take a waveform.
    pub const TRIGGER_COILS: u8 = 0x10;
    /// Coils in the grips, where other models have motors that turn.
    pub const GRIP_COILS: u8 = 0x80;
}

impl Info {
    /// Read the answer to [`ask_info`]. `None` for any other report and for one that is
    /// damaged.
    pub fn read(report: &[u8]) -> Option<Info> {
        match Answer::read(report)? {
            Answer::Info(info) => Some(info),
            _ => None,
        }
    }

    /// The grips take a waveform. Without this the stream must not be started.
    pub fn has_grip_coils(&self) -> bool {
        self.has & has::GRIP_COILS != 0
    }

    pub fn has_trigger_coils(&self) -> bool {
        self.has & has::TRIGGER_COILS != 0
    }

    /// The firmware version as the vendor writes it, such as 9.0.6.8.
    pub fn firmware_text(&self) -> String {
        let digit = |shift: u32| (self.firmware >> shift) & 0xf;
        format!("{}.{}.{}.{}", digit(12), digit(8), digit(4), digit(0))
    }
}

/// A report from the controller.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Answer {
    Info(Info),
    /// The answer to [`ask_status`].
    Status {
        /// Another program has taken the controller over through this channel. A game's
        /// rumble then reaches the controller by a way that cannot be watched.
        taken: bool,
        /// Its owner allows programs to take it over, in the vendor's own program.
        may_be_taken: bool,
    },
    /// The switch of [`follow`] was taken.
    Switched,
    /// The switch of [`follow`] was refused, with the controller's reason as a number.
    Refused(u8),
    /// Anything else the controller says on this channel, by its command. It also reports
    /// things nobody asked for.
    Other(u8),
}

impl Answer {
    /// Read one report. `None` when it is not a whole report of this channel.
    pub fn read(report: &[u8]) -> Option<Answer> {
        if report.len() != BODY || report[..2] != HEAD || !whole(report) {
            return None;
        }
        let command = report[2];
        // A refusal has no packet count, and its reason where the payload starts.
        let refused = report[3] == 0;
        Some(match command {
            command::INFO if !refused => Answer::Info(Info {
                model: report[5],
                by_cable: report[6] == 0,
                battery: report[11] & 0x0f,
                power: match report[11] >> 4 {
                    0 => Power::Battery,
                    1 => Power::Charging,
                    2 => Power::Full,
                    other => Power::Other(other),
                },
                firmware: u16::from_be_bytes([report[15], report[16]]),
                has: report[29],
            }),
            command::STATUS if !refused => {
                Answer::Status { taken: report[5] != 0, may_be_taken: report[9] != 0 }
            }
            command::FOLLOW if refused => Answer::Refused(report[5]),
            command::FOLLOW => Answer::Switched,
            other => Answer::Other(other),
        })
    }
}

/// Whether the sum of a report fits. The sum is the last byte, or it follows the payload
/// directly with nothing but zeros after it: the controller sends both forms.
fn whole(report: &[u8]) -> bool {
    if sum(report) == report[SUM] {
        return true;
    }
    let Some(last) = report.iter().rposition(|byte| *byte != 0) else {
        return false;
    };
    last > PAYLOAD && report[2..last].iter().fold(0u8, |sum, byte| sum.wrapping_add(*byte)) == report[last]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(text: &str) -> Vec<u8> {
        let digits: Vec<u8> =
            text.chars().filter(|c| !c.is_whitespace()).map(|c| c.to_digit(16).unwrap() as u8).collect();
        digits.chunks(2).map(|pair| pair[0] << 4 | pair[1]).collect()
    }

    // Frames the vendor's own program sends, from the public-domain fixtures of the
    // openflydigi project (tests/fixtures/apex6-lifecycle.json).
    const TRIGGERS_STORED: &str = "5aa553050102000000000000000000000000000000000000000000000000005b";
    const GRIPS_STREAM: &str = "5aa55307011202400000000000000000000000000000000000000000000000af";
    const GRIPS_STORED: &str = "5aa553050112000000000000000000000000000000000000000000000000006b";
    // What an Apex 6 Pro answered, through its receiver and on a cable
    // (tests/fixtures/apex6-hardware.json).
    const INFO_BY_RECEIVER: &str = "5aa50101009601000000000a45010090680509010900000142000010639f004e";
    const INFO_BY_CABLE: &str = "5aa50101009600000000001745010090680000010900000142000010639f004c";

    #[test]
    fn the_switches_are_the_frames_the_vendor_program_sends() {
        assert_eq!(follow(Coils::Triggers, Follow::Stored).body(), hex(TRIGGERS_STORED));
        assert_eq!(follow(Coils::Grips, Follow::Stream).body(), hex(GRIPS_STREAM));
        assert_eq!(follow(Coils::Grips, Follow::Stored).body(), hex(GRIPS_STORED));
        // Described by three sources; the sum is the same rule as above.
        let mut triggers_stream = hex("5aa553070102030040");
        triggers_stream.resize(BODY, 0);
        triggers_stream[SUM] = 0xa0;
        assert_eq!(follow(Coils::Triggers, Follow::Stream).body(), triggers_stream);
    }

    #[test]
    fn a_frame_is_written_after_a_zero_for_no_report_id() {
        let frame = follow(Coils::Grips, Follow::Stream);
        assert_eq!(frame.bytes().len(), 33);
        assert_eq!(frame.bytes()[0], 0);
        assert_eq!(&frame.bytes()[1..], frame.body());
    }

    #[test]
    fn the_question_is_a_command_without_payload() {
        let mut expected = hex("5aa50102");
        expected.resize(BODY, 0);
        expected[SUM] = 0x03;
        assert_eq!(ask_info().body(), expected);
    }

    #[test]
    fn reads_whether_another_program_has_taken_the_controller_over() {
        let mut expected = hex("5aa51002");
        expected.resize(BODY, 0);
        expected[SUM] = 0x12;
        assert_eq!(ask_status().body(), expected);

        // The payloads an Apex 6 Pro gave in each state (tests/fixtures/apex6-takeover.json).
        let answer = |payload: &str| {
            let mut report = hex("5aa5100100");
            report.extend(hex(payload));
            report.resize(BODY, 0);
            report[SUM] = sum(&report);
            Answer::read(&report)
        };
        let off = "00000000000000000000000000000000000000000000000000";
        let allowed = "00000000010000000000000000000000000000000000000000";
        let taken = "01000000010000000000000000000000000000000000000000";
        assert_eq!(answer(off), Some(Answer::Status { taken: false, may_be_taken: false }));
        assert_eq!(answer(allowed), Some(Answer::Status { taken: false, may_be_taken: true }));
        assert_eq!(answer(taken), Some(Answer::Status { taken: true, may_be_taken: true }));
    }

    #[test]
    fn a_report_of_rest_is_told_from_one_that_moves_a_coil() {
        assert!(wave(&[[0.0; 2]; 8], None).rests());
        assert!(wave(&[[0.004, -0.004]; 8], Some(&[0.01; 8])).rests(), "too small to move anything");
        assert!(!wave(&[[0.0, 0.005]; 8], None).rests());
        assert!(!wave(&[[0.0; 2]; 8], Some(&[0.0, 0.0, 0.0, 0.02, 0.0, 0.0, 0.0, 0.0])).rests());
        assert!(!follow(Coils::Grips, Follow::Stored).rests());
        assert!(grip_rests(0.004) && !grip_rests(0.005));
        assert!(trigger_rests(0.01) && !trigger_rests(0.011));
    }

    #[test]
    fn a_stream_report_is_laid_out_like_a_captured_one() {
        // Captured from the vendor's program by a third party: grips only, the trigger
        // column at rest, and the sum at the end.
        let captured = hex("5aa5571b98 806a95 807788 80857a 80926d 809d62 80a35c 80a15e 809669 0000 02");
        let triples: Vec<[u8; 3]> = captured[5..29].chunks(3).map(|t| [t[0], t[1], t[2]]).collect();
        assert_eq!(wave_of(GRIPS_ONLY, &triples.try_into().unwrap()).body(), captured);
    }

    #[test]
    fn samples_keep_to_what_the_vendor_program_was_seen_to_send() {
        let loud = [
            [1.0, -1.0],
            [7.0, -7.0],
            [f32::INFINITY, f32::NEG_INFINITY],
            [0.5, -0.5],
            [0.0; 2],
            [f32::NAN; 2],
            [0.004, -0.004],
            [1.0, 1.0],
        ];
        let grips_only = wave(&loud, None);
        let body = grips_only.body();
        assert_eq!(body[4], 0x98);
        let column = |body: &[u8], which: usize| -> Vec<u8> {
            (0..INSTANTS).map(|at| body[5 + 3 * at + which]).collect()
        };
        assert_eq!(column(body, 0), [128; 8], "no trigger waveform: the column rests");
        assert_eq!(column(body, 1), [250, 250, 128, 189, 128, 128, 128, 250]);
        assert_eq!(column(body, 2), [6, 6, 128, 67, 128, 128, 128, 250]);
        assert_eq!(body[29..31], [0, 0]);
        assert_eq!(body[SUM], sum(body));

        let with_triggers = wave(&[[0.0; 2]; 8], Some(&[1.0, -1.0, 9.0, -9.0, 0.5, f32::NAN, 0.0, -0.5]));
        let body = with_triggers.body();
        assert_eq!(body[4], 0x9e);
        assert_eq!(column(body, 0), [174, 82, 174, 82, 151, 128, 128, 105]);
        assert_eq!(column(body, 1), [128; 8]);
        assert_eq!(column(body, 2), [128; 8]);
    }

    #[test]
    fn reads_what_a_controller_says_about_itself() {
        let info = Info::read(&hex(INFO_BY_CABLE)).unwrap();
        assert_eq!(info.model, 150);
        assert!(info.by_cable);
        assert_eq!((info.battery, info.power), (7, Power::Charging));
        assert_eq!(info.firmware_text(), "9.0.6.8");
        assert!(info.has_grip_coils() && info.has_trigger_coils());

        let info = Info::read(&hex(INFO_BY_RECEIVER)).unwrap();
        assert!(!info.by_cable);
        assert_eq!((info.battery, info.power), (10, Power::Battery));
    }

    #[test]
    fn a_model_without_coils_says_so() {
        let mut report = hex(INFO_BY_CABLE);
        report[29] = 0x1f;
        report[SUM] = sum(&report);
        let info = Info::read(&report).unwrap();
        assert!(!info.has_grip_coils());
        assert!(info.has_trigger_coils());
    }

    #[test]
    fn a_damaged_or_foreign_report_is_not_read() {
        let good = hex(INFO_BY_CABLE);
        for at in 2..BODY {
            let mut damaged = good.clone();
            damaged[at] ^= 0x40;
            assert_eq!(Answer::read(&damaged), None, "byte {at}");
        }
        let mut other_head = good.clone();
        other_head[0] = 0x5b;
        assert_eq!(Answer::read(&other_head), None);
        assert_eq!(Answer::read(&good[..31]), None);
        assert_eq!(Answer::read(&[good.clone(), vec![0]].concat()), None);
        assert_eq!(Answer::read(&[0u8; BODY]), None);
    }

    #[test]
    fn the_sum_may_follow_the_payload_directly() {
        // The same answer in the short form: the sum after the last payload byte.
        let mut short = hex(INFO_BY_CABLE);
        short[30] = short[SUM];
        short[SUM] = 0;
        assert!(Info::read(&short).is_some());
    }

    #[test]
    fn answers_to_the_switch_are_told_apart() {
        let mut taken = hex("5aa5530100");
        taken.resize(BODY, 0);
        taken[SUM] = sum(&taken);
        assert_eq!(Answer::read(&taken), Some(Answer::Switched));

        let mut refused = hex("5aa553000001");
        refused.resize(BODY, 0);
        refused[SUM] = sum(&refused);
        assert_eq!(Answer::read(&refused), Some(Answer::Refused(1)));

        // What the controller reports unasked is passed over by its command.
        let mut unasked = hex("5aa5ef0100112233");
        unasked.resize(BODY, 0);
        unasked[SUM] = sum(&unasked);
        assert_eq!(Answer::read(&unasked), Some(Answer::Other(0xef)));
        // A refused question is not an answer to it.
        let mut no_info = hex("5aa501000001");
        no_info.resize(BODY, 0);
        no_info[SUM] = sum(&no_info);
        assert_eq!(Info::read(&no_info), None);
    }

    #[test]
    fn nothing_can_be_built_that_stores_or_updates_anything() {
        let mut built = vec![ask_info(), ask_status()];
        for coils in [Coils::Grips, Coils::Triggers] {
            for what in [Follow::Stored, Follow::Stream] {
                built.push(follow(coils, what));
            }
        }
        built.push(wave(&[[0.3, -0.3]; 8], None));
        built.push(wave(&[[0.3, -0.3]; 8], Some(&[0.2; 8])));
        // The whole of what the switch may say, payload byte for byte.
        let switches: [&[u8]; 4] = [
            &[0x01, 0x12, 0x02, 0x40, 0x00],
            &[0x01, 0x12, 0x00],
            &[0x01, 0x02, 0x03, 0x00, 0x40],
            &[0x01, 0x02, 0x00],
        ];
        for frame in &built {
            let body = frame.body();
            assert_eq!(body.len(), BODY);
            assert_eq!(body[..2], HEAD);
            assert_eq!(body[SUM], sum(body));
            let payload = &body[PAYLOAD..PAYLOAD + body[3] as usize - 2];
            assert!(body[PAYLOAD + payload.len()..SUM].iter().all(|byte| *byte == 0));
            match body[2] {
                0x01 | 0x10 => assert!(payload.is_empty(), "a question carries nothing"),
                0x53 => {
                    assert_eq!(payload[0], 0x01, "for now, never what is stored");
                    assert!(switches.contains(&payload), "{payload:02x?}");
                }
                0x57 => assert!(matches!(payload[0], 0x98 | 0x9e)),
                other => panic!("command {other:#04x} is not one of the four"),
            }
        }
    }
}
