//! Rumble through the kernel's force-feedback interface. Works with every controller whose
//! driver reports rumble, whatever the brand.

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::mem::{offset_of, size_of, size_of_val};
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::time::{Duration, Instant};

use haptic_signal::Touch;

/// Event type and effect type from `linux/input.h`.
const EV_FF: u16 = 0x15;
const FF_RUMBLE: u16 = 0x50;

/// `_IOW('E', nr, size)` in the ioctl encoding shared by x86, ARM and RISC-V.
const fn iow(nr: u8, size: usize) -> libc::c_ulong {
    const WRITE: libc::c_ulong = 1;
    (WRITE << 30) | ((size as libc::c_ulong) << 16) | ((b'E' as libc::c_ulong) << 8) | nr as libc::c_ulong
}

/// `_IOR('E', nr, size)` in the same encoding.
const fn ior(nr: u8, size: usize) -> libc::c_ulong {
    const READ: libc::c_ulong = 2;
    (READ << 30) | ((size as libc::c_ulong) << 16) | ((b'E' as libc::c_ulong) << 8) | nr as libc::c_ulong
}

/// Ask where an axis stands and how far it goes (`EVIOCGABS`).
const fn eviocgabs(axis: u8) -> libc::c_ulong {
    ior(0x40 + axis, size_of::<libc::input_absinfo>())
}

/// The axes of the left and the right trigger of a game controller (`ABS_Z`, `ABS_RZ`), by
/// the convention the kernel's controller drivers follow.
const TRIGGER_AXES: [u8; 2] = [0x02, 0x05];

/// Upload an effect (`EVIOCSFF`) and remove one (`EVIOCRMFF`).
const EVIOCSFF: libc::c_ulong = iow(0x80, size_of::<libc::ff_effect>());
const EVIOCRMFF: libc::c_ulong = iow(0x81, size_of::<libc::c_int>());
/// Choose which events a reader is given (`EVIOCSMASK`).
const EVIOCSMASK: libc::c_ulong = iow(0x93, size_of::<InputMask>());

/// `struct input_mask` from `linux/input.h`.
#[repr(C)]
struct InputMask {
    type_: u32,
    codes_size: u32,
    codes_ptr: u64,
}

/// Event types, as bits. The mask of type 0 is a mask of types: the only one let through
/// is force feedback, so a reader with this mask is never given a button or a stick.
///
/// The kernel reads the bitmap in units of its `long` and refuses any other length with
/// `EINVAL`. So this is one `c_ulong`, and not the four bytes that 32 event types need.
const ONLY_FORCE_FEEDBACK: [libc::c_ulong; 1] = [1 << EV_FF];

/// The event that ends a packet (`EV_SYN`, `SYN_REPORT`).
const EV_SYN: u16 = 0x00;
const SYN_REPORT: u16 = 0;

/// One rumble effect on an input device. The kernel stops and removes it when this is dropped,
/// and also when the process dies, because the effect belongs to the open file.
pub struct Rumble {
    file: File,
    id: i16,
}

impl Rumble {
    pub fn open(node: &Path) -> io::Result<Rumble> {
        let file = OpenOptions::new().read(true).write(true).open(node)?;
        Ok(Rumble { file, id: -1 })
    }

    /// The number the kernel gave the effect, while there is one.
    pub fn id(&self) -> Option<u16> {
        u16::try_from(self.id).ok()
    }

    /// Start rumbling. `strong` is the heavy low-frequency motor, `weak` the light
    /// high-frequency one, both 0 to 65535. The kernel stops by itself after `ms`.
    pub fn play(&mut self, strong: u16, weak: u16, ms: u16) -> io::Result<()> {
        // SAFETY: `ff_effect` is plain data and all-zero is a valid value.
        let mut effect: libc::ff_effect = unsafe { std::mem::zeroed() };
        effect.type_ = FF_RUMBLE;
        effect.id = self.id;
        effect.replay.length = ms;
        // The union starts with `struct ff_rumble_effect { __u16 strong, weak; }`.
        let magnitudes = effect.u.as_mut_ptr().cast::<u16>();
        // SAFETY: the union is at least four bytes long and aligned for u16.
        unsafe {
            magnitudes.write(strong);
            magnitudes.add(1).write(weak);
        }
        // SAFETY: the request matches the argument type and the file is open.
        if unsafe { libc::ioctl(self.file.as_raw_fd(), EVIOCSFF as _, &mut effect) } < 0 {
            return Err(io::Error::last_os_error());
        }
        self.id = effect.id;
        self.event(1)
    }

    /// Stop and remove the effect.
    pub fn stop(&mut self) -> io::Result<()> {
        if self.id < 0 {
            return Ok(());
        }
        let stopped = self.event(0);
        // SAFETY: EVIOCRMFF takes the effect id by value.
        let removed = unsafe { libc::ioctl(self.file.as_raw_fd(), EVIOCRMFF as _, self.id as libc::c_int) };
        self.id = -1;
        stopped?;
        if removed < 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
    }

    fn event(&mut self, value: i32) -> io::Result<()> {
        // SAFETY: `input_event` is plain data and all-zero is a valid value.
        let mut event: libc::input_event = unsafe { std::mem::zeroed() };
        event.type_ = EV_FF;
        event.code = self.id as u16;
        event.value = value;
        // SAFETY: the struct is plain data, read as bytes for its exact size.
        let bytes = unsafe {
            std::slice::from_raw_parts((&raw const event).cast::<u8>(), size_of::<libc::input_event>())
        };
        self.file.write_all(bytes)
    }
}

impl Drop for Rumble {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

/// Asks where the two triggers of a game controller stand.
///
/// Nothing is read from the stream of events: it is one question to the kernel about two
/// axes, so no button, stick or key is ever seen here.
pub struct Triggers {
    file: File,
}

impl Triggers {
    pub fn open(node: &Path) -> io::Result<Triggers> {
        Ok(Triggers { file: OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK).open(node)? })
    }

    /// How far the left and the right trigger are pressed, 0 to 255.
    pub fn read(&self) -> io::Result<[u8; 2]> {
        let mut pressed = [0u8; 2];
        for (axis, pressed) in TRIGGER_AXES.iter().zip(&mut pressed) {
            // SAFETY: an all-zero `input_absinfo` is a valid value of this plain struct.
            let mut info: libc::input_absinfo = unsafe { std::mem::zeroed() };
            // SAFETY: the request matches the argument type, which the kernel fills in.
            if unsafe { libc::ioctl(self.file.as_raw_fd(), eviocgabs(*axis) as _, &mut info) } < 0 {
                return Err(io::Error::last_os_error());
            }
            *pressed = scaled(info.value, info.minimum, info.maximum);
        }
        Ok(pressed)
    }
}

/// Tells what was done with a game controller since the last question.
///
/// It asks the kernel how things stand right now and compares that with the last answer.
/// Nothing is read from the stream of events, and which button or stick it was is told to
/// nobody.
pub struct Presses {
    inputs: Inputs,
    triggers: Triggers,
    down: [u8; KEY_BYTES],
    held: [bool; 2],
}

/// A trigger counts as pressed from this reading, of 255.
const PRESSED_FROM: u8 = 40;
/// A stick counts as moved from this distance from its middle, of 127. A worn one rests a
/// little off it.
const MOVED_FROM: u8 = 32;
const STICK_AXES: [u16; 6] =
    [code::ABS_X, code::ABS_Y, code::ABS_RX, code::ABS_RY, code::ABS_HAT0X, code::ABS_HAT0Y];

impl Presses {
    pub fn open(node: &Path) -> io::Result<Presses> {
        let mut presses = Presses {
            inputs: Inputs::open(node)?,
            triggers: Triggers::open(node)?,
            down: [0; KEY_BYTES],
            held: [false; 2],
        };
        // What is down already is not a press.
        presses.touch()?;
        Ok(presses)
    }

    /// What was done since the last call. An error means that the controller is gone.
    pub fn touch(&mut self) -> io::Result<Touch> {
        let down = self.inputs.key_bits(EVIOCGKEY)?;
        // A controller without such axes has its triggers among the buttons.
        let held = self.triggers.read().map_or([false; 2], |read| read.map(|at| at >= PRESSED_FROM));
        let pressed = newly(&self.down, &down) || (0..2).any(|side| held[side] && !self.held[side]);
        (self.down, self.held) = (down, held);
        let moved = || {
            STICK_AXES
                .iter()
                .filter_map(|axis| self.inputs.axis(*axis))
                .any(|(at, least, most)| scaled(at, least, most).abs_diff(128) >= MOVED_FROM)
        };
        let busy = held.contains(&true) || down.iter().any(|bits| *bits != 0) || moved();
        Ok(Touch { pressed, busy })
    }
}

/// Whether a bit is set in `now` that was not in `before`.
fn newly(before: &[u8], now: &[u8]) -> bool {
    before.iter().zip(now).any(|(before, now)| now & !before != 0)
}

/// Kinds of events and the numbers of buttons and axes, from `linux/input-event-codes.h`.
pub mod code {
    pub const SYN: u16 = 0x00;
    pub const KEY: u16 = 0x01;
    pub const ABS: u16 = 0x03;
    /// Events were lost; what is known about the device has to be asked for again.
    pub const SYN_DROPPED: u16 = 0x03;

    pub const BTN_SOUTH: u16 = 0x130;
    pub const BTN_EAST: u16 = 0x131;
    pub const BTN_NORTH: u16 = 0x133;
    pub const BTN_WEST: u16 = 0x134;
    pub const BTN_TL: u16 = 0x136;
    pub const BTN_TR: u16 = 0x137;
    pub const BTN_TL2: u16 = 0x138;
    pub const BTN_TR2: u16 = 0x139;
    pub const BTN_SELECT: u16 = 0x13a;
    pub const BTN_START: u16 = 0x13b;
    pub const BTN_MODE: u16 = 0x13c;
    pub const BTN_THUMBL: u16 = 0x13d;
    pub const BTN_THUMBR: u16 = 0x13e;
    pub const BTN_DPAD_UP: u16 = 0x220;
    pub const BTN_DPAD_DOWN: u16 = 0x221;
    pub const BTN_DPAD_LEFT: u16 = 0x222;
    pub const BTN_DPAD_RIGHT: u16 = 0x223;
    /// The largest number a key can have (`KEY_MAX`).
    pub const KEY_MOST: u16 = 0x2ff;

    pub const ABS_X: u16 = 0x00;
    pub const ABS_Y: u16 = 0x01;
    pub const ABS_Z: u16 = 0x02;
    pub const ABS_RX: u16 = 0x03;
    pub const ABS_RY: u16 = 0x04;
    pub const ABS_RZ: u16 = 0x05;
    pub const ABS_HAT0X: u16 = 0x10;
    pub const ABS_HAT0Y: u16 = 0x11;
    pub const ABS_HAT2X: u16 = 0x14;
    pub const ABS_HAT2Y: u16 = 0x15;
}

/// Be the only reader of a device (`EVIOCGRAB`).
const EVIOCGRAB: libc::c_ulong = iow(0x90, size_of::<libc::c_int>());
/// Which keys are down, one bit for each (`EVIOCGKEY`), and which keys a device has at all
/// (`EVIOCGBIT` for the kind of event that keys are).
const KEY_BYTES: usize = code::KEY_MOST as usize / 8 + 1;
const EVIOCGKEY: libc::c_ulong = ior(0x18, KEY_BYTES);
const EVIOCGBIT_KEY: libc::c_ulong = ior(0x20 + code::KEY as u8, KEY_BYTES);

/// One thing the driver of a device said: the kind of event, which button or axis, and
/// its value.
pub type Said = (u16, u16, i32);

/// Cut what was read from an input device into the events it holds. A part of an event at
/// the end stays in `bytes` for the next time.
pub fn events(bytes: &mut Vec<u8>) -> Vec<Said> {
    const EVENT: usize = size_of::<libc::input_event>();
    let whole = bytes.len() / EVENT * EVENT;
    let said = bytes[..whole]
        .as_chunks::<EVENT>()
        .0
        .iter()
        .map(|event| {
            let short = |at: usize| u16::from_ne_bytes([event[at], event[at + 1]]);
            let at = offset_of!(libc::input_event, value);
            let value = i32::from_ne_bytes([event[at], event[at + 1], event[at + 2], event[at + 3]]);
            (short(offset_of!(libc::input_event, type_)), short(offset_of!(libc::input_event, code)), value)
        })
        .collect();
    bytes.drain(..whole);
    said
}

/// Everything the driver of a game controller says about its sticks, triggers and buttons.
///
/// Only a stand-in reads what it says: it has to pass it on, because the program it stands in
/// front of hears nothing else. Nothing of it is kept. [`Presses`] only asks how things stand.
pub struct Inputs {
    file: File,
    unread: Vec<u8>,
}

impl Inputs {
    pub fn open(node: &Path) -> io::Result<Inputs> {
        let file = OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK).open(node)?;
        Ok(Inputs { file, unread: Vec::new() })
    }

    pub fn fd(&self) -> RawFd {
        self.file.as_raw_fd()
    }

    /// Be the only one who hears the controller, so that no program is told every press
    /// twice, once by the controller and once by its stand-in. It ends with this reader.
    pub fn keep_to_self(&self) -> io::Result<()> {
        let on: libc::c_int = 1;
        // SAFETY: the request takes a plain number as its argument.
        if unsafe { libc::ioctl(self.file.as_raw_fd(), EVIOCGRAB as _, on) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    /// Where an axis stands and its least and largest reading. `None` for an axis the
    /// controller does not have, which the kernel reports as one that goes nowhere.
    pub fn axis(&self, axis: u16) -> Option<(i32, i32, i32)> {
        // SAFETY: an all-zero `input_absinfo` is a valid value of this plain struct.
        let mut info: libc::input_absinfo = unsafe { std::mem::zeroed() };
        // SAFETY: the request matches the argument type, which the kernel fills in.
        if unsafe { libc::ioctl(self.file.as_raw_fd(), eviocgabs(axis as u8) as _, &mut info) } < 0 {
            return None;
        }
        (info.minimum < info.maximum).then_some((info.value, info.minimum, info.maximum))
    }

    /// The answer to one of the two questions about keys, one bit for each.
    fn key_bits(&self, question: libc::c_ulong) -> io::Result<[u8; KEY_BYTES]> {
        let mut bits = [0u8; KEY_BYTES];
        // SAFETY: the request carries the size of the array the kernel fills in.
        if unsafe { libc::ioctl(self.file.as_raw_fd(), question as _, bits.as_mut_ptr()) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(bits)
    }

    /// The keys one of the two questions about keys names.
    fn keys(&self, question: libc::c_ulong) -> io::Result<Vec<u16>> {
        let bits = self.key_bits(question)?;
        Ok((0..=code::KEY_MOST).filter(|key| bits[usize::from(*key) / 8] & (1 << (key % 8)) != 0).collect())
    }

    /// The keys that are down right now.
    pub fn keys_down(&self) -> io::Result<Vec<u16>> {
        self.keys(EVIOCGKEY)
    }

    /// The keys the controller has.
    pub fn keys_there(&self) -> io::Result<Vec<u16>> {
        self.keys(EVIOCGBIT_KEY)
    }

    /// What the controller said since the last call. An error means that it is gone.
    pub fn said(&mut self) -> io::Result<Vec<Said>> {
        let mut piece = [0u8; 64 * size_of::<libc::input_event>()];
        loop {
            match self.file.read(&mut piece) {
                Ok(0) => return Err(io::Error::other("the device closed")),
                Ok(len) => self.unread.extend_from_slice(&piece[..len]),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        Ok(events(&mut self.unread))
    }
}

/// A reading between `least` and `most` on the scale of 0 to 255.
pub fn scaled(value: i32, least: i32, most: i32) -> u8 {
    let span = i64::from(most) - i64::from(least);
    if span <= 0 {
        return 0;
    }
    let above = (i64::from(value) - i64::from(least)).clamp(0, span);
    ((above * 255 + span / 2) / span) as u8
}

/// How long a rumble that was started counts as running when nothing more is heard of it.
///
/// Programs built on SDL, Steam among them, never say stop: they start a rumble of no
/// strength instead, which looks the same from here. But they say a running rumble again
/// every two seconds, so one that is not heard of for longer than that has ended.
const PLAYS_FOR: Duration = Duration::from_millis(2_500);
/// Force-feedback codes from here on are settings, such as gain, and not effects.
const FIRST_SETTING: u16 = 0x60;

/// Which rumble effects of a device are running, from the events the kernel shows every
/// reader. The events say which effect was started or stopped, never how strong it is.
#[derive(Debug, Default)]
pub struct Running {
    /// Effect and when it stops counting.
    effects: Vec<(u16, Instant)>,
    /// The bytes of an event that has not arrived whole.
    rest: Vec<u8>,
}

impl Running {
    /// Take in events as the kernel wrote them. `own` is the effect of this program, which
    /// does not count.
    pub fn take(&mut self, bytes: &[u8], own: Option<u16>, now: Instant) {
        const SIZE: usize = size_of::<libc::input_event>();
        const TYPE: usize = offset_of!(libc::input_event, type_);
        const CODE: usize = offset_of!(libc::input_event, code);
        const VALUE: usize = offset_of!(libc::input_event, value);
        self.rest.extend_from_slice(bytes);
        let (events, _) = self.rest.as_chunks::<SIZE>();
        let whole = events.len() * SIZE;
        for event in events {
            let kind = u16::from_ne_bytes([event[TYPE], event[TYPE + 1]]);
            let code = u16::from_ne_bytes([event[CODE], event[CODE + 1]]);
            let value =
                i32::from_ne_bytes([event[VALUE], event[VALUE + 1], event[VALUE + 2], event[VALUE + 3]]);
            if kind != EV_FF || code >= FIRST_SETTING || Some(code) == own {
                continue;
            }
            self.effects.retain(|(effect, _)| *effect != code);
            if value > 0 {
                self.effects.push((code, now + PLAYS_FOR));
            }
        }
        self.rest.drain(..whole);
    }

    /// Whether any effect counts as running at `now`.
    pub fn any(&mut self, now: Instant) -> bool {
        self.effects.retain(|(_, until)| *until > now);
        !self.effects.is_empty()
    }
}

/// Watches what other programs do with the rumble of an input device.
///
/// It asks the kernel for force-feedback events only, so nothing a person presses or moves
/// is ever read here.
///
/// The kernel hands an event to readers when the packet it belongs to ends. A program that
/// starts a rumble writes that one event and no end, so it would lie there until the
/// controller next reports a button or a stick, which a controller at rest does not do.
/// Before reading, the watcher therefore ends the packet itself. An end with nothing before
/// it is dropped by the kernel and reaches nobody.
pub struct Watch {
    file: File,
    running: Running,
}

impl Watch {
    pub fn open(node: &Path) -> io::Result<Watch> {
        let file = OpenOptions::new().read(true).write(true).custom_flags(libc::O_NONBLOCK).open(node)?;
        let mask = InputMask {
            type_: 0,
            codes_size: size_of_val(&ONLY_FORCE_FEEDBACK) as u32,
            codes_ptr: ONLY_FORCE_FEEDBACK.as_ptr() as u64,
        };
        // SAFETY: the request matches the argument type, and the bitmap it points to is a
        // static that outlives the call.
        if unsafe { libc::ioctl(file.as_raw_fd(), EVIOCSMASK as _, &mask) } < 0 {
            // Without the mask every event would be read. Rather not watch at all.
            return Err(io::Error::last_os_error());
        }
        Ok(Watch { file, running: Running::default() })
    }

    /// Whether a program other than this one is rumbling the device at `now`. `own` is the
    /// effect of this program. An error means the device is gone.
    pub fn driven(&mut self, own: Option<u16>, now: Instant) -> io::Result<bool> {
        self.end_the_packet()?;
        let mut events = [0u8; 64 * size_of::<libc::input_event>()];
        loop {
            match self.file.read(&mut events) {
                Ok(0) => break,
                Ok(n) => self.running.take(&events[..n], own, now),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        Ok(self.running.any(now))
    }

    /// Have the kernel hand out what waits for the end of a packet.
    fn end_the_packet(&mut self) -> io::Result<()> {
        // SAFETY: `input_event` is plain data and all-zero is a valid value.
        let mut event: libc::input_event = unsafe { std::mem::zeroed() };
        event.type_ = EV_SYN;
        event.code = SYN_REPORT;
        // SAFETY: the struct is plain data, read as bytes for its exact size.
        let bytes = unsafe {
            std::slice::from_raw_parts((&raw const event).cast::<u8>(), size_of::<libc::input_event>())
        };
        self.file.write_all(bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg(target_pointer_width = "64")]
    fn ioctl_numbers_match_the_kernel_headers() {
        assert_eq!(EVIOCSFF, 0x4030_4580);
        assert_eq!(EVIOCRMFF, 0x4004_4581);
        assert_eq!(EVIOCSMASK, 0x4010_4593);
        assert_eq!(size_of::<libc::input_event>(), 24);
    }

    #[test]
    fn the_mask_lets_force_feedback_through_and_nothing_else() {
        // Bit 21 is EV_FF. Keys are type 1, sticks and triggers type 3.
        assert_eq!(ONLY_FORCE_FEEDBACK, [1 << 21]);
        assert_eq!(ONLY_FORCE_FEEDBACK[0].count_ones(), 1);
    }

    #[test]
    fn the_mask_has_a_length_the_kernel_takes() {
        // The kernel answers EINVAL to a bitmap that is not a whole number of its `long`.
        // Four bytes were refused by a real kernel while every test here passed.
        assert_eq!(size_of_val(&ONLY_FORCE_FEEDBACK) % size_of::<libc::c_long>(), 0);
        assert!(size_of_val(&ONLY_FORCE_FEEDBACK) * 8 > usize::from(EV_FF));
    }

    /// One event the way the kernel writes it.
    fn event(kind: u16, code: u16, value: i32) -> Vec<u8> {
        let mut bytes = vec![0u8; size_of::<libc::input_event>()];
        bytes[offset_of!(libc::input_event, type_)..][..2].copy_from_slice(&kind.to_ne_bytes());
        bytes[offset_of!(libc::input_event, code)..][..2].copy_from_slice(&code.to_ne_bytes());
        bytes[offset_of!(libc::input_event, value)..][..4].copy_from_slice(&value.to_ne_bytes());
        bytes
    }

    const EV_KEY: u16 = 0x01;

    #[test]
    fn a_started_effect_runs_until_it_is_stopped() {
        let start = Instant::now();
        let mut running = Running::default();
        assert!(!running.any(start));
        running.take(&event(EV_FF, 3, 1), None, start);
        assert!(running.any(start));
        assert!(running.any(start + Duration::from_secs(1)));
        running.take(&event(EV_FF, 3, 0), None, start + Duration::from_secs(1));
        assert!(!running.any(start + Duration::from_secs(1)));
    }

    #[test]
    fn an_effect_that_is_not_heard_of_again_has_ended() {
        let start = Instant::now();
        let mut running = Running::default();
        running.take(&event(EV_FF, 0, 1), None, start);
        assert!(running.any(start + Duration::from_millis(2_400)));
        assert!(!running.any(start + Duration::from_millis(2_600)));
        // Said again every two seconds, as SDL does, it keeps running.
        let mut running = Running::default();
        for round in 0..5u64 {
            let now = start + Duration::from_secs(2 * round);
            running.take(&event(EV_FF, 0, 1), None, now);
            assert!(running.any(now + Duration::from_millis(1_999)), "round {round}");
        }
    }

    #[test]
    fn the_effect_of_this_program_does_not_count() {
        let start = Instant::now();
        let mut running = Running::default();
        running.take(&event(EV_FF, 5, 1), Some(5), start);
        assert!(!running.any(start));
        running.take(&event(EV_FF, 6, 1), Some(5), start);
        assert!(running.any(start), "another effect on the same device does");
    }

    #[test]
    fn settings_and_other_events_are_not_effects() {
        let start = Instant::now();
        let mut running = Running::default();
        running.take(&event(EV_FF, 0x60, 0xffff), None, start);
        running.take(&event(EV_FF, 0x61, 1), None, start);
        running.take(&event(EV_KEY, 3, 1), None, start);
        running.take(&event(EV_SYN, 0, 0), None, start);
        assert!(!running.any(start));
    }

    #[test]
    fn several_effects_are_told_apart_and_events_may_arrive_in_pieces() {
        let start = Instant::now();
        let mut running = Running::default();
        let mut bytes = event(EV_FF, 1, 1);
        bytes.extend(event(EV_FF, 2, 1));
        bytes.extend(event(EV_FF, 1, 0));
        let (first, second) = bytes.split_at(31);
        running.take(first, None, start);
        running.take(second, None, start);
        assert!(running.any(start), "effect 2 still runs");
        running.take(&event(EV_FF, 2, 0), None, start);
        assert!(!running.any(start));
    }

    #[test]
    fn the_requests_of_a_stand_in_have_the_numbers_the_kernel_expects() {
        // Printed by a C program from `linux/input.h` of kernel 7.4.
        assert_eq!(EVIOCGRAB, 0x4004_4590);
        assert_eq!(ior(0x18, 96), 0x8060_4518, "EVIOCGKEY(96)");
        assert_eq!(EVIOCGBIT_KEY, 0x8060_4521, "EVIOCGBIT(EV_KEY, 96)");
        assert_eq!(KEY_BYTES, 96);
        assert_eq!(size_of::<libc::input_event>(), 24);
    }

    #[test]
    fn what_is_read_is_cut_into_events_and_a_part_of_one_waits() {
        let mut bytes = event(code::KEY, code::BTN_SOUTH, 1);
        bytes.extend(event(code::ABS, code::ABS_RZ, -7));
        let half = event(code::SYN, 0, 0);
        bytes.extend(&half[..10]);
        assert_eq!(events(&mut bytes), [(code::KEY, code::BTN_SOUTH, 1), (code::ABS, code::ABS_RZ, -7)]);
        assert_eq!(bytes.len(), 10);
        bytes.extend(&half[10..]);
        assert_eq!(events(&mut bytes), [(code::SYN, 0, 0)]);
        assert!(bytes.is_empty());
        assert!(events(&mut bytes).is_empty());
    }

    #[test]
    fn the_question_about_an_axis_has_the_number_the_kernel_expects() {
        // EVIOCGABS(ABS_Z) and EVIOCGABS(ABS_RZ) from linux/input.h, for a 24-byte answer.
        assert_eq!(size_of::<libc::input_absinfo>(), 24);
        assert_eq!(eviocgabs(TRIGGER_AXES[0]), 0x8018_4542);
        assert_eq!(eviocgabs(TRIGGER_AXES[1]), 0x8018_4545);
    }

    #[test]
    fn readings_are_brought_to_one_scale() {
        assert_eq!(scaled(0, 0, 255), 0);
        assert_eq!(scaled(255, 0, 255), 255);
        assert_eq!(scaled(128, 0, 255), 128);
        // A trigger that counts to 1023, and one that rests at the low end of a signed range.
        assert_eq!(scaled(1_023, 0, 1_023), 255);
        assert_eq!(scaled(512, 0, 1_023), 128);
        assert_eq!(scaled(-32_768, -32_768, 32_767), 0);
        assert_eq!(scaled(32_767, -32_768, 32_767), 255);
        assert_eq!(scaled(0, -32_768, 32_767), 128);
        // Readings outside what the device says it gives, and a device that says nothing.
        assert_eq!(scaled(300, 0, 255), 255);
        assert_eq!(scaled(-5, 0, 255), 0);
        assert_eq!(scaled(7, 0, 0), 0);
        assert_eq!(scaled(7, 9, 3), 0);
        assert_eq!(scaled(i32::MAX, i32::MIN, i32::MAX), 255);
    }

    /// The input node of a connected controller for the tests that need one: the first that
    /// has force feedback and that this user may open. `PAD_HAPTICS_PAD` narrows the choice
    /// to controllers whose name contains its value, for when more than one is connected.
    fn live_node() -> std::path::PathBuf {
        let wanted = std::env::var("PAD_HAPTICS_PAD").unwrap_or_default().to_lowercase();
        crate::discover::pads()
            .iter()
            .filter(|pad| pad.name.to_lowercase().contains(&wanted))
            .flat_map(|pad| pad.ff.iter())
            .find(|f| f.usable)
            .map(|f| f.node.clone())
            .expect("a controller with force feedback that this user may open")
    }

    // With a controller. Not run by `cargo test`: it needs one to be connected and awake.
    //     cargo test -p pad-haptics live_triggers -- --ignored --nocapture
    #[test]
    #[ignore = "needs a connected controller"]
    fn live_triggers_of_a_connected_controller_are_read() {
        let node = live_node();
        let triggers = Triggers::open(&node).unwrap();
        let first = triggers.read().unwrap();
        println!("{}: triggers at {first:?}", node.display());
        // Asking again changes nothing, and nothing has to be drained.
        for _ in 0..100 {
            triggers.read().unwrap();
        }
    }

    // With a controller, which rumbles for a moment. This is the test that meets the kernel:
    // the filter has to be taken, and what another program starts has to be seen at once,
    // also while the controller reports nothing.
    //     cargo test -p pad-haptics live_another -- --ignored --nocapture
    #[test]
    #[ignore = "needs a connected controller, which rumbles for a moment"]
    fn live_another_programs_rumble_is_seen_and_its_own_is_not() {
        let node = live_node();
        let mut watch = Watch::open(&node).expect("the kernel takes the filter");
        assert!(!watch.driven(None, Instant::now()).unwrap(), "nothing rumbles yet");

        // Another program is another open file.
        let mut other = Rumble::open(&node).unwrap();
        other.play(0x3000, 0x3000, 400).unwrap();
        let effect = other.id();
        assert!(effect.is_some());
        assert!(watch.driven(None, Instant::now()).unwrap(), "what another program started is seen at once");

        // The same event does not count for the program that started it.
        let mut own = Watch::open(&node).unwrap();
        other.play(0x3000, 0x3000, 400).unwrap();
        assert!(!own.driven(effect, Instant::now()).unwrap(), "its own effect does not count");

        other.stop().unwrap();
        assert!(!watch.driven(None, Instant::now()).unwrap(), "and it is seen to stop");
        println!("{}: another program's rumble was seen to start and to stop", node.display());
    }

    #[test]
    fn a_press_is_a_button_that_was_up_before() {
        assert!(newly(&[0, 0], &[0, 4]));
        assert!(newly(&[0, 4], &[1, 4]));
        assert!(!newly(&[1, 4], &[1, 4]), "held");
        assert!(!newly(&[1, 4], &[0, 4]), "let go");
    }
}
