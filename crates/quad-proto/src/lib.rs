//! The vendor HID channel of one maker's four-motor controllers, as far as it is needed to drive the
//! actuators and to read what the controller reports about itself.
//!
//! This crate does no I/O. It builds the frames that are safe to send, refuses everything else,
//! and decodes replies. The maker is not named in this repository.
//!
//! # Frame
//!
//! Every frame, in both directions, is one HID report of [`FRAME_LEN`] bytes:
//!
//! ```text
//! byte 0   report id (0x02)
//! byte 1   header = command | (sub-command << 4)
//! byte 2.. payload, zero padded
//! ```
//!
//! # Safety model
//!
//! There is no way to build an arbitrary frame. [`Request`] lists the operations this crate
//! supports and none of them writes to the controller's flash, changes pairing, enters the
//! factory mode or touches the firmware. [`guard`] checks the header of every outgoing frame a
//! second time, so a mistake in a builder cannot turn into one of those commands either.

pub mod profile;

/// Report id of the vendor channel.
pub const REPORT_ID: u8 = 0x02;
/// Length of one report including the report id.
pub const FRAME_LEN: usize = 64;
/// The pause between two writes.
pub const WRITE_GAP_MS: u64 = 16;
/// Size of the pieces in which the controller hands out its configuration.
pub const BLOCK_LEN: usize = 48;
/// Configuration addresses and lengths travel in units of this many bytes.
const ADDR_UNIT: usize = 16;

/// Command numbers (low nibble of the header).
mod cmd {
    pub const SESSION: u8 = 0x1;
    pub const CONFIG: u8 = 0x2;
    pub const STORE: u8 = 0x3;
    pub const SCREEN: u8 = 0x4;
    pub const REPORT: u8 = 0x5;
    pub const ACTUATE: u8 = 0x6;
    pub const FACTORY: u8 = 0x7;
    pub const FIRMWARE: u8 = 0xF;
}

/// Which host channel talks to the controller. The receiver and the USB cable are channel 1.
pub const APP_CHANNEL_HID: u8 = 0x1;

/// Which stored configuration a read addresses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Store {
    /// The active profile: lights, vibration, triggers, sticks, key mapping.
    Profile,
    /// Settings shared by all profiles.
    Global,
}

impl Store {
    fn bits(self) -> u8 {
        match self {
            Store::Profile => 0x1,
            Store::Global => 0x2,
        }
    }
}

/// Strength of the four vibration motors, 0 (off) to 255 (full).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Motors {
    pub left_grip: u8,
    pub right_grip: u8,
    pub left_trigger: u8,
    pub right_trigger: u8,
}

impl Motors {
    pub const OFF: Motors = Motors { left_grip: 0, right_grip: 0, left_trigger: 0, right_trigger: 0 };

    pub fn is_off(self) -> bool {
        self == Motors::OFF
    }
}

/// Every operation this crate can ask of a controller.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Request {
    /// Firmware version and link state. Read only.
    FirmwareInfo,
    /// Battery, charging state and the modules that are plugged in. Read only.
    Status,
    /// Raw and mapped state of sticks, triggers and buttons. Read only.
    KeyState,
    /// Ask which mode and profile are active. Also tells the controller that a host is attached
    /// on the HID channel.
    Ping,
    /// Read `len` bytes of configuration at `addr`. Read only. Both are rounded to the
    /// controller's 16-byte units and the reply comes in blocks of [`BLOCK_LEN`].
    ReadConfig { store: Store, addr: u16, len: u16 },
    /// Read the configuration of the module in one of the four slots. Read only.
    ReadSlotConfig { slot: u8, addr: u16, len: u16 },
    /// Set the strength of all four motors at once. Takes effect immediately, is not stored,
    /// and stays until the next `Vibrate`, so always follow it with [`Motors::OFF`].
    Vibrate(Motors),
}

impl Request {
    /// Human-readable name for logs.
    pub fn name(&self) -> &'static str {
        match self {
            Request::FirmwareInfo => "firmware-info",
            Request::Status => "status",
            Request::KeyState => "key-state",
            Request::Ping => "ping",
            Request::ReadConfig { .. } => "read-config",
            Request::ReadSlotConfig { .. } => "read-slot-config",
            Request::Vibrate(_) => "vibrate",
        }
    }

    /// Build the report to write, report id included.
    pub fn frame(&self) -> [u8; FRAME_LEN] {
        let mut f = [0u8; FRAME_LEN];
        f[0] = REPORT_ID;
        match *self {
            Request::FirmwareInfo => f[1] = header(cmd::REPORT, 0x5),
            Request::Status => f[1] = header(cmd::REPORT, 0x1),
            Request::KeyState => f[1] = header(cmd::REPORT, 0x2),
            Request::Ping => {
                f[1] = header(cmd::SESSION, 0x2);
                f[3] = APP_CHANNEL_HID << 4;
            }
            Request::ReadConfig { store, addr, len } => {
                f[1] = header(cmd::CONFIG, 0x1) | (store.bits() << 6);
                f[2..4].copy_from_slice(&span(addr, len));
            }
            Request::ReadSlotConfig { slot, addr, len } => {
                f[1] = header(cmd::CONFIG, 0x1);
                f[2] = slot & 0x3;
                f[3..5].copy_from_slice(&span(addr, len));
            }
            Request::Vibrate(m) => {
                f[1] = header(cmd::ACTUATE, 0x1);
                f[2] = m.left_grip;
                f[3] = m.right_grip;
                f[4] = m.left_trigger;
                f[5] = m.right_trigger;
            }
        }
        debug_assert!(guard(&f).is_ok());
        f
    }

    /// The frame, checked by [`guard`], in the only form a transport accepts.
    pub fn cleared(&self) -> Result<Cleared, Refused> {
        let frame = self.frame();
        guard(&frame)?;
        Ok(Cleared(frame))
    }
}

/// A frame that passed [`guard`]. It can only be made by [`Request::cleared`], so a transport
/// that takes this type cannot be handed anything else.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cleared([u8; FRAME_LEN]);

impl Cleared {
    pub fn bytes(&self) -> &[u8] {
        &self.0
    }
}

const fn header(cmd: u8, sub: u8) -> u8 {
    (cmd & 0xF) | ((sub & 0xF) << 4)
}

/// Address and length of a configuration read: ten bits of address and six bits of length,
/// both in 16-byte units, little endian.
fn span(addr: u16, len: u16) -> [u8; 2] {
    let a = (addr as usize / ADDR_UNIT) & 0x3FF;
    let l = (len as usize).div_ceil(ADDR_UNIT).min(0x3F);
    [(a & 0xFF) as u8, ((a >> 8) as u8 & 0x3) | ((l as u8) << 2)]
}

/// What a frame does to the controller, judged from its header alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Effect {
    /// Asks for data and changes nothing.
    Read,
    /// Moves an actuator now; nothing is stored.
    Actuate,
    /// Tells the controller a host is attached; nothing is stored.
    Presence,
    /// Selects the active mode or profile.
    SwitchProfile,
    /// Changes the configuration in memory.
    WriteConfig,
    /// Writes to flash, or throws away unsaved changes.
    Flash,
    /// Factory mode, addresses and pairing.
    Factory,
    /// Firmware transfer.
    Firmware,
    /// Not known from any source.
    Unknown,
}

/// Classify an outgoing frame by its header.
pub fn effect_of(frame: &[u8]) -> Effect {
    let Some(&h) = frame.get(1) else {
        return Effect::Unknown;
    };
    if frame.first() != Some(&REPORT_ID) {
        return Effect::Unknown;
    }
    let (c, sub) = (h & 0xF, h >> 4);
    match c {
        cmd::SESSION => match sub {
            0x2 => Effect::Presence,
            0x1 | 0x3 => Effect::SwitchProfile,
            _ => Effect::Unknown,
        },
        // The two upper header bits select the store, so only the two below are the sub-command.
        cmd::CONFIG => match sub & 0x3 {
            0x1 => Effect::Read,
            0x2 => Effect::WriteConfig,
            _ => Effect::Unknown,
        },
        cmd::STORE => Effect::Flash,
        cmd::REPORT => match sub {
            0x1 | 0x2 | 0x5 => Effect::Read,
            // Sub-commands 3 and 4 only answer in factory mode.
            _ => Effect::Unknown,
        },
        cmd::ACTUATE => match sub {
            0x1 => Effect::Actuate,
            _ => Effect::Unknown,
        },
        cmd::FACTORY => Effect::Factory,
        cmd::FIRMWARE => Effect::Firmware,
        cmd::SCREEN => Effect::Unknown,
        _ => Effect::Unknown,
    }
}

/// Why a frame was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Refused(pub Effect);

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "refused to send a frame with effect {:?}", self.0)
    }
}

impl std::error::Error for Refused {}

/// The last check before a frame goes to the controller. Only reads, presence and immediate
/// actuation pass. Call this in the transport, on the bytes that are about to be written.
pub fn guard(frame: &[u8]) -> Result<(), Refused> {
    if frame.len() != FRAME_LEN {
        return Err(Refused(Effect::Unknown));
    }
    match effect_of(frame) {
        Effect::Read | Effect::Actuate | Effect::Presence => Ok(()),
        other => Err(Refused(other)),
    }
}

/// Which module sits in a slot, as reported by the controller.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModuleKind {
    Stick,
    Buttons,
    Dpad,
    /// Empty slot or a module this crate does not know.
    Unknown,
}

impl ModuleKind {
    /// Module ids, in groups.
    pub fn from_raw(raw: u8) -> ModuleKind {
        match raw {
            5..=7 => ModuleKind::Stick,
            2..=4 | 8 | 9 | 11 => ModuleKind::Buttons,
            1 | 10 => ModuleKind::Dpad,
            _ => ModuleKind::Unknown,
        }
    }
}

/// Number of module slots in a status report.
pub const SLOTS: usize = 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Status {
    /// Battery level in percent.
    pub battery: u8,
    /// Zero on battery, non-zero while charging.
    pub charge_state: u8,
    /// Raw module id per slot.
    pub modules: [u8; SLOTS],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FirmwareInfo {
    pub major: u8,
    pub minor: u8,
    pub local: u8,
    /// Non-zero while the receiver has a controller connected.
    pub link: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Session {
    /// 1 for the answer to a profile switch, 2 for the answer to a ping.
    pub sub: u8,
    pub mode: u8,
    pub default_mode: u8,
    pub profile: u8,
    pub app_channel: u8,
    pub default_profile_xinput: u8,
    pub default_profile_switch: u8,
}

/// Sticks, triggers and buttons as the controller sees them, before or after mapping.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Keys {
    pub lx: u8,
    pub ly: u8,
    pub rx: u8,
    pub ry: u8,
    pub lt: u8,
    pub rt: u8,
    /// Button bits, see [`BUTTON_NAMES`].
    pub buttons: u32,
}

/// Names of the bits in [`Keys::buttons`], lowest bit first.
pub const BUTTON_NAMES: [&str; 26] = [
    "Up", "Down", "Left", "Right", "Start", "Back", "LS", "RS", "LB", "RB", "FN", "PROFILE", "A", "B", "X",
    "Y", "M1", "M2", "M3", "M4", "M5", "M6", "AI", "AXIS", "LT", "RT",
];

impl Keys {
    /// `b` holds six axis bytes followed by three or four bytes of button bits.
    fn parse(b: &[u8]) -> Keys {
        let bit_byte = |i: usize| b.get(6 + i).copied().unwrap_or(0);
        Keys {
            lx: b[0],
            ly: b[1],
            rx: b[2],
            ry: b[3],
            lt: b[4],
            rt: b[5],
            buttons: u32::from_le_bytes([bit_byte(0), bit_byte(1), bit_byte(2), bit_byte(3)]),
        }
    }

    pub fn pressed(&self) -> Vec<&'static str> {
        BUTTON_NAMES.iter().enumerate().filter(|(i, _)| self.buttons >> i & 1 == 1).map(|(_, n)| *n).collect()
    }
}

/// What the module in one slot reads: a stick position and the module's own buttons.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SlotKeys {
    pub x: u8,
    pub y: u8,
    /// Bits, lowest first: A, B, X, Y, Up, Down, Left, Right, stick click.
    pub buttons: u16,
}

/// Slots that carry input in a key report.
pub const INPUT_SLOTS: usize = 4;

/// Byte ranges of a key report, counted from the start of the frame.
mod key_report {
    use std::ops::Range;
    /// Ten bytes: six axes and four bytes of button bits.
    pub const RAW: Range<usize> = 2..12;
    /// Nine bytes: the mapped state leaves out the last byte of button bits.
    pub const MAPPED: Range<usize> = 12..21;
    /// Four bytes per slot.
    pub const SLOTS: Range<usize> = 21..37;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyState {
    /// What the hardware reads.
    pub raw: Keys,
    /// What the controller reports to games after its own mapping.
    pub mapped: Keys,
    /// What each module reads.
    pub slots: [SlotKeys; INPUT_SLOTS],
}

/// A piece of configuration handed out by the controller.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigBlock {
    /// `None` for a module slot, see `slot`.
    pub store: Option<Store>,
    pub slot: Option<u8>,
    pub addr: u16,
    pub data: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reply {
    Session(Session),
    Status(Status),
    FirmwareInfo(FirmwareInfo),
    KeyState(KeyState),
    Config(ConfigBlock),
    /// The answer to a vibration command. The controller sends one for every command; what
    /// `flag` means is not known (0x55 and 0x00 have been seen).
    Vibrated {
        flag: u8,
    },
    /// A well-formed frame this crate has no decoder for.
    Other {
        cmd: u8,
        sub: u8,
    },
}

impl Reply {
    pub fn name(&self) -> &'static str {
        match self {
            Reply::Session(_) => "session",
            Reply::Status(_) => "status",
            Reply::FirmwareInfo(_) => "firmware-info",
            Reply::KeyState(_) => "key-state",
            Reply::Config(_) => "config",
            Reply::Vibrated { .. } => "vibrated",
            Reply::Other { .. } => "other",
        }
    }
}

/// Decode one report read from the vendor channel. `None` when it is not a frame of this
/// protocol.
pub fn parse(frame: &[u8]) -> Option<Reply> {
    if frame.len() < 2 || frame[0] != REPORT_ID {
        return None;
    }
    let (c, sub) = (frame[1] & 0xF, frame[1] >> 4);
    let at = |i: usize| frame.get(i).copied().unwrap_or(0);
    Some(match (c, sub) {
        (cmd::SESSION, 0x1 | 0x2) => Reply::Session(Session {
            sub,
            mode: at(2) & 0xF,
            default_mode: at(2) >> 4,
            profile: at(3) & 0xF,
            app_channel: at(3) >> 4,
            default_profile_xinput: at(4) & 0xF,
            default_profile_switch: at(4) >> 4,
        }),
        (cmd::REPORT, 0x1) => {
            let mut modules = [0u8; SLOTS];
            for (i, m) in modules.iter_mut().enumerate() {
                *m = at(6 + i);
            }
            Reply::Status(Status { battery: at(2), charge_state: at(4) & 0xF, modules })
        }
        (cmd::ACTUATE, 0x1) => Reply::Vibrated { flag: at(2) },
        (cmd::REPORT, 0x5) => {
            Reply::FirmwareInfo(FirmwareInfo { major: at(2), minor: at(3), local: at(4), link: at(5) })
        }
        (cmd::REPORT, 0x2) if frame.len() >= key_report::SLOTS.end => {
            let mut slots = [SlotKeys::default(); INPUT_SLOTS];
            let (per_slot, _) = frame[key_report::SLOTS].as_chunks::<4>();
            for (slot, b) in slots.iter_mut().zip(per_slot) {
                *slot = SlotKeys { x: b[0], y: b[1], buttons: u16::from_le_bytes([b[2], b[3]]) };
            }
            Reply::KeyState(KeyState {
                raw: Keys::parse(&frame[key_report::RAW]),
                mapped: Keys::parse(&frame[key_report::MAPPED]),
                slots,
            })
        }
        (cmd::CONFIG, _) if sub & 0x3 == 0x1 => {
            let store_bits = sub >> 2;
            let (store, slot, pos_at, data_at) = match store_bits {
                0x1 => (Some(Store::Profile), None, 2, 4),
                0x2 => (Some(Store::Global), None, 2, 4),
                0x0 => (None, Some(at(2)), 4, 6),
                _ => return Some(Reply::Other { cmd: c, sub }),
            };
            let pos = u16::from_le_bytes([at(pos_at), at(pos_at + 1)]);
            let addr = (pos & 0x3FF) * ADDR_UNIT as u16;
            let len = (pos >> 10) as usize * ADDR_UNIT;
            let data = frame.get(data_at..).unwrap_or(&[]);
            Reply::Config(ConfigBlock { store, slot, addr, data: data[..len.min(data.len())].to_vec() })
        }
        _ => Reply::Other { cmd: c, sub },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn head(r: Request, n: usize) -> Vec<u8> {
        r.frame()[..n].to_vec()
    }

    #[test]
    fn builds_the_documented_frames() {
        assert_eq!(head(Request::FirmwareInfo, 3), [0x02, 0x55, 0x00]);
        assert_eq!(head(Request::Status, 3), [0x02, 0x15, 0x00]);
        assert_eq!(head(Request::KeyState, 3), [0x02, 0x25, 0x00]);
        assert_eq!(head(Request::Ping, 5), [0x02, 0x21, 0x00, 0x10, 0x00]);
        let m = Motors { left_grip: 1, right_grip: 2, left_trigger: 3, right_trigger: 4 };
        assert_eq!(head(Request::Vibrate(m), 7), [0x02, 0x16, 1, 2, 3, 4, 0]);
        assert_eq!(head(Request::Vibrate(Motors::OFF), 7), [0x02, 0x16, 0, 0, 0, 0, 0]);
    }

    #[test]
    fn encodes_config_reads_in_16_byte_units() {
        // Whole profile: 624 bytes from address 0 is 39 units.
        let f = Request::ReadConfig { store: Store::Profile, addr: 0, len: 624 }.frame();
        assert_eq!(&f[..4], [0x02, 0x52, 0x00, 39 << 2]);
        // One block at 48: address unit 3, length 3 units.
        let f = Request::ReadConfig { store: Store::Profile, addr: 48, len: 48 }.frame();
        assert_eq!(&f[..4], [0x02, 0x52, 0x03, 3 << 2]);
        // Address above 255 units spills into the low two bits of the second byte.
        let f = Request::ReadConfig { store: Store::Global, addr: 0x1230, len: 16 }.frame();
        assert_eq!(&f[..4], [0x02, 0x92, 0x23, 0x01 | (1 << 2)]);
        let f = Request::ReadSlotConfig { slot: 2, addr: 96, len: 48 }.frame();
        assert_eq!(&f[..5], [0x02, 0x12, 0x02, 0x06, 3 << 2]);
    }

    #[test]
    fn every_request_passes_the_guard_and_is_full_length() {
        let all = [
            Request::FirmwareInfo,
            Request::Status,
            Request::KeyState,
            Request::Ping,
            Request::ReadConfig { store: Store::Profile, addr: 0, len: 48 },
            Request::ReadConfig { store: Store::Global, addr: 0, len: 16 },
            Request::ReadSlotConfig { slot: 3, addr: 0, len: 48 },
            Request::Vibrate(Motors {
                left_grip: 255,
                right_grip: 255,
                left_trigger: 255,
                right_trigger: 255,
            }),
        ];
        for r in all {
            let f = r.frame();
            assert_eq!(f.len(), FRAME_LEN);
            assert_eq!(guard(&f), Ok(()), "{}", r.name());
        }
    }

    fn frame_with_header(h: u8) -> [u8; FRAME_LEN] {
        let mut f = [0u8; FRAME_LEN];
        f[0] = REPORT_ID;
        f[1] = h;
        f
    }

    #[test]
    fn guard_refuses_everything_that_persists_or_reconfigures() {
        let refused = [
            (0x0F, Effect::Firmware),      // firmware transfer
            (0x17, Effect::Factory),       // enter factory mode
            (0x27, Effect::Factory),       // read or write the own address
            (0x37, Effect::Factory),       // read or write the paired address
            (0x13, Effect::Flash),         // save configuration to flash
            (0x23, Effect::Flash),         // reload configuration from flash
            (0x22, Effect::WriteConfig),   // write slot configuration
            (0x62, Effect::WriteConfig),   // write profile
            (0xA2, Effect::WriteConfig),   // write global settings
            (0xE2, Effect::WriteConfig),   // write macro
            (0x11, Effect::SwitchProfile), // select mode and profile
            (0x31, Effect::SwitchProfile), // leave the configuration session
            (0x36, Effect::Unknown),       // reset functions
            (0x35, Effect::Unknown),       // factory sensor report
            (0x45, Effect::Unknown),       // factory sensor report
            (0x14, Effect::Unknown),       // screen update
        ];
        for (h, effect) in refused {
            assert_eq!(guard(&frame_with_header(h)), Err(Refused(effect)), "header {h:#04x}");
        }
    }

    #[test]
    fn guard_allows_only_a_known_set_of_headers() {
        let allowed: Vec<u8> = (0..=255u8).filter(|h| guard(&frame_with_header(*h)).is_ok()).collect();
        // Reads of the four stores, the three reports, vibration and ping. Nothing else.
        assert_eq!(allowed, [0x12, 0x15, 0x16, 0x21, 0x25, 0x52, 0x55, 0x92, 0xD2]);
    }

    #[test]
    fn cleared_frames_are_the_request_frames() {
        let r = Request::Vibrate(Motors { left_grip: 9, right_grip: 8, left_trigger: 7, right_trigger: 6 });
        assert_eq!(r.cleared().unwrap().bytes(), r.frame());
        assert_eq!(Request::Ping.cleared().unwrap().bytes().len(), FRAME_LEN);
    }

    #[test]
    fn guard_checks_report_id_and_length() {
        let mut f = Request::Status.frame();
        f[0] = 0x01;
        assert!(guard(&f).is_err());
        assert!(guard(&Request::Status.frame()[..32]).is_err());
        assert!(guard(&[]).is_err());
    }

    #[test]
    fn parses_status() {
        // Battery 100 %, charging, as published for a related model.
        let mut f = [0u8; FRAME_LEN];
        f[..8].copy_from_slice(&[0x02, 0x15, 0x64, 0x00, 0x51, 0x01, 0x05, 0x02]);
        f[8..11].copy_from_slice(&[0x01, 0x06, 0x00]);
        let Some(Reply::Status(s)) = parse(&f) else { panic!("not a status") };
        assert_eq!(s.battery, 100);
        assert_eq!(s.charge_state, 1);
        assert_eq!(s.modules, [5, 2, 1, 6, 0]);
        assert_eq!(ModuleKind::from_raw(s.modules[0]), ModuleKind::Stick);
        assert_eq!(ModuleKind::from_raw(s.modules[1]), ModuleKind::Buttons);
        assert_eq!(ModuleKind::from_raw(s.modules[2]), ModuleKind::Dpad);
        assert_eq!(ModuleKind::from_raw(s.modules[4]), ModuleKind::Unknown);
    }

    #[test]
    fn parses_firmware_and_session() {
        let f = [0x02, 0x55, 1, 2, 3, 1, 0, 0];
        assert_eq!(
            parse(&f),
            Some(Reply::FirmwareInfo(FirmwareInfo { major: 1, minor: 2, local: 3, link: 1 }))
        );
        let f = [0x02, 0x21, 0x10, 0x12, 0x43];
        let Some(Reply::Session(s)) = parse(&f) else { panic!("not a session") };
        assert_eq!((s.sub, s.mode, s.default_mode, s.profile, s.app_channel), (2, 0, 1, 2, 1));
        assert_eq!((s.default_profile_xinput, s.default_profile_switch), (3, 4));
    }

    #[test]
    fn parses_key_state() {
        let mut f = [0u8; FRAME_LEN];
        f[0] = 0x02;
        f[1] = 0x25;
        f[2..8].copy_from_slice(&[0x80, 0x7F, 0x81, 0x80, 0x00, 0xFF]);
        f[8] = 0b0001_0001; // Up, Start
        f[9] = 0b0001_0000; // A
        f[11] = 0b0000_0010; // RT
        f[12..18].copy_from_slice(&[1, 2, 3, 4, 5, 6]);
        f[20] = 0b0000_0001; // mapped M1, the last mapped byte
        f[21..25].copy_from_slice(&[0x70, 0x90, 0b0001_0001, 0b1]); // slot 0: A, Up, stick click
        f[33..37].copy_from_slice(&[0x11, 0x22, 0, 0]); // slot 3
        let Some(Reply::KeyState(k)) = parse(&f) else { panic!("not a key state") };
        assert_eq!(
            (k.raw.lx, k.raw.ly, k.raw.rx, k.raw.ry, k.raw.lt, k.raw.rt),
            (0x80, 0x7F, 0x81, 0x80, 0, 0xFF)
        );
        assert_eq!(k.raw.pressed(), ["Up", "Start", "A", "RT"]);
        assert_eq!((k.mapped.lx, k.mapped.rt), (1, 6));
        // The first slot byte must not leak into the mapped button bits.
        assert_eq!(k.mapped.pressed(), ["M1"]);
        assert_eq!(k.slots[0], SlotKeys { x: 0x70, y: 0x90, buttons: 0x0111 });
        assert_eq!(k.slots[3], SlotKeys { x: 0x11, y: 0x22, buttons: 0 });
        // A report cut short before the slot data is not decoded.
        assert_eq!(parse(&f[..30]), Some(Reply::Other { cmd: 5, sub: 2 }));
    }

    #[test]
    fn parses_config_blocks() {
        // Profile block at address 48, 48 bytes long: position = 3 | (3 << 10).
        let mut f = [0u8; FRAME_LEN];
        f[0] = 0x02;
        f[1] = 0x52;
        f[2..4].copy_from_slice(&(3u16 | (3 << 10)).to_le_bytes());
        for (i, b) in f[4..52].iter_mut().enumerate() {
            *b = i as u8;
        }
        let Some(Reply::Config(c)) = parse(&f) else { panic!("not a config block") };
        assert_eq!((c.store, c.slot, c.addr, c.data.len()), (Some(Store::Profile), None, 48, 48));
        assert_eq!((c.data[0], c.data[47]), (0, 47));

        // Slot 2, address 0.
        let mut f = [0u8; FRAME_LEN];
        f[..6].copy_from_slice(&[0x02, 0x12, 0x02, 0x00, 0x00, 3 << 2]);
        f[6] = 0xAA;
        let Some(Reply::Config(c)) = parse(&f) else { panic!("not a config block") };
        assert_eq!((c.store, c.slot, c.addr, c.data.len(), c.data[0]), (None, Some(2), 0, 48, 0xAA));
    }

    #[test]
    fn ignores_foreign_reports() {
        assert_eq!(parse(&[0x01, 0x15]), None);
        assert_eq!(parse(&[0x02]), None);
        assert_eq!(parse(&[0x02, 0x47]), Some(Reply::Other { cmd: 7, sub: 4 }));
        // As seen on the controller that was met: every vibration command is answered.
        assert_eq!(parse(&[0x02, 0x16, 0x55, 0x00]), Some(Reply::Vibrated { flag: 0x55 }));
        assert_eq!(parse(&[0x02, 0x16]), Some(Reply::Vibrated { flag: 0 }));
    }
}
