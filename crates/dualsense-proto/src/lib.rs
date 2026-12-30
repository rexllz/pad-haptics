//! Sony DualSense controllers (and the DualSense Edge), as far as this project needs them:
//! the few reports it sends to a real one, and what it takes to stand in for one.
//!
//! This crate does no I/O. See `docs/protocol-dualsense.md` for where each fact comes from.
//!
//! # Safety model
//!
//! There is no way to build an arbitrary report for a real controller. [`triggers`] sets what
//! the two triggers do and [`back_to_sound`] sets nothing at all; both give a [`Cleared`]
//! report, and nothing else does. Neither can carry a rumble value, a light, a volume, a
//! power setting, and there is no feature report in this crate that is written to a
//! controller: firmware, pairing and calibration are out of reach. Of the trigger modes only
//! the ones Sony's own tools use are built; the debug modes, which leave a trigger unusable
//! until the controller is reset, cannot be.
//!
//! The other half of the crate is for standing in for a DualSense towards a game: reading
//! what the game asks for ([`asked`]), saying what the sticks and buttons do ([`input`]) and
//! answering the three questions the kernel asks of a new controller ([`feature`]). None of
//! that is ever sent to a real controller.

#![forbid(unsafe_code)]

/// Sony's USB vendor id.
pub const VENDOR: u32 = 0x054c;
/// Product ids of the DualSense and the DualSense Edge.
pub const DUALSENSE: u32 = 0x0ce6;
pub const DUALSENSE_EDGE: u32 = 0x0df2;

pub fn is_dualsense(vendor: u32, product: u32) -> bool {
    vendor == VENDOR && (product == DUALSENSE || product == DUALSENSE_EDGE)
}

/// How a controller is connected. The reports say the same in both cases and are wrapped
/// differently.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Link {
    Usb,
    Bluetooth,
}

impl Link {
    /// From the bus number the kernel gives a HID device (`BUS_USB`, `BUS_BLUETOOTH`).
    pub fn from_bus(bus: u16) -> Option<Link> {
        match bus {
            0x03 => Some(Link::Usb),
            0x05 => Some(Link::Bluetooth),
            _ => None,
        }
    }

    /// The bus number the kernel uses for it.
    pub fn bus(self) -> u16 {
        match self {
            Link::Usb => 0x03,
            Link::Bluetooth => 0x05,
        }
    }
}

/// The report that carries everything this crate builds for a controller on `link`: its id
/// and its length without the id. A channel that does not declare an output report with
/// this id and at least this length is not a DualSense's, whatever its numbers say.
pub fn written(link: Link) -> (u8, usize) {
    match link {
        Link::Usb => (id::OUTPUT_USB, OUTPUT_USB_LEN - 1),
        Link::Bluetooth => (id::STATE_BLUETOOTH, STATE_BLUETOOTH_LEN - 1),
    }
}

/// Report ids.
mod id {
    pub const INPUT_USB: u8 = 0x01;
    pub const OUTPUT_USB: u8 = 0x02;
    /// Input and output over Bluetooth share one number.
    pub const STATE_BLUETOOTH: u8 = 0x31;
    pub const CALIBRATION: u8 = 0x05;
    pub const PAIRING: u8 = 0x09;
    pub const FIRMWARE: u8 = 0x20;
}

/// The part of an output report that is the same on both links, and where things are in it.
mod out {
    pub const LEN: usize = 47;
    pub const FLAGS_0: usize = 0;
    pub const MOTOR_RIGHT: usize = 2;
    pub const MOTOR_LEFT: usize = 3;
    pub const RIGHT_TRIGGER: usize = 10;
    pub const LEFT_TRIGGER: usize = 21;
    pub const FLAGS_2: usize = 38;

    /// Bits of the first flag byte: the two motor values count, and the two trigger blocks
    /// count. The bit between them (0x02) makes the coils take the motor values instead of
    /// sound; this crate never sets it.
    pub const MOTORS: u8 = 0x01;
    pub const SET_RIGHT_TRIGGER: u8 = 0x04;
    pub const SET_LEFT_TRIGGER: u8 = 0x08;
    /// Bit of the third flag byte: the two motor values count, in the newer scaling.
    pub const MOTORS_2: u8 = 0x04;
}

/// Lengths of whole reports, report id included.
pub const OUTPUT_USB_LEN: usize = 1 + out::LEN;
pub const STATE_BLUETOOTH_LEN: usize = 78;
pub const INPUT_USB_LEN: usize = 64;
/// Where the shared part starts in a Bluetooth output report: after the id, the sequence
/// byte and a tag.
const BLUETOOTH_OUT_AT: usize = 3;
/// The tag Sony's driver puts in every Bluetooth output report.
const BLUETOOTH_OUT_TAG: u8 = 0x10;
/// Where the state starts in a Bluetooth input report.
const BLUETOOTH_IN_AT: usize = 2;

/// A byte that is counted into the checksum before the report, one for every direction.
mod seed {
    pub const INPUT: u8 = 0xa1;
    pub const OUTPUT: u8 = 0xa2;
    pub const FEATURE: u8 = 0xa3;
}

/// The checksum of everything sent over Bluetooth: the common CRC-32, over one byte that
/// tells the direction and then the report without its last four bytes.
fn crc32(parts: &[&[u8]]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for byte in parts.iter().flat_map(|part| part.iter()) {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            crc = if crc & 1 == 1 { (crc >> 1) ^ 0xedb8_8320 } else { crc >> 1 };
        }
    }
    !crc
}

/// Put the checksum into the last four bytes of `report`.
fn seal(seed: u8, report: &mut [u8]) {
    let body = report.len() - 4;
    let crc = crc32(&[&[seed], &report[..body]]);
    report[body..].copy_from_slice(&crc.to_le_bytes());
}

fn sealed(seed: u8, report: &[u8]) -> bool {
    let Some(body) = report.len().checked_sub(4) else {
        return false;
    };
    crc32(&[&[seed], &report[..body]]).to_le_bytes() == report[body..]
}

/// Positions along the travel of a trigger: 0 is released, 9 is all the way down.
pub const ZONES: usize = 10;

/// The position a trigger reading of 0 to 255 falls into.
pub fn zone(reading: u8) -> usize {
    usize::from(reading) * ZONES / 256
}

/// Trigger modes. Only these are ever built; a block with any other number is read as
/// [`Effect::Other`].
mod mode {
    pub const OFF: u8 = 0x05;
    /// What older tools send for "off".
    pub const OFF_OLD: u8 = 0x00;
    pub const FEEDBACK: u8 = 0x21;
    pub const WEAPON: u8 = 0x25;
    pub const VIBRATION: u8 = 0x26;
}

/// Bytes of one trigger block: the mode and ten values.
pub const TRIGGER_BLOCK: usize = 11;

/// What a trigger is told to do against the finger, of the things this project sends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trigger {
    /// Move freely.
    Off,
    /// Shake from position `from` (0 to 9) to the end of the travel, `amplitude` 1 to 8,
    /// `hz` times a second.
    Vibration { from: u8, amplitude: u8, hz: u8 },
}

/// Why a trigger effect was not built.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refused {
    /// A position beyond the end of the travel.
    Position,
    /// An amplitude that is not 1 to 8.
    Amplitude,
    /// No frequency.
    Frequency,
}

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Refused::Position => "a trigger position is 0 to 9",
            Refused::Amplitude => "a trigger amplitude is 1 to 8",
            Refused::Frequency => "a trigger frequency is 1 to 255 a second",
        })
    }
}

/// Ten values of 1 to 8, one for every position, as a block stores them: which positions
/// have one, and three bits each for the value less one. 0 means the position has none.
fn pack_zones(values: [u8; ZONES]) -> [u8; 6] {
    let mut which: u16 = 0;
    let mut packed: u32 = 0;
    for (position, value) in values.iter().enumerate() {
        if *value > 0 {
            which |= 1 << position;
            packed |= u32::from(value - 1) << (3 * position);
        }
    }
    let mut bytes = [0u8; 6];
    bytes[..2].copy_from_slice(&which.to_le_bytes());
    bytes[2..].copy_from_slice(&packed.to_le_bytes());
    bytes
}

fn unpack_zones(bytes: &[u8]) -> [u8; ZONES] {
    let which = u16::from_le_bytes([bytes[0], bytes[1]]);
    let packed = u32::from_le_bytes([bytes[2], bytes[3], bytes[4], bytes[5]]);
    std::array::from_fn(|position| {
        if which >> position & 1 == 1 { ((packed >> (3 * position)) & 7) as u8 + 1 } else { 0 }
    })
}

impl Trigger {
    /// The eleven bytes that say this to a trigger.
    pub fn block(self) -> Result<[u8; TRIGGER_BLOCK], Refused> {
        let mut block = [0u8; TRIGGER_BLOCK];
        match self {
            Trigger::Off => block[0] = mode::OFF,
            Trigger::Vibration { from, amplitude, hz } => {
                if usize::from(from) >= ZONES {
                    return Err(Refused::Position);
                }
                if !(1..=8).contains(&amplitude) {
                    return Err(Refused::Amplitude);
                }
                if hz == 0 {
                    return Err(Refused::Frequency);
                }
                block[0] = mode::VIBRATION;
                let zones =
                    std::array::from_fn(|position| if position >= usize::from(from) { amplitude } else { 0 });
                block[1..7].copy_from_slice(&pack_zones(zones));
                block[9] = hz;
            }
        }
        Ok(block)
    }
}

/// A report that may be sent to a real controller.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cleared {
    bytes: Vec<u8>,
}

impl Cleared {
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }
}

/// Wrap the shared part of an output report for `link`. `count` numbers the reports sent
/// over Bluetooth; only its lowest four bits are used.
fn wrap(link: Link, count: u8, shared: &[u8; out::LEN]) -> Cleared {
    let bytes = match link {
        Link::Usb => {
            let mut bytes = vec![0u8; OUTPUT_USB_LEN];
            bytes[0] = id::OUTPUT_USB;
            bytes[1..].copy_from_slice(shared);
            bytes
        }
        Link::Bluetooth => {
            let mut bytes = vec![0u8; STATE_BLUETOOTH_LEN];
            bytes[0] = id::STATE_BLUETOOTH;
            bytes[1] = (count & 0x0f) << 4;
            bytes[2] = BLUETOOTH_OUT_TAG;
            bytes[BLUETOOTH_OUT_AT..BLUETOOTH_OUT_AT + out::LEN].copy_from_slice(shared);
            seal(seed::OUTPUT, &mut bytes);
            bytes
        }
    };
    Cleared { bytes }
}

/// Say what the triggers do. `None` leaves a trigger as it is. Nothing else about the
/// controller is touched.
pub fn triggers(
    link: Link,
    count: u8,
    left: Option<Trigger>,
    right: Option<Trigger>,
) -> Result<Cleared, Refused> {
    let mut shared = [0u8; out::LEN];
    if let Some(left) = left {
        shared[out::FLAGS_0] |= out::SET_LEFT_TRIGGER;
        shared[out::LEFT_TRIGGER..out::LEFT_TRIGGER + TRIGGER_BLOCK].copy_from_slice(&left.block()?);
    }
    if let Some(right) = right {
        shared[out::FLAGS_0] |= out::SET_RIGHT_TRIGGER;
        shared[out::RIGHT_TRIGGER..out::RIGHT_TRIGGER + TRIGGER_BLOCK].copy_from_slice(&right.block()?);
    }
    Ok(wrap(link, count, &shared))
}

/// A report that sets nothing. A controller that was last told to rumble keeps its coils
/// away from the sound channels until a report arrives that does not ask for rumble; this
/// is that report.
pub fn back_to_sound(link: Link, count: u8) -> Cleared {
    wrap(link, count, &[0u8; out::LEN])
}

/// What a trigger block asks for, read from a game's report.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Effect {
    Off,
    /// Push back with a strength of 1 to 8 at every position that has one (0: none).
    Feedback {
        zones: [u8; ZONES],
    },
    /// A step between two positions, as when a gun's trigger gives way, strength 1 to 8.
    Weapon {
        start: u8,
        end: u8,
        strength: u8,
    },
    /// Shake with an amplitude of 1 to 8 at every position that has one, `hz` times a second.
    Vibration {
        zones: [u8; ZONES],
        hz: u8,
    },
    /// A mode this project does not act on, by its number.
    Other(u8),
}

impl Effect {
    /// Read one trigger block. Shorter input is no block.
    pub fn read(block: &[u8]) -> Option<Effect> {
        let block: &[u8; TRIGGER_BLOCK] = block.get(..TRIGGER_BLOCK)?.try_into().ok()?;
        Some(match block[0] {
            mode::OFF | mode::OFF_OLD => Effect::Off,
            mode::FEEDBACK => Effect::Feedback { zones: unpack_zones(&block[1..7]) },
            mode::VIBRATION => Effect::Vibration { zones: unpack_zones(&block[1..7]), hz: block[9] },
            mode::WEAPON => {
                let which = u16::from_le_bytes([block[1], block[2]]);
                // Two positions are marked: where the step starts and where it ends.
                let start = which.trailing_zeros();
                let end = 15u32.saturating_sub(which.leading_zeros());
                if which.count_ones() != 2 || end as usize >= ZONES {
                    return Some(Effect::Other(mode::WEAPON));
                }
                Effect::Weapon { start: start as u8, end: end as u8, strength: (block[3] & 7) + 1 }
            }
            other => Effect::Other(other),
        })
    }
}

/// What an output report asks of a controller, as far as this project acts on it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Asked {
    /// The heavy (left) and the light (right) motor, 0 to 255. A report that does not ask
    /// for rumble ends it, as on the controller itself.
    pub rumble: (u8, u8),
    /// What each trigger is to do from now on. `None`: as before.
    pub left_trigger: Option<Effect>,
    pub right_trigger: Option<Effect>,
}

/// Read an output report as a game sends it to a DualSense on `link`. `None` when it is
/// not one: another report, too short, or damaged on the way.
pub fn asked(link: Link, report: &[u8]) -> Option<Asked> {
    let shared = match link {
        // The kernel sends 63 bytes and other programs 48; both start the same.
        Link::Usb if report.first() == Some(&id::OUTPUT_USB) => report.get(1..1 + out::LEN)?,
        Link::Bluetooth
            if report.first() == Some(&id::STATE_BLUETOOTH)
                && report.len() == STATE_BLUETOOTH_LEN
                && sealed(seed::OUTPUT, report) =>
        {
            &report[BLUETOOTH_OUT_AT..BLUETOOTH_OUT_AT + out::LEN]
        }
        _ => return None,
    };
    let flags = shared[out::FLAGS_0];
    let rumbles = flags & out::MOTORS != 0 || shared[out::FLAGS_2] & out::MOTORS_2 != 0;
    let trigger = |set: u8, at: usize| {
        if flags & set != 0 { Effect::read(&shared[at..at + TRIGGER_BLOCK]) } else { None }
    };
    Some(Asked {
        rumble: if rumbles { (shared[out::MOTOR_LEFT], shared[out::MOTOR_RIGHT]) } else { (0, 0) },
        left_trigger: trigger(out::SET_LEFT_TRIGGER, out::LEFT_TRIGGER),
        right_trigger: trigger(out::SET_RIGHT_TRIGGER, out::RIGHT_TRIGGER),
    })
}

/// Buttons, as bits of [`Controls::buttons`].
pub mod button {
    pub const SQUARE: u32 = 1 << 4;
    pub const CROSS: u32 = 1 << 5;
    pub const CIRCLE: u32 = 1 << 6;
    pub const TRIANGLE: u32 = 1 << 7;
    pub const L1: u32 = 1 << 8;
    pub const R1: u32 = 1 << 9;
    /// The triggers as buttons; how far they are pressed is in [`super::Controls`].
    pub const L2: u32 = 1 << 10;
    pub const R2: u32 = 1 << 11;
    pub const CREATE: u32 = 1 << 12;
    pub const OPTIONS: u32 = 1 << 13;
    pub const L3: u32 = 1 << 14;
    pub const R3: u32 = 1 << 15;
    pub const PS: u32 = 1 << 16;
    pub const TOUCHPAD: u32 = 1 << 17;
    /// Every bit that is a button.
    pub const ALL: u32 = 0x0003_fff0;
}

/// What sticks, triggers and buttons say at one moment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Controls {
    /// Left stick and right stick, x then y. 0x80 is the middle; x grows to the right and y
    /// towards the player.
    pub sticks: [u8; 4],
    /// How far the left and the right trigger are pressed.
    pub triggers: [u8; 2],
    /// Where the directional pad points: 0 is up, then clockwise in eighths of a turn.
    /// `None`: nowhere.
    pub hat: Option<u8>,
    /// Bits of [`button`].
    pub buttons: u32,
}

impl Controls {
    /// Nothing touched.
    pub const REST: Controls = Controls { sticks: [0x80; 4], triggers: [0; 2], hat: None, buttons: 0 };
}

/// What a resting controller reports where this crate has nothing to say.
mod rest {
    /// Counts the accelerometer reports for the pull of the earth.
    pub const ONE_G: i16 = 8_192;
    /// "No finger" for a touch point.
    pub const NO_TOUCH: u8 = 0x80;
    /// What a trigger reports about itself with no effect on it.
    pub const TRIGGER_FREE: u8 = 0x09;
    /// Battery full, on a cable.
    pub const POWER: u8 = 0x2a;
    /// Connected by USB with data, nothing plugged into the headset jack.
    pub const PLUGS: u8 = 0x08;
    /// The sensor clock counts a third of a microsecond.
    pub const TICKS_PER_MICRO: u64 = 3;
}

/// The input report that says `controls`. `count` numbers the reports and `micros` is the
/// time since the first one; a game takes the pace of the controller from them.
pub fn input(link: Link, controls: &Controls, count: u32, micros: u64) -> Vec<u8> {
    let mut state = [0u8; INPUT_USB_LEN - 1];
    state[0..4].copy_from_slice(&controls.sticks);
    state[4..6].copy_from_slice(&controls.triggers);
    state[6] = count as u8;
    let buttons = controls.buttons & button::ALL;
    // Eight means that the directional pad points nowhere.
    state[7] = controls.hat.filter(|hat| *hat < 8).unwrap_or(8) | buttons as u8;
    state[8] = (buttons >> 8) as u8;
    state[9] = (buttons >> 16) as u8;
    state[11..15].copy_from_slice(&count.to_le_bytes());
    // Lying still on a table: no turning, and the pull of the earth on one axis.
    state[23..25].copy_from_slice(&rest::ONE_G.to_le_bytes());
    let ticks = (micros.wrapping_mul(rest::TICKS_PER_MICRO)) as u32;
    state[27..31].copy_from_slice(&ticks.to_le_bytes());
    state[32] = rest::NO_TOUCH;
    state[36] = rest::NO_TOUCH;
    state[41] = rest::TRIGGER_FREE;
    state[42] = rest::TRIGGER_FREE;
    state[48..52].copy_from_slice(&ticks.to_le_bytes());
    state[52] = rest::POWER;
    state[53] = rest::PLUGS;
    match link {
        Link::Usb => {
            let mut report = vec![0u8; INPUT_USB_LEN];
            report[0] = id::INPUT_USB;
            report[1..].copy_from_slice(&state);
            report
        }
        Link::Bluetooth => {
            let mut report = vec![0u8; STATE_BLUETOOTH_LEN];
            report[0] = id::STATE_BLUETOOTH;
            report[BLUETOOTH_IN_AT..BLUETOOTH_IN_AT + state.len()].copy_from_slice(&state);
            seal(seed::INPUT, &mut report);
            report
        }
    }
}

/// The firmware generation a stand-in claims. From this one on, both the kernel and SDL send
/// rumble values in the newer scaling, where 255 is the most; older ones get values that
/// mean about twice as much.
const CLAIMED_UPDATE: u16 = 0x0224;

/// The answer to one of the three questions the kernel asks of a new controller: who it is
/// (`address`, six bytes that no other connected controller has), what firmware it runs,
/// and how its motion sensors were calibrated. `None` for every other question: a stand-in
/// has no firmware to update and no pairing to change.
pub fn feature(link: Link, id: u8, address: [u8; 6]) -> Option<Vec<u8>> {
    let mut answer = match id {
        id::PAIRING => {
            let mut answer = vec![0u8; 20];
            answer[1..7].copy_from_slice(&address);
            answer
        }
        id::FIRMWARE => {
            let mut answer = vec![0u8; 64];
            answer[44..46].copy_from_slice(&CLAIMED_UPDATE.to_le_bytes());
            answer
        }
        id::CALIBRATION => {
            let mut answer = vec![0u8; 41];
            // No bias. Every axis reads plus and minus the same count, so that the kernel
            // divides by something: turning at 512 degrees a second reads 8192, and so
            // does the pull of the earth.
            let mut put = |at: usize, value: i16| answer[at..at + 2].copy_from_slice(&value.to_le_bytes());
            for axis in 0..3 {
                put(7 + 4 * axis, rest::ONE_G);
                put(9 + 4 * axis, -rest::ONE_G);
                put(23 + 4 * axis, rest::ONE_G);
                put(25 + 4 * axis, -rest::ONE_G);
            }
            put(19, 512);
            put(21, 512);
            answer
        }
        _ => return None,
    };
    answer[0] = id;
    if link == Link::Bluetooth {
        seal(seed::FEATURE, &mut answer);
    }
    Some(answer)
}

/// The name a DualSense gives itself; games and the kernel show it.
pub const NAME: &str = "DualSense Wireless Controller";

/// What a stand-in says about its reports, in the notation of the HID standard: the same
/// reports with the same numbers and lengths as a DualSense on `link`. It is written here
/// from the lengths of the reports, not taken from a controller, and it leaves out every
/// report a stand-in does not answer.
pub fn descriptor(link: Link) -> Vec<u8> {
    // Short items of the HID standard: a tag and one or two bytes of data.
    const USAGE_PAGE: u8 = 0x05;
    const USAGE_PAGE_WIDE: u8 = 0x06;
    const USAGE: u8 = 0x09;
    const USAGE_MIN: u8 = 0x19;
    const USAGE_MAX: u8 = 0x29;
    const LOGICAL_MIN: u8 = 0x15;
    const LOGICAL_MAX: u8 = 0x25;
    const LOGICAL_MAX_WIDE: u8 = 0x26;
    const PHYSICAL_MIN: u8 = 0x35;
    const PHYSICAL_MAX_WIDE: u8 = 0x46;
    const UNIT: u8 = 0x65;
    const REPORT_SIZE: u8 = 0x75;
    const REPORT_COUNT: u8 = 0x95;
    const REPORT_ID: u8 = 0x85;
    const COLLECTION: u8 = 0xa1;
    const END_COLLECTION: u8 = 0xc0;
    const INPUT: u8 = 0x81;
    const OUTPUT: u8 = 0x91;
    const FEATURE: u8 = 0xb1;
    // Data of those items.
    const GENERIC_DESKTOP: u8 = 0x01;
    const BUTTONS: u8 = 0x09;
    const GAME_PAD: u8 = 0x05;
    const HAT_SWITCH: u8 = 0x39;
    const APPLICATION: u8 = 0x01;
    const VALUE: u8 = 0x02;
    const VALUE_OR_NONE: u8 = 0x42;
    const DEGREES: u8 = 0x14;
    /// Sticks and triggers, in the order a DualSense reports them: X, Y, Z, Rz, Rx, Ry.
    const AXES: [u8; 6] = [0x30, 0x31, 0x32, 0x35, 0x33, 0x34];

    let mut d: Vec<u8> = Vec::new();
    let vendor_page = |d: &mut Vec<u8>| d.extend([USAGE_PAGE_WIDE, 0x00, 0xff]);
    let bytes_of = |d: &mut Vec<u8>, usage: u8, count: u8| {
        d.extend([USAGE, usage, LOGICAL_MIN, 0, LOGICAL_MAX_WIDE, 0xff, 0x00]);
        d.extend([REPORT_SIZE, 8, REPORT_COUNT, count]);
    };

    d.extend([USAGE_PAGE, GENERIC_DESKTOP, USAGE, GAME_PAD, COLLECTION, APPLICATION]);

    match link {
        Link::Usb => {
            // Input: six axes, one byte that counts the reports, the directional pad, 15 buttons,
            // 13 more bits and 52 bytes for sensors, touch and status.
            d.extend([REPORT_ID, id::INPUT_USB]);
            for axis in AXES {
                d.extend([USAGE, axis]);
            }
            d.extend([
                LOGICAL_MIN,
                0,
                LOGICAL_MAX_WIDE,
                0xff,
                0x00,
                REPORT_SIZE,
                8,
                REPORT_COUNT,
                6,
                INPUT,
                VALUE,
            ]);
            vendor_page(&mut d);
            bytes_of(&mut d, 0x20, 1);
            d.extend([INPUT, VALUE]);
            d.extend([USAGE_PAGE, GENERIC_DESKTOP, USAGE, HAT_SWITCH, LOGICAL_MIN, 0, LOGICAL_MAX, 7]);
            d.extend([PHYSICAL_MIN, 0, PHYSICAL_MAX_WIDE, 0x3b, 0x01, UNIT, DEGREES]);
            d.extend([REPORT_SIZE, 4, REPORT_COUNT, 1, INPUT, VALUE_OR_NONE, UNIT, 0]);
            d.extend([USAGE_PAGE, BUTTONS, USAGE_MIN, 1, USAGE_MAX, 15, LOGICAL_MIN, 0, LOGICAL_MAX, 1]);
            d.extend([REPORT_SIZE, 1, REPORT_COUNT, 15, INPUT, VALUE]);
            vendor_page(&mut d);
            d.extend([USAGE, 0x21, REPORT_COUNT, 13, INPUT, VALUE]);
            bytes_of(&mut d, 0x22, 52);
            d.extend([INPUT, VALUE]);

            // Output: one report for everything a game asks of the controller.
            d.extend([REPORT_ID, id::OUTPUT_USB]);
            bytes_of(&mut d, 0x23, out::LEN as u8);
            d.extend([OUTPUT, VALUE]);
        }
        Link::Bluetooth => {
            // Over Bluetooth one number carries the state both ways, wrapped and with a
            // checksum at its end. What is in it is not declared, as on the controller.
            let wrapped = (STATE_BLUETOOTH_LEN - 1) as u8;
            vendor_page(&mut d);
            d.extend([REPORT_ID, id::STATE_BLUETOOTH]);
            bytes_of(&mut d, 0x21, wrapped);
            d.extend([INPUT, VALUE]);
            bytes_of(&mut d, 0x23, wrapped);
            d.extend([OUTPUT, VALUE]);
        }
    }

    // Features: the three that are answered.
    for (number, usage, length) in
        [(id::CALIBRATION, 0x33, 40), (id::PAIRING, 0x24, 19), (id::FIRMWARE, 0x26, 63)]
    {
        d.extend([REPORT_ID, number]);
        bytes_of(&mut d, usage, length);
        d.extend([FEATURE, VALUE]);
    }
    d.push(END_COLLECTION);
    d
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vibration(from: u8, amplitude: u8, hz: u8) -> Trigger {
        Trigger::Vibration { from, amplitude, hz }
    }

    #[test]
    fn knows_the_two_controllers_and_the_two_links() {
        assert!(is_dualsense(0x054c, 0x0ce6));
        assert!(is_dualsense(0x054c, 0x0df2));
        // The controller before it, and another maker with the same product number.
        assert!(!is_dualsense(0x054c, 0x09cc));
        assert!(!is_dualsense(0x045e, 0x0ce6));
        assert_eq!(Link::from_bus(3), Some(Link::Usb));
        assert_eq!(Link::from_bus(5), Some(Link::Bluetooth));
        assert_eq!(Link::from_bus(6), None);
        assert_eq!(Link::from_bus(Link::Bluetooth.bus()), Some(Link::Bluetooth));
    }

    #[test]
    fn the_checksum_is_the_common_one() {
        // The check value every description of CRC-32 gives.
        assert_eq!(crc32(&[b"123456789"]), 0xcbf4_3926);
        assert_eq!(crc32(&[b"1234", b"56789"]), 0xcbf4_3926, "in parts as in one piece");
        assert_eq!(crc32(&[]), 0);
        let mut report = [7u8; 12];
        seal(0xa2, &mut report);
        assert!(sealed(0xa2, &report));
        assert!(!sealed(0xa1, &report), "another direction is another checksum");
        report[3] ^= 1;
        assert!(!sealed(0xa2, &report));
        assert!(!sealed(0xa2, &[1, 2, 3]));
    }

    #[test]
    fn trigger_readings_fall_into_ten_positions() {
        assert_eq!(zone(0), 0);
        assert_eq!(zone(25), 0);
        assert_eq!(zone(26), 1);
        assert_eq!(zone(128), 5);
        assert_eq!(zone(255), 9);
    }

    #[test]
    fn vibration_is_written_as_the_tools_of_the_maker_write_it() {
        // From the released position, as strong as it gets, 40 times a second.
        assert_eq!(
            vibration(0, 8, 40).block(),
            Ok([0x26, 0xff, 0x03, 0xff, 0xff, 0xff, 0x3f, 0x00, 0x00, 0x28, 0x00])
        );
        // From the middle on, weakest: positions 5 to 9 are marked and every value is 0.
        assert_eq!(
            vibration(5, 1, 200).block(),
            Ok([0x26, 0xe0, 0x03, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xc8, 0x00])
        );
        // The last position alone, amplitude 3: bit 9, and 2 in bits 27 to 29.
        assert_eq!(
            vibration(9, 3, 1).block(),
            Ok([0x26, 0x00, 0x02, 0x00, 0x00, 0x00, 0x10, 0x00, 0x00, 0x01, 0x00])
        );
        assert_eq!(Trigger::Off.block(), Ok([0x05, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]));
    }

    #[test]
    fn effects_out_of_range_are_not_built() {
        assert_eq!(vibration(10, 4, 40).block(), Err(Refused::Position));
        assert_eq!(vibration(0, 0, 40).block(), Err(Refused::Amplitude));
        assert_eq!(vibration(0, 9, 40).block(), Err(Refused::Amplitude));
        assert_eq!(vibration(0, 4, 0).block(), Err(Refused::Frequency));
        assert_eq!(triggers(Link::Usb, 0, Some(vibration(0, 9, 40)), None), Err(Refused::Amplitude));
        assert_eq!(triggers(Link::Usb, 0, None, Some(vibration(12, 1, 40))), Err(Refused::Position));
        assert!(Refused::Amplitude.to_string().contains("1 to 8"));
    }

    #[test]
    fn no_block_that_can_be_built_has_a_mode_outside_the_two() {
        for from in 0..=9 {
            for amplitude in 1..=8 {
                for hz in [1, 40, 255] {
                    let block = vibration(from, amplitude, hz).block().unwrap();
                    assert_eq!(block[0], 0x26);
                    assert_eq!(block[2] & 0xfc, 0, "no position beyond the tenth");
                    assert_eq!(block[6] & 0xc0, 0, "no value beyond the tenth");
                    assert_eq!((block[7], block[8], block[10]), (0, 0, 0));
                }
            }
        }
    }

    #[test]
    fn a_trigger_report_over_usb_touches_the_triggers_and_nothing_else() {
        let report = triggers(Link::Usb, 0, Some(vibration(0, 8, 40)), Some(Trigger::Off)).unwrap();
        let bytes = report.bytes();
        assert_eq!(bytes.len(), 48);
        assert_eq!(bytes[0], 0x02);
        assert_eq!(bytes[1], 0x0c, "both trigger blocks count, and nothing else");
        assert_eq!(bytes[2], 0, "no light, no sound setting, no power setting");
        assert_eq!(bytes[39], 0);
        assert_eq!(&bytes[11..22], &[0x05, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0], "the right trigger first");
        assert_eq!(&bytes[22..33], &[0x26, 0xff, 0x03, 0xff, 0xff, 0xff, 0x3f, 0x00, 0x00, 0x28, 0x00]);
        assert!(bytes[3..11].iter().chain(&bytes[33..]).all(|b| *b == 0));

        let left_only = triggers(Link::Usb, 0, Some(Trigger::Off), None).unwrap();
        assert_eq!(left_only.bytes()[1], 0x08);
        assert!(left_only.bytes()[11..22].iter().all(|b| *b == 0), "the right trigger is left as it is");
        let right_only = triggers(Link::Usb, 0, None, Some(Trigger::Off)).unwrap();
        assert_eq!(right_only.bytes()[1], 0x04);
        assert!(right_only.bytes()[22..33].iter().all(|b| *b == 0));
    }

    #[test]
    fn no_report_that_can_be_built_asks_for_rumble() {
        for link in [Link::Usb, Link::Bluetooth] {
            let at = if link == Link::Usb { 1 } else { 3 };
            for report in [
                back_to_sound(link, 3),
                triggers(link, 3, None, None).unwrap(),
                triggers(link, 3, Some(vibration(0, 8, 255)), Some(vibration(9, 1, 1))).unwrap(),
            ] {
                let bytes = report.bytes();
                assert_eq!(bytes[at] & 0x03, 0, "the coils stay with the sound");
                assert_eq!(bytes[at + 38] & 0x04, 0);
                assert_eq!((bytes[at + 2], bytes[at + 3]), (0, 0), "no motor value");
                assert_eq!(bytes[at] & 0xf0, 0, "no volume, no sound routing");
                assert_eq!(bytes[at + 1], 0, "no light, no power setting");
            }
        }
    }

    #[test]
    fn the_report_that_gives_the_coils_back_to_the_sound_sets_nothing() {
        let report = back_to_sound(Link::Usb, 9);
        assert_eq!(report.bytes().len(), 48);
        assert_eq!(report.bytes()[0], 0x02);
        assert!(report.bytes()[1..].iter().all(|b| *b == 0));
    }

    #[test]
    fn over_bluetooth_a_report_is_numbered_tagged_and_checked() {
        let report = triggers(Link::Bluetooth, 0x25, Some(vibration(0, 8, 40)), None).unwrap();
        let bytes = report.bytes();
        assert_eq!(bytes.len(), 78);
        assert_eq!(bytes[0], 0x31);
        assert_eq!(bytes[1], 0x50, "the lowest four bits of the count, in the upper half");
        assert_eq!(bytes[2], 0x10);
        assert_eq!(bytes[3], 0x08);
        assert_eq!(&bytes[24..35], &[0x26, 0xff, 0x03, 0xff, 0xff, 0xff, 0x3f, 0x00, 0x00, 0x28, 0x00]);
        assert!(bytes[50..74].iter().all(|b| *b == 0));
        assert!(sealed(0xa2, bytes));
        // The same check as the kernel does it: over the direction byte and all but the end.
        let mut all = vec![0xa2];
        all.extend_from_slice(&bytes[..74]);
        assert_eq!(crc32(&[&all]).to_le_bytes(), bytes[74..]);
    }

    #[test]
    fn what_is_built_is_read_back_the_same() {
        for link in [Link::Usb, Link::Bluetooth] {
            let report = triggers(link, 1, Some(vibration(3, 5, 60)), Some(Trigger::Off)).unwrap();
            let asked = asked(link, report.bytes()).unwrap();
            assert_eq!(asked.rumble, (0, 0));
            assert_eq!(
                asked.left_trigger,
                Some(Effect::Vibration { zones: [0, 0, 0, 5, 5, 5, 5, 5, 5, 5], hz: 60 })
            );
            assert_eq!(asked.right_trigger, Some(Effect::Off));
            let nothing = super::asked(link, back_to_sound(link, 1).bytes()).unwrap();
            assert_eq!(nothing, Asked { rumble: (0, 0), left_trigger: None, right_trigger: None });
        }
    }

    /// An output report over USB with `flags` in its three flag bytes.
    fn usb_report(flags: [u8; 3], length: usize) -> Vec<u8> {
        let mut report = vec![0u8; length];
        report[0] = 0x02;
        report[1] = flags[0];
        report[2] = flags[1];
        report[39] = flags[2];
        report
    }

    #[test]
    fn rumble_is_read_in_both_ways_it_is_asked_for() {
        // As the kernel sends it to newer firmware: 63 bytes, the newer scaling.
        let mut report = usb_report([0x02, 0, 0x04], 63);
        report[3] = 40;
        report[4] = 200;
        assert_eq!(asked(Link::Usb, &report).unwrap().rumble, (200, 40), "heavy first: it is the left one");
        // As it is sent to older firmware: 48 bytes.
        let mut report = usb_report([0x03, 0, 0], 48);
        report[3] = 1;
        report[4] = 2;
        assert_eq!(asked(Link::Usb, &report).unwrap().rumble, (2, 1));
        // Values without the bit that makes them count: a light is set, the rumble ends.
        let mut report = usb_report([0x00, 0x04, 0], 48);
        report[3] = 99;
        report[4] = 99;
        assert_eq!(asked(Link::Usb, &report).unwrap().rumble, (0, 0));
    }

    #[test]
    fn every_trigger_effect_of_a_game_is_read() {
        let block = |bytes: [u8; 11]| Effect::read(&bytes).unwrap();
        // Push back from position 4 on, as hard as it gets.
        assert_eq!(
            block([0x21, 0xf0, 0x03, 0x00, 0xf0, 0xff, 0x3f, 0, 0, 0, 0]),
            Effect::Feedback { zones: [0, 0, 0, 0, 8, 8, 8, 8, 8, 8] }
        );
        // A step from position 2 to 5, as hard as it gets.
        assert_eq!(
            block([0x25, 0x24, 0x00, 0x07, 0, 0, 0, 0, 0, 0, 0]),
            Effect::Weapon { start: 2, end: 5, strength: 8 }
        );
        assert_eq!(
            block([0x26, 0xff, 0x03, 0xff, 0xff, 0xff, 0x3f, 0, 0, 0x28, 0]),
            Effect::Vibration { zones: [8; 10], hz: 40 }
        );
        // A different strength at every position.
        assert_eq!(
            block([0x21, 0x05, 0x02, 0x80, 0x00, 0x00, 0x08, 0, 0, 0, 0]),
            Effect::Feedback { zones: [1, 0, 3, 0, 0, 0, 0, 0, 0, 2] }
        );
        assert_eq!(block([0x05, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9]), Effect::Off);
        assert_eq!(block([0x00; 11]), Effect::Off);
        assert_eq!(block([0x22, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10]), Effect::Other(0x22));
        assert_eq!(block([0xfc; 11]), Effect::Other(0xfc), "read, never acted on and never built");
        // A step that does not mark exactly two positions, or marks one beyond the end.
        assert_eq!(block([0x25, 0x04, 0x00, 0x07, 0, 0, 0, 0, 0, 0, 0]), Effect::Other(0x25));
        assert_eq!(block([0x25, 0x04, 0x80, 0x07, 0, 0, 0, 0, 0, 0, 0]), Effect::Other(0x25));
        assert_eq!(Effect::read(&[0x21, 0, 0]), None);
    }

    #[test]
    fn a_report_that_is_not_one_is_not_read() {
        assert_eq!(asked(Link::Usb, &[]), None);
        assert_eq!(asked(Link::Usb, &usb_report([0x0c, 0, 0], 47)), None, "one byte short");
        assert_eq!(
            asked(Link::Usb, &{
                let mut other = usb_report([0x0c, 0, 0], 48);
                other[0] = 0x05;
                other
            }),
            None
        );
        assert_eq!(
            asked(Link::Bluetooth, &usb_report([0x0c, 0, 0], 48)),
            None,
            "the wrapping of the other link"
        );
        let good = triggers(Link::Bluetooth, 0, Some(Trigger::Off), None).unwrap();
        assert!(asked(Link::Bluetooth, good.bytes()).is_some());
        let mut damaged = good.bytes().to_vec();
        damaged[30] ^= 0x40;
        assert_eq!(asked(Link::Bluetooth, &damaged), None);
        assert_eq!(asked(Link::Bluetooth, &good.bytes()[..77]), None);
        assert_eq!(asked(Link::Usb, good.bytes()), None);
    }

    #[test]
    fn a_resting_controller_reports_what_a_real_one_does() {
        let report = input(Link::Usb, &Controls::REST, 0, 0);
        assert_eq!(report.len(), 64);
        assert_eq!(report[0], 0x01);
        assert_eq!(&report[1..5], &[0x80; 4], "sticks in the middle");
        assert_eq!(&report[5..7], &[0, 0], "triggers released");
        assert_eq!(&report[8..12], &[0x08, 0, 0, 0], "the pad points nowhere, no button");
        assert_eq!(&report[16..22], &[0; 6], "not turning");
        assert_eq!(&report[22..28], &[0, 0, 0x00, 0x20, 0, 0], "the pull of the earth on one axis");
        assert_eq!((report[33], report[37]), (0x80, 0x80), "no finger on the touchpad");
        assert_eq!((report[42], report[43]), (0x09, 0x09));
        assert_eq!((report[53], report[54]), (0x2a, 0x08));
        assert!(report[56..].iter().all(|b| *b == 0));
    }

    #[test]
    fn sticks_triggers_and_buttons_are_where_a_game_looks_for_them() {
        let controls = Controls {
            sticks: [1, 2, 3, 4],
            triggers: [5, 6],
            hat: Some(6),
            buttons: button::CROSS | button::R1 | button::L2 | button::OPTIONS | button::PS,
        };
        let report = input(Link::Usb, &controls, 0x0102_0304, 4_000);
        assert_eq!(&report[1..7], &[1, 2, 3, 4, 5, 6]);
        assert_eq!(report[7], 0x04, "the count, as far as a byte holds it");
        assert_eq!(report[8], 0x26, "left on the pad, and the cross");
        assert_eq!(report[9], 0x02 | 0x04 | 0x20);
        assert_eq!(report[10], 0x01);
        assert_eq!(&report[12..16], &[0x04, 0x03, 0x02, 0x01]);
        assert_eq!(&report[28..32], &12_000u32.to_le_bytes(), "four thousandths of a second later");
        assert_eq!(&report[49..53], &12_000u32.to_le_bytes());

        // A direction that does not exist points nowhere, and bits that are no button are dropped.
        let odd = Controls { hat: Some(9), buttons: 0xffff_ffff, ..Controls::REST };
        let report = input(Link::Usb, &odd, 0, 0);
        assert_eq!(report[8], 0xf8);
        assert_eq!((report[9], report[10], report[11]), (0xff, 0x03, 0x00));
        for hat in 0..8 {
            assert_eq!(input(Link::Usb, &Controls { hat: Some(hat), ..Controls::REST }, 0, 0)[8], hat);
        }
        // The clock goes round without a fuss.
        let late = input(Link::Usb, &Controls::REST, u32::MAX, u64::MAX);
        assert_eq!(late[7], 0xff);
    }

    #[test]
    fn over_bluetooth_the_same_state_sits_two_bytes_in_and_is_checked() {
        let controls =
            Controls { sticks: [9, 8, 7, 6], triggers: [200, 100], hat: Some(2), buttons: button::SQUARE };
        let cable = input(Link::Usb, &controls, 77, 123_456);
        let air = input(Link::Bluetooth, &controls, 77, 123_456);
        assert_eq!(air.len(), 78);
        assert_eq!(air[0], 0x31);
        assert_eq!(&air[2..65], &cable[1..64]);
        assert!(sealed(0xa1, &air));
    }

    /// As the kernel reads a 16-bit value of the calibration.
    fn word(answer: &[u8], at: usize) -> i32 {
        i32::from(i16::from_le_bytes([answer[at], answer[at + 1]]))
    }

    #[test]
    fn the_three_questions_of_the_kernel_are_answered() {
        let address = [0x66, 0x55, 0x44, 0x33, 0x22, 0x02];
        let who = feature(Link::Usb, 0x09, address).unwrap();
        assert_eq!(who.len(), 20);
        assert_eq!(who[0], 0x09);
        assert_eq!(&who[1..7], &address);

        let firmware = feature(Link::Usb, 0x20, address).unwrap();
        assert_eq!(firmware.len(), 64);
        assert_eq!(firmware[0], 0x20);
        let update = u16::from_le_bytes([firmware[44], firmware[45]]);
        // The kernel takes the newer rumble from 2.21 on, SDL from 2.36 on.
        for from in [0x0215, 0x0224] {
            assert!(update >= from, "{update:#06x}");
        }

        let calibration = feature(Link::Usb, 0x05, address).unwrap();
        assert_eq!(calibration.len(), 41);
        assert_eq!(calibration[0], 0x05);
        // What the kernel divides by, for every axis of both sensors, as it computes it.
        for axis in 0..3 {
            let bias = word(&calibration, 1 + 2 * axis);
            let plus = word(&calibration, 7 + 4 * axis);
            let minus = word(&calibration, 9 + 4 * axis);
            assert_ne!((plus - bias).abs() + (minus - bias).abs(), 0, "turning, axis {axis}");
            let (plus, minus) = (word(&calibration, 23 + 4 * axis), word(&calibration, 25 + 4 * axis));
            assert_ne!(plus - minus, 0, "moving, axis {axis}");
            assert_eq!(plus - (plus - minus) / 2, 0, "no bias");
        }
        assert_ne!(word(&calibration, 19) + word(&calibration, 21), 0);
    }

    #[test]
    fn no_other_question_is_answered() {
        for id in 0..=255u8 {
            let answered = feature(Link::Usb, id, [0; 6]).is_some();
            assert_eq!(answered, [0x05, 0x09, 0x20].contains(&id), "feature {id:#04x}");
        }
    }

    #[test]
    fn over_bluetooth_the_answers_are_checked() {
        for id in [0x05, 0x09, 0x20] {
            let cable = feature(Link::Usb, id, [1, 2, 3, 4, 5, 6]).unwrap();
            let air = feature(Link::Bluetooth, id, [1, 2, 3, 4, 5, 6]).unwrap();
            assert_eq!(air.len(), cable.len());
            assert_eq!(air[..air.len() - 4], cable[..cable.len() - 4]);
            assert!(sealed(0xa3, &air));
        }
    }

    /// The length in bytes of every report a descriptor declares, by kind and number, the
    /// way a reader of the HID standard adds them up. Only what [`descriptor`] uses is
    /// understood: short items, one collection.
    fn declared(descriptor: &[u8]) -> Vec<((u8, u8), usize)> {
        let (mut size, mut count, mut number) = (0usize, 0usize, 0u8);
        let mut bits: Vec<((u8, u8), usize)> = Vec::new();
        let mut at = 0;
        while at < descriptor.len() {
            let head = descriptor[at];
            let length = [0, 1, 2, 4][usize::from(head & 3)];
            let data = &descriptor[at + 1..at + 1 + length];
            let value = data.iter().rev().fold(0usize, |value, byte| value << 8 | usize::from(*byte));
            match head & 0xfc {
                0x74 => size = value,
                0x94 => count = value,
                0x84 => number = value as u8,
                kind @ (0x80 | 0x90 | 0xb0) => {
                    let key = (kind, number);
                    match bits.iter_mut().find(|(k, _)| *k == key) {
                        Some((_, total)) => *total += size * count,
                        None => bits.push((key, size * count)),
                    }
                }
                _ => {}
            }
            at += 1 + length;
        }
        assert_eq!(at, descriptor.len(), "the last item is whole");
        bits.into_iter()
            .map(|(key, bits)| {
                assert_eq!(bits % 8, 0, "report {key:?} is whole bytes");
                (key, bits / 8)
            })
            .collect()
    }

    #[test]
    fn the_stand_in_declares_the_reports_of_a_dualsense_on_a_cable() {
        let descriptor = descriptor(Link::Usb);
        let mut reports = declared(&descriptor);
        reports.sort();
        assert_eq!(
            reports,
            [
                ((0x80, 0x01), 63), // input
                ((0x90, 0x02), 47), // output
                ((0xb0, 0x05), 40), // features: calibration, who it is, firmware
                ((0xb0, 0x09), 19),
                ((0xb0, 0x20), 63),
            ]
        );
        // The lengths that are declared are the lengths of what is sent and answered.
        assert_eq!(input(Link::Usb, &Controls::REST, 0, 0).len(), 63 + 1);
        assert_eq!(triggers(Link::Usb, 0, None, None).unwrap().bytes().len(), 47 + 1);
        for (id, length) in [(0x05, 40), (0x09, 19), (0x20, 63)] {
            assert_eq!(feature(Link::Usb, id, [0; 6]).unwrap().len(), length + 1);
        }
    }

    #[test]
    fn the_stand_in_declares_the_reports_of_a_dualsense_over_bluetooth() {
        let mut reports = declared(&descriptor(Link::Bluetooth));
        reports.sort();
        assert_eq!(
            reports,
            [
                ((0x80, 0x31), 77), // input
                ((0x90, 0x31), 77), // output
                ((0xb0, 0x05), 40), // features: calibration, who it is, firmware
                ((0xb0, 0x09), 19),
                ((0xb0, 0x20), 63),
            ]
        );
        assert_eq!(input(Link::Bluetooth, &Controls::REST, 0, 0).len(), 77 + 1);
        assert_eq!(triggers(Link::Bluetooth, 0, None, None).unwrap().bytes().len(), 77 + 1);
        for (id, length) in [(0x05, 40), (0x09, 19), (0x20, 63)] {
            assert_eq!(feature(Link::Bluetooth, id, [0; 6]).unwrap().len(), length + 1);
        }
    }

    #[test]
    fn what_is_written_is_named_by_its_id_and_length() {
        assert_eq!(written(Link::Usb), (0x02, 47));
        assert_eq!(written(Link::Bluetooth), (0x31, 77));
        for link in [Link::Usb, Link::Bluetooth] {
            let (id, length) = written(link);
            for frame in [triggers(link, 0, Some(Trigger::Off), None).unwrap(), back_to_sound(link, 0)] {
                assert_eq!(frame.bytes()[0], id);
                assert_eq!(frame.bytes().len(), length + 1);
            }
            // A stand-in declares it, as a controller does.
            let reports = hid_topology::report_lengths(&descriptor(link)).unwrap();
            assert!(reports.output.contains(&(id, length)));
        }
    }

    #[test]
    fn the_stand_in_is_seen_as_a_game_controller() {
        for link in [Link::Usb, Link::Bluetooth] {
            let tops = hid_topology::top_level_collections(&descriptor(link)).unwrap();
            assert_eq!(tops.len(), 1);
            assert_eq!(tops[0].kind(), hid_topology::Kind::Controller);
        }
    }
}
