//! Four-motor controllers of one maker over their vendor channel: read what the controller says about
//! itself, drive its four vibration motors, and check the result with the controller's own
//! sensors.

pub mod rig;

use std::io;
use std::path::Path;
use std::time::{Duration, Instant};

use hid_topology::{Reports, TopLevel, read_descriptor};
use quad_proto::profile::{
    BREAK_PRESETS, DAMPING_PRESETS, PROFILE_LEN, Profile, TriggerEffect, TriggerEffectKind, VIBRATION_PRESETS,
};
use quad_proto::{
    self as proto, ConfigBlock, FirmwareInfo, KeyState, Keys, ModuleKind, Motors, Reply, Request, Session,
    Status, Store,
};

use crate::discover::{self, Channel, ff};
use crate::evdev::Rumble;
use crate::hidraw::Port;
use crate::journal::{Dir, Journal};
use crate::rig::{KnownRumble, Watching, watching};
use crate::stats::Axis;
use crate::{Args, nap, stopping};

/// What a channel of this protocol declares about itself, byte for byte, read from a real
/// 2.4 GHz receiver. A channel is taken for one of this protocol only when it declares
/// exactly this, whoever made it: the same bytes mean other things to other controllers, so
/// nothing is sent to a channel that says anything else. A fixed value cannot be avoided
/// here, and this is the only place it appears. A model or a way of connecting that
/// declares something else is not recognised until its declaration is added.
const DECLARATION: [u8; 32] = [
    0x06, 0x80, 0xFF, 0x09, 0x01, 0xA1, 0x01, 0x85, 0x02, 0x09, 0x02, 0xA1, 0x00, 0x09, 0x03, 0x15, 0x00,
    0x26, 0xFF, 0x00, 0x75, 0x08, 0x95, 0x3F, 0x81, 0x02, 0x09, 0x05, 0x91, 0x02, 0xC0, 0xC0,
];

/// Usage of the channel.
const CHANNEL_USAGE: TopLevel = TopLevel { page: 0xFF80, usage: 0x01 };

/// Pause between two writes.
const WRITE_GAP: Duration = Duration::from_millis(20);
/// How often the controller is told that a host is listening. It reports its key state only
/// for a while after such a ping.
const PING_EVERY: Duration = Duration::from_millis(400);
/// Longest a single `vibrate` call keeps motors running.
const MAX_HOLD_MS: u64 = 5_000;
/// Length of the configuration record of one module slot.
const MODULE_CONFIG_LEN: usize = 192;

/// The transport takes a frame of this protocol once the protocol has cleared it.
impl crate::hidraw::Cleared for quad_proto::Cleared {
    fn bytes(&self) -> &[u8] {
        self.bytes()
    }
}

/// Whether a raw HID channel speaks this protocol.
pub fn is_channel(channel: &Channel) -> bool {
    channel.info.own == [CHANNEL_USAGE]
        && read_descriptor(&channel.info.hid_dir).is_ok_and(|declared| declared == DECLARATION)
}

/// Whether the reports a channel declares are the ones this protocol uses: frames of one
/// length under one id, in both directions.
fn takes_these_reports(reports: &Reports) -> bool {
    let frame = (proto::REPORT_ID, proto::FRAME_LEN - 1);
    reports.input.contains(&frame) && reports.output.contains(&frame)
}

/// How long each step of a procedure takes.
#[derive(Debug, Clone, Copy)]
pub struct Timing {
    /// Wait for the answer to one request.
    pub reply: Duration,
    /// Wait for the answer to one key-state poll.
    pub poll: Duration,
    /// Wait for the pieces of a configuration read.
    pub read: Duration,
    /// Listen for reports nobody asked for.
    pub listen: Duration,
    /// Watch the sensors with the motors off.
    pub quiet: Duration,
    /// Keep a motor running.
    pub hold: Duration,
    /// Let a motor spin down.
    pub settle: Duration,
    /// Watch the sensors after a motor stopped.
    pub after: Duration,
}

impl Timing {
    pub const REAL: Timing = Timing {
        reply: Duration::from_millis(250),
        poll: Duration::from_millis(60),
        read: Duration::from_millis(700),
        listen: Duration::from_millis(1000),
        quiet: Duration::from_millis(1500),
        hold: Duration::from_millis(800),
        settle: Duration::from_millis(250),
        after: Duration::from_millis(400),
    };
}

/// What a channel must be able to do. The real one is a raw HID node; the tests use a
/// simulated controller.
pub trait Wire {
    fn write(&mut self, frame: &proto::Cleared) -> io::Result<()>;
    fn read(&mut self, timeout: Duration) -> Option<Vec<u8>>;
}

impl Wire for Port {
    fn write(&mut self, frame: &proto::Cleared) -> io::Result<()> {
        Port::write(self, frame, WRITE_GAP)
    }

    fn read(&mut self, timeout: Duration) -> Option<Vec<u8>> {
        Port::read(self, timeout)
    }
}

/// The sensor values of a key report that can show a shaking controller.
pub const AXES: [&str; 6] = ["LX", "LY", "RX", "RY", "LT", "RT"];

fn axes_of(keys: &Keys) -> [u8; 6] {
    [keys.lx, keys.ly, keys.rx, keys.ry, keys.lt, keys.rt]
}

/// What the sensors did during one stretch of time.
#[derive(Debug, Clone)]
pub struct Window {
    pub label: String,
    pub axes: [Axis; 6],
    pub asked: u32,
    pub answered: u32,
    /// Every button seen pressed.
    pub buttons: u32,
    /// Reports other than key state that arrived meanwhile.
    pub others: Vec<String>,
}

impl Window {
    /// Names of the axes that moved clearly more than in `quiet`.
    pub fn livelier_than(&self, quiet: &Window) -> Vec<&'static str> {
        AXES.iter()
            .zip(self.axes.iter().zip(&quiet.axes))
            .filter(|(_, (a, q))| a.livelier_than(q))
            .map(|(n, _)| *n)
            .collect()
    }

    fn row(&self) -> String {
        let cells: Vec<String> =
            self.axes.iter().map(|a| format!("{:>3}/{:<4.2}", a.span(), a.restlessness())).collect();
        format!("{:<26} {}   polls {}/{}", self.label, cells.join(" "), self.answered, self.asked)
    }
}

fn table_head() -> String {
    let cells: Vec<String> = AXES.iter().map(|n| format!("{n:^8}")).collect();
    format!("{:<26} {}   (span / share of polls that changed)", "", cells.join(" "))
}

/// An open vendor channel. Dropping it stops the motors.
pub struct Link {
    wire: Box<dyn Wire>,
    /// The same controller's kernel rumble, when there is one.
    known_rumble: Option<Box<dyn KnownRumble>>,
    /// What a game does with that rumble, when it can be watched.
    rumble_watch: Option<Box<dyn Watching>>,
    /// The input device that games read.
    input: Option<std::path::PathBuf>,
    pub journal: Journal,
    pub timing: Timing,
    /// Controller name and node, for headings.
    pub title: String,
    /// Set when a motor is asked to run and cleared when a stop has gone out, so the motors
    /// are stopped on the way out exactly when they may still be running.
    motors_may_run: bool,
    /// How often to ping while key state is wanted.
    pub ping_every: Duration,
    last_ping: Option<Instant>,
    /// Vibration commands written, and how many of them the controller answered.
    pub vibrations_sent: u32,
    pub vibrations_answered: u32,
    /// The flag of the last answer to a vibration command.
    pub last_vibration_flag: Option<u8>,
    /// Leave pings and key-state polls out of the journal. For a page that polls for as long
    /// as it is open; a procedure that proves something keeps them in.
    pub quiet_polls: bool,
}

impl Link {
    pub fn open(command: &str, wanted: Option<&Path>) -> Result<Link, String> {
        let pads = discover::pads();
        let mut found: Vec<(&discover::Pad, &Channel)> = Vec::new();
        for pad in &pads {
            for channel in pad.channels.iter().filter(|c| is_channel(c)) {
                if wanted.is_none_or(|w| w == channel.node) {
                    found.push((pad, channel));
                }
            }
        }
        let (pad, channel) = match found.as_slice() {
            [] => {
                return Err("no controller with this vendor channel found.\n\
                     A 2.4 GHz receiver only shows its controller while the controller is awake:\n\
                     press a button on it and try again. `pad-haptics probe` lists what is connected."
                    .to_string());
            }
            [one] => *one,
            many => {
                let nodes: Vec<String> =
                    many.iter().map(|(p, c)| format!("  {}  {}", c.node.display(), p.name)).collect();
                return Err(format!(
                    "several controllers with this vendor channel are connected, pick one with --node:\n{}",
                    nodes.join("\n")
                ));
            }
        };
        Link::connect(pad, channel, || Journal::create(command))
    }

    /// Open the vendor channel `channel` of `pad`. The journal is only asked for once the
    /// channel is open, so a failed attempt leaves no empty record.
    pub fn connect(
        pad: &discover::Pad,
        channel: &Channel,
        journal: impl FnOnce() -> Journal,
    ) -> Result<Link, String> {
        if !channel.usable {
            return Err(format!(
                "{} belongs to {} but this user may not open it.\n\
                 Run ./install.sh from the pad-haptics repository once: it installs a udev rule that\n\
                 opens the raw channels of game controllers to the person at the seat.",
                channel.node.display(),
                pad.name
            ));
        }
        // Nothing is written to a channel that does not declare the frames of this protocol.
        if !channel.declares().is_some_and(|reports| takes_these_reports(&reports)) {
            return Err(format!(
                "{} does not declare the reports this protocol uses; nothing was sent",
                channel.node.display()
            ));
        }
        let port =
            Port::open(&channel.node).map_err(|e| format!("cannot open {}: {e}", channel.node.display()))?;
        let title = format!("{} on {}", pad.name, channel.node.display());
        let mut journal = journal();
        journal.note("device", &title);
        let (known_rumble, rumble_watch) = pad
            .ff
            .iter()
            .filter(|f| f.usable && f.caps.has(ff::RUMBLE))
            .find_map(|f| Some((Rumble::open(&f.node).ok()?, watching(&f.node))))
            .map_or((None, None), |(rumble, watch)| (Some(Box::new(rumble) as Box<dyn KnownRumble>), watch));
        Ok(Link {
            wire: Box::new(port),
            known_rumble,
            rumble_watch,
            input: pad.ff.iter().find(|f| f.usable && f.caps.has(ff::RUMBLE)).map(|f| f.node.clone()),
            journal,
            timing: Timing::REAL,
            title,
            motors_may_run: false,
            ping_every: PING_EVERY,
            last_ping: None,
            vibrations_sent: 0,
            vibrations_answered: 0,
            last_vibration_flag: None,
            quiet_polls: false,
        })
    }

    pub fn has_kernel_rumble(&self) -> bool {
        self.known_rumble.is_some()
    }

    /// Whether a motor was asked to run and no stop has gone out since.
    pub fn motors_may_run(&self) -> bool {
        self.motors_may_run
    }

    /// The kernel's rumble of the same controller, 0 to 65535 each, for at most `ms`.
    pub fn kernel_play(&mut self, strong: u16, weak: u16, ms: u16) -> Result<(), String> {
        match &mut self.known_rumble {
            Some(rumble) => {
                self.motors_may_run = true;
                rumble.play(strong, weak, ms)
            }
            None => Err("no kernel rumble for this controller".to_string()),
        }
    }

    pub fn kernel_stop(&mut self) {
        if let Some(rumble) = &mut self.known_rumble {
            rumble.stop();
        }
    }

    /// Whether a game rumbles the controller through the kernel at `now`. `None` when that
    /// cannot be watched.
    pub fn game_rumbles(&mut self, now: Instant) -> Option<bool> {
        let own = self.known_rumble.as_ref().and_then(|rumble| rumble.id());
        self.rumble_watch.as_mut()?.driven(own, now).ok()
    }

    pub fn print_head(&self, what: &str) {
        println!("{what}: {}", self.title);
        if let Some(path) = self.journal.path() {
            println!("journal: {}", path.display());
        }
    }

    fn send(&mut self, request: Request, note: &str) -> Result<(), String> {
        let frame = request.cleared().map_err(|e| e.to_string())?;
        if !(self.quiet_polls && matches!(request, Request::Ping | Request::KeyState)) {
            self.journal.frame(Dir::Tx, request.name(), frame.bytes(), note);
        }
        self.wire.write(&frame).map_err(|e| format!("write to the controller failed: {e}"))?;
        if matches!(request, Request::Vibrate(_)) {
            self.vibrations_sent += 1;
        }
        Ok(())
    }

    /// Tell the controller that a host is listening, unless it was told a moment ago. Without
    /// this it does not answer key-state requests.
    fn keep_listening(&mut self) -> Result<(), String> {
        if self.last_ping.is_none_or(|at| at.elapsed() >= self.ping_every) {
            self.send(Request::Ping, "")?;
            self.last_ping = Some(Instant::now());
        }
        Ok(())
    }

    /// The next report of this protocol, or `None` when none arrives before `timeout`.
    fn next(&mut self, timeout: Duration) -> Option<Reply> {
        let deadline = Instant::now() + timeout;
        loop {
            let left = deadline.checked_duration_since(Instant::now())?;
            let report = self.wire.read(left)?;
            match proto::parse(&report) {
                Some(reply) => {
                    if !(self.quiet_polls && matches!(reply, Reply::Session(_) | Reply::KeyState(_))) {
                        self.journal.frame(Dir::Rx, reply.name(), &report, "");
                    }
                    if let Reply::Vibrated { flag } = reply {
                        self.vibrations_answered += 1;
                        self.last_vibration_flag = Some(flag);
                    }
                    return Some(reply);
                }
                None => self.journal.frame(Dir::Rx, "foreign", &report, ""),
            }
        }
    }

    /// Send `request` up to `tries` times until `pick` accepts one of the replies.
    fn ask<T>(
        &mut self,
        request: Request,
        tries: u32,
        pick: impl Fn(&Reply) -> Option<T>,
    ) -> Result<Option<T>, String> {
        for _ in 0..tries {
            if stopping() {
                break;
            }
            self.send(request, "")?;
            let deadline = Instant::now() + self.timing.reply;
            while let Some(left) = deadline.checked_duration_since(Instant::now()) {
                match self.next(left) {
                    Some(reply) => {
                        if let Some(value) = pick(&reply) {
                            return Ok(Some(value));
                        }
                    }
                    None => break,
                }
            }
        }
        Ok(None)
    }

    pub fn firmware(&mut self) -> Result<Option<FirmwareInfo>, String> {
        self.ask(Request::FirmwareInfo, 3, |r| match r {
            Reply::FirmwareInfo(f) => Some(*f),
            _ => None,
        })
    }

    pub fn status(&mut self) -> Result<Option<Status>, String> {
        self.ask(Request::Status, 3, |r| match r {
            Reply::Status(s) => Some(*s),
            _ => None,
        })
    }

    pub fn session(&mut self) -> Result<Option<Session>, String> {
        self.ask(Request::Ping, 3, |r| match r {
            Reply::Session(s) => Some(*s),
            _ => None,
        })
    }

    pub fn key_state(&mut self) -> Result<Option<KeyState>, String> {
        self.keep_listening()?;
        self.ask(Request::KeyState, 3, |r| match r {
            Reply::KeyState(k) => Some(*k),
            _ => None,
        })
    }

    /// Everything that arrives within `length` without asking for it.
    pub fn listen(&mut self, length: Duration) -> Vec<Reply> {
        let deadline = Instant::now() + length;
        let mut heard = Vec::new();
        while let Some(left) = deadline.checked_duration_since(Instant::now()) {
            match self.next(left) {
                Some(reply) => heard.push(reply),
                None => break,
            }
        }
        heard
    }

    /// Read `len` bytes of a store or of a module slot. `None` when the controller does not
    /// hand out all of it.
    pub fn read_area(&mut self, area: Area, len: usize) -> Result<Option<Vec<u8>>, String> {
        const UNIT: usize = 16;
        // The length field of a read has six bits.
        const MAX_RUN: usize = 63;
        let units = len.div_ceil(UNIT);
        let mut data = vec![0u8; units * UNIT];
        let mut have = vec![false; units];
        for _round in 0..4 {
            if stopping() {
                break;
            }
            for (start, count) in missing_runs(&have, MAX_RUN) {
                let (addr, len) = ((start * UNIT) as u16, (count * UNIT) as u16);
                let request = match area {
                    Area::Store(store) => Request::ReadConfig { store, addr, len },
                    Area::Slot(slot) => Request::ReadSlotConfig { slot, addr, len },
                };
                self.send(request, &format!("{area:?} bytes {addr}..{}", addr + len))?;
            }
            let deadline = Instant::now() + self.timing.read;
            while have.contains(&false) {
                let Some(left) = deadline.checked_duration_since(Instant::now()) else {
                    break;
                };
                match self.next(left) {
                    Some(Reply::Config(block)) if area.owns(&block) => {
                        let first = block.addr as usize / UNIT;
                        for (i, chunk) in block.data.as_chunks::<UNIT>().0.iter().enumerate() {
                            if let Some(slot) = have.get_mut(first + i) {
                                data[(first + i) * UNIT..(first + i + 1) * UNIT].copy_from_slice(chunk);
                                *slot = true;
                            }
                        }
                    }
                    Some(_) => {}
                    None => break,
                }
            }
            if !have.contains(&false) {
                data.truncate(len);
                return Ok(Some(data));
            }
        }
        let got = have.iter().filter(|h| **h).count();
        self.journal.note("read-incomplete", &format!("{area:?}: {got} of {units} units"));
        Ok(None)
    }

    /// Set the four motors. Sent twice.
    pub fn vibrate(&mut self, motors: Motors, note: &str) -> Result<(), String> {
        if !motors.is_off() {
            self.motors_may_run = true;
        }
        self.send(Request::Vibrate(motors), note)?;
        self.send(Request::Vibrate(motors), note)
    }

    /// Switch all motors off. Never fails: this runs on every way out. Whether the controller
    /// took it.
    pub fn stop_motors(&mut self) -> bool {
        let mut delivered = false;
        for _ in 0..3 {
            delivered |= self.send(Request::Vibrate(Motors::OFF), "stop").is_ok();
        }
        if let Some(rumble) = &mut self.known_rumble {
            rumble.stop();
        }
        if delivered {
            self.motors_may_run = false;
        }
        delivered
    }

    /// Poll the key state for `length` and collect what the sensors did.
    pub fn observe(&mut self, label: &str, length: Duration) -> Result<Window, String> {
        let mut window = Window {
            label: label.to_string(),
            axes: [Axis::default(); 6],
            asked: 0,
            answered: 0,
            buttons: 0,
            others: Vec::new(),
        };
        let end = Instant::now() + length;
        while Instant::now() < end && !stopping() {
            self.keep_listening()?;
            self.send(Request::KeyState, "")?;
            window.asked += 1;
            let deadline = Instant::now() + self.timing.poll;
            while let Some(left) = deadline.checked_duration_since(Instant::now()) {
                match self.next(left) {
                    Some(Reply::KeyState(state)) => {
                        window.answered += 1;
                        window.buttons |= state.raw.buttons;
                        for (axis, value) in window.axes.iter_mut().zip(axes_of(&state.raw)) {
                            axis.push(value);
                        }
                        break;
                    }
                    // The answers to our own ping and vibration commands.
                    Some(Reply::Session(_) | Reply::Vibrated { .. }) => {}
                    Some(other) => window.others.push(other.name().to_string()),
                    None => break,
                }
            }
        }
        let cells: Vec<String> = AXES
            .iter()
            .zip(&window.axes)
            .map(|(n, a)| {
                format!("{n} span {} steps {} mean {:.1} sd {:.2}", a.span(), a.steps(), a.mean(), a.spread())
            })
            .collect();
        self.journal.note(
            "window",
            &format!("{label}: polls {}/{}; {}", window.answered, window.asked, cells.join("; ")),
        );
        Ok(window)
    }

    /// Do one thing to the motors, watch the sensors meanwhile and afterwards, and stop the
    /// motors whatever happens in between.
    fn trial(&mut self, quiet: &Window, label: &str, stimulus: Stimulus) -> Result<Trial, String> {
        self.journal.note("trial", label);
        let hold = self.timing.hold;
        let started = match stimulus {
            Stimulus::Vendor(motors) => self.vibrate(motors, label),
            // A little longer than the hold, so the kernel does not stop first.
            Stimulus::Kernel { strong, weak } => {
                self.kernel_play(strong, weak, hold.as_millis() as u16 + 200)
            }
        };
        let during = started.and_then(|()| self.observe(label, hold));
        let _ = self.stop_motors();
        let during = during?;
        nap(self.timing.settle);
        let after = self.observe(&format!("  after {label}"), self.timing.after)?;
        let moved = during.livelier_than(quiet);
        let calm_after = after.livelier_than(quiet).is_empty();
        println!(
            "{}{}",
            during.row(),
            if moved.is_empty() { String::new() } else { format!("   moved: {}", moved.join(" ")) }
        );
        Ok(Trial { label: label.to_string(), during, after, moved, calm_after })
    }
}

impl Drop for Link {
    fn drop(&mut self) {
        if self.motors_may_run {
            let _ = self.stop_motors();
            self.journal.note("end", "motors switched off");
        }
    }
}

/// What a trial does to the motors.
#[derive(Debug, Clone, Copy)]
enum Stimulus {
    /// The vendor command with these strengths.
    Vendor(Motors),
    /// The kernel's rumble, 0 to 65535 each.
    Kernel { strong: u16, weak: u16 },
}

/// One thing done to the motors and what the sensors showed.
#[derive(Debug, Clone)]
pub struct Trial {
    pub label: String,
    pub during: Window,
    pub after: Window,
    /// Axes that moved clearly more than at rest.
    pub moved: Vec<&'static str>,
    pub calm_after: bool,
}

/// What a configuration read addresses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Area {
    Store(Store),
    Slot(u8),
}

impl Area {
    fn owns(&self, block: &ConfigBlock) -> bool {
        match *self {
            Area::Store(store) => block.store == Some(store),
            Area::Slot(slot) => block.store.is_none() && block.slot == Some(slot),
        }
    }
}

/// Runs of `false` in `have` as (start, length), none longer than `max`.
fn missing_runs(have: &[bool], max: usize) -> Vec<(usize, usize)> {
    let mut runs = Vec::new();
    let mut i = 0;
    while i < have.len() {
        if have[i] {
            i += 1;
            continue;
        }
        let start = i;
        while i < have.len() && !have[i] && i - start < max {
            i += 1;
        }
        runs.push((start, i - start));
    }
    runs
}

/// Percent to the 0 to 255 scale of a motor.
fn strength(percent: u8) -> u8 {
    ((u16::from(percent.min(100)) * 255 + 50) / 100) as u8
}

fn mode_name(mode: u8) -> &'static str {
    match mode {
        0 => "PC (XInput)",
        1 => "Switch",
        _ => "unknown",
    }
}

fn print_firmware(fw: Option<FirmwareInfo>) {
    match fw {
        Some(f) => println!(
            "  firmware    {}.{}.{}  ({})",
            f.major,
            f.minor,
            f.local,
            if f.link != 0 { "controller connected" } else { "no controller connected" }
        ),
        None => println!("  firmware    no answer"),
    }
}

fn print_status(status: Option<Status>) {
    match status {
        Some(s) => {
            let power = if s.charge_state == 0 {
                "on battery".to_string()
            } else {
                format!("charging (state {})", s.charge_state)
            };
            println!("  battery     {} %, {power}", s.battery);
            let modules: Vec<String> = s
                .modules
                .iter()
                .enumerate()
                .map(|(i, raw)| {
                    let kind = match ModuleKind::from_raw(*raw) {
                        ModuleKind::Stick => "stick",
                        ModuleKind::Buttons => "buttons",
                        ModuleKind::Dpad => "d-pad",
                        ModuleKind::Unknown => "none or unknown",
                    };
                    format!("slot {i}: {kind} (id {raw})")
                })
                .collect();
            println!("  modules     {}", modules.join(", "));
        }
        None => println!("  status      no answer"),
    }
}

fn print_session(session: Option<Session>) {
    match session {
        Some(s) => println!(
            "  session     mode {} ({}), profile {}; defaults: mode {}, profile {} (PC) / {} (Switch); host channel {}",
            s.mode,
            mode_name(s.mode),
            s.profile,
            s.default_mode,
            s.default_profile_xinput,
            s.default_profile_switch,
            s.app_channel
        ),
        None => println!("  session     no answer"),
    }
}

fn keys_text(keys: &Keys) -> String {
    let pressed = keys.pressed();
    format!(
        "LX {:>3} LY {:>3} RX {:>3} RY {:>3} LT {:>3} RT {:>3}  [{}]",
        keys.lx,
        keys.ly,
        keys.rx,
        keys.ry,
        keys.lt,
        keys.rt,
        if pressed.is_empty() { "-".to_string() } else { pressed.join(" ") }
    )
}

fn print_keys(state: Option<KeyState>) {
    match state {
        Some(k) => {
            println!("  sensors     {}", keys_text(&k.raw));
            println!("  reported    {}", keys_text(&k.mapped));
        }
        None => println!("  key state   no answer"),
    }
}

fn trigger_text(effect: &TriggerEffect) -> String {
    if effect.menu_entry == 0 {
        return "regular (no effect)".to_string();
    }
    let preset = effect.preset as usize;
    match effect.kind {
        TriggerEffectKind::Damping => match (DAMPING_PRESETS.get(preset), effect.damping.get(preset)) {
            (Some(name), Some(p)) => {
                format!("resistance \"{name}\": from {} at strength {}", p.start, p.strength)
            }
            _ => format!("resistance, preset {preset}"),
        },
        TriggerEffectKind::Vibration => match (VIBRATION_PRESETS.get(preset), effect.vibration.get(preset)) {
            (Some(name), Some(p)) => {
                format!(
                    "vibration \"{name}\": from {} at strength {}, frequency {}",
                    p.start, p.strength, p.frequency
                )
            }
            _ => format!("vibration, preset {preset}"),
        },
        TriggerEffectKind::Break => match (BREAK_PRESETS.get(preset), effect.breaks.get(preset)) {
            (Some(name), Some(p)) => {
                format!(
                    "breaking resistance \"{name}\": from {} at strength {} over {}",
                    p.start, p.strength, p.range
                )
            }
            _ => format!("breaking resistance, preset {preset}"),
        },
        TriggerEffectKind::Unknown(n) => format!("unknown kind {n}"),
    }
}

fn print_profile(raw: &[u8]) {
    let profile = Profile(raw);
    println!(
        "  valid       {}",
        if profile.is_valid() {
            "yes (marker present)"
        } else {
            "NO: marker missing, the fields below are not to be trusted"
        }
    );
    if let Some(v) = profile.vibration() {
        println!("  vibration   mode: {}", v.mode.describe());
        println!(
            "              levels 0-4: left grip {}, right grip {}, left trigger {}, right trigger {}",
            v.left_grip_level, v.right_grip_level, v.left_trigger_level, v.right_trigger_level
        );
        println!(
            "              trigger points: left {}, right {}; lights flash with vibration: {}",
            v.left_trigger_point,
            v.right_trigger_point,
            if v.lights_flash { "yes" } else { "no" }
        );
    }
    for (side, name) in ["left", "right"].iter().enumerate() {
        if let Some(effect) = profile.trigger_effect(side) {
            println!("  {name:<5} trigger  {}", trigger_text(&effect));
        }
    }
    if let Some((left, right)) = profile.quick_triggers() {
        println!(
            "  hair trigger  left {}, right {}",
            if left { "on" } else { "off" },
            if right { "on" } else { "off" }
        );
    }
    if let Some(l) = profile.lights() {
        println!(
            "  lights      kind {}, colour #{:02x}{:02x}{:02x}, brightness {}, logo {}, grips {}",
            l.kind,
            l.rgb[0],
            l.rgb[1],
            l.rgb[2],
            l.brightness_level,
            if l.logo_off { "off" } else { "on" },
            if l.grips_off { "off" } else { "on" }
        );
    }
}

fn hex_dump(data: &[u8]) {
    for (i, line) in data.chunks(16).enumerate() {
        let hex: Vec<String> = line.iter().map(|b| format!("{b:02x}")).collect();
        println!("  {:04x}  {}", i * 16, hex.join(" "));
    }
}

/// `pad-haptics channel info`
fn info(mut args: Args) -> Result<(), String> {
    let node = args.path("--node")?;
    args.finish()?;
    let mut link = Link::open("channel-info", node.as_deref())?;
    link.print_head("Controller");
    let unasked = link.listen(Duration::from_millis(300)).len();
    println!("  unasked     {unasked} report(s) in 0.3 s");
    let fw = link.firmware()?;
    print_firmware(fw);
    print_status(link.status()?);
    print_session(link.session()?);
    print_keys(link.key_state()?);
    Ok(())
}

/// `pad-haptics channel profile`
fn profile(mut args: Args) -> Result<(), String> {
    let node = args.path("--node")?;
    let raw = args.flag("--raw");
    args.finish()?;
    let mut link = Link::open("channel-profile", node.as_deref())?;
    link.print_head("Profile");
    print_session(link.session()?);
    match link.read_area(Area::Store(Store::Profile), PROFILE_LEN)? {
        Some(data) => {
            print_profile(&data);
            if raw {
                hex_dump(&data);
            }
        }
        None => println!("  the controller did not hand out its profile"),
    }
    for slot in 0..proto::INPUT_SLOTS as u8 {
        match link.read_area(Area::Slot(slot), MODULE_CONFIG_LEN)? {
            Some(data) => {
                let valid = data[..4] == proto::profile::VALID_MARK.to_le_bytes();
                println!(
                    "  module slot {slot}  configuration {}, module id {}",
                    if valid { "valid" } else { "blank" },
                    data[4]
                );
                if raw {
                    hex_dump(&data);
                }
            }
            None => println!("  module slot {slot}  not handed out"),
        }
    }
    Ok(())
}

/// `pad-haptics channel watch`
fn watch(mut args: Args) -> Result<(), String> {
    let node = args.path("--node")?;
    let seconds: u64 = args.number("--seconds")?.unwrap_or(20);
    let ping_every: Option<u64> = args.number("--ping-every")?;
    args.finish()?;
    let mut link = Link::open("channel-watch", node.as_deref())?;
    if let Some(ms) = ping_every {
        link.ping_every = Duration::from_millis(ms);
    }
    link.print_head("Key state");
    println!("  showing changes for {seconds} s; press buttons, move sticks, pull triggers (Ctrl+C ends)");
    let end = Instant::now() + Duration::from_secs(seconds);
    let mut last: Option<KeyState> = None;
    while Instant::now() < end && !stopping() {
        if let Some(state) = link.key_state()?
            && last != Some(state)
        {
            println!("  sensors  {}", keys_text(&state.raw));
            if state.mapped != state.raw {
                println!("  reported {}", keys_text(&state.mapped));
            }
            last = Some(state);
        }
        nap(Duration::from_millis(30));
    }
    Ok(())
}

/// `pad-haptics channel vibrate`
fn vibrate(mut args: Args) -> Result<(), String> {
    let node = args.path("--node")?;
    let motors = Motors {
        left_grip: strength(args.number("--left-grip")?.unwrap_or(0)),
        right_grip: strength(args.number("--right-grip")?.unwrap_or(0)),
        left_trigger: strength(args.number("--left-trigger")?.unwrap_or(0)),
        right_trigger: strength(args.number("--right-trigger")?.unwrap_or(0)),
    };
    let asked_ms: u64 = args.number("--ms")?.unwrap_or(800);
    args.finish()?;
    if motors.is_off() {
        return Err(
            "give at least one of --left-grip, --right-grip, --left-trigger, --right-trigger (0 to 100)"
                .to_string(),
        );
    }
    let ms = asked_ms.min(MAX_HOLD_MS);
    let mut link = Link::open("channel-vibrate", node.as_deref())?;
    link.print_head("Vibration");
    if ms != asked_ms {
        println!("  held for {MAX_HOLD_MS} ms at most");
    }
    link.timing.hold = Duration::from_millis(ms);
    vibrate_on(&mut link, motors).map(|_| ())
}

/// Run `motors` once for the link's hold time and report what the sensors did.
fn vibrate_on(link: &mut Link, motors: Motors) -> Result<Trial, String> {
    if link.status()?.is_none() {
        return Err("the controller does not answer on its vendor channel; nothing was sent to the motors"
            .to_string());
    }
    println!("{}", table_head());
    let quiet = link.observe("before", Duration::from_millis(600).min(link.timing.quiet))?;
    println!("{}", quiet.row());
    let label = format!(
        "grips {}/{} triggers {}/{}",
        motors.left_grip, motors.right_grip, motors.left_trigger, motors.right_trigger
    );
    let trial = link.trial(&quiet, &label, Stimulus::Vendor(motors))?;
    println!("{}", trial.after.row());
    if trial.moved.is_empty() {
        println!("  the controller's sensors did not move more than before");
    } else {
        println!("  the controller's sensors moved: {}", trial.moved.join(" "));
    }
    Ok(trial)
}

/// A motor by name, and the command that runs only that motor at a given strength.
type MotorChoice = (&'static str, fn(u8) -> Motors);

const MOTORS: [MotorChoice; 4] = [
    ("left grip", |s| Motors { left_grip: s, ..Motors::OFF }),
    ("right grip", |s| Motors { right_grip: s, ..Motors::OFF }),
    ("left trigger", |s| Motors { left_trigger: s, ..Motors::OFF }),
    ("right trigger", |s| Motors { right_trigger: s, ..Motors::OFF }),
];

/// What the sensors say about one motor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Seen {
    /// The sensors moved while this motor was asked to run: level in percent and the axes.
    Moved(Vec<(u8, Vec<&'static str>)>),
    /// The sensors feel vibration but stayed still for this motor.
    Still,
    /// The sensors cannot feel vibration at all, so nothing can be said.
    Unknown,
}

/// The outcome of a verification run.
#[derive(Debug, Clone)]
pub struct Findings {
    /// Whether the sensors move under kernel rumble. `None` when there was no kernel rumble.
    pub sensors_feel_it: Option<bool>,
    pub control: Vec<Trial>,
    pub motors: Vec<(&'static str, Seen)>,
    /// The sensors were as calm after every trial as before.
    pub calm: bool,
    /// Reports other than key state that arrived while motors ran.
    pub extra_reports: Vec<String>,
    /// Vibration commands written, and how many the controller answered.
    pub vibrations_sent: u32,
    pub vibrations_answered: u32,
    pub interrupted: bool,
}

/// The whole check on an open link: read everything, then each motor on its own.
pub fn verify_on(link: &mut Link, levels: &[u8]) -> Result<Findings, String> {
    println!("\n1. Channel");
    let unasked = link.listen(link.timing.listen).len();
    println!("  unasked     {unasked} report(s) while listening");
    let firmware = link.firmware()?;
    print_firmware(firmware);
    let status = link.status()?;
    print_status(status);
    let keys = link.key_state()?;
    print_keys(keys);
    if firmware.is_none() && status.is_none() {
        return Err("the controller does not answer on its vendor channel; nothing was sent to the motors"
            .to_string());
    }
    if keys.is_none() {
        return Err(
            "the controller does not report its key state, so its sensors cannot be watched; stopped before the motors"
                .to_string(),
        );
    }

    println!("\n2. Stored profile (read only)");
    let profile = link.read_area(Area::Store(Store::Profile), PROFILE_LEN)?;
    match &profile {
        Some(data) => print_profile(data),
        None => println!("  not handed out"),
    }

    println!("\n3. Sensors at rest");
    println!("{}", table_head());
    let quiet = link.observe("motors off", link.timing.quiet)?;
    println!("{}", quiet.row());
    if quiet.buttons != 0 {
        println!(
            "  note: buttons were held during the baseline; hands on the controller disturb the reading"
        );
    }

    let mut control: Vec<Trial> = Vec::new();
    println!("\n4. Control: kernel rumble, known to turn the grip motors");
    if link.known_rumble.is_some() {
        println!("{}", table_head());
        for (label, strong, weak) in
            [("kernel strong 100 %", u16::MAX, 0), ("kernel weak 100 %", 0, u16::MAX)]
        {
            if stopping() {
                break;
            }
            control.push(link.trial(&quiet, label, Stimulus::Kernel { strong, weak })?);
        }
    } else {
        println!("  no kernel rumble device belongs to this controller; skipped");
    }
    let sensors_feel_it = (!control.is_empty()).then(|| control.iter().any(|t| !t.moved.is_empty()));

    println!("\n5. Vendor command, one motor at a time");
    println!("{}", table_head());
    let mut trials: Vec<(&'static str, u8, Trial)> = Vec::new();
    for (name, build) in MOTORS {
        for level in levels {
            if stopping() {
                break;
            }
            let label = format!("{name} {level} %");
            let trial = link.trial(&quiet, &label, Stimulus::Vendor(build(strength(*level))))?;
            trials.push((name, *level, trial));
        }
    }
    let _ = link.stop_motors();

    println!("\n6. Afterwards");
    print_session(link.session()?);
    let rest = link.observe("motors off again", link.timing.quiet)?;
    println!("{}", table_head());
    println!("{}", rest.row());
    let calm = rest.livelier_than(&quiet).is_empty()
        && trials.iter().all(|(_, _, t)| t.calm_after)
        && control.iter().all(|t| t.calm_after);
    print_status(link.status()?);

    let extra_reports: Vec<String> =
        trials.iter().flat_map(|(_, _, t)| t.during.others.iter().chain(&t.after.others)).cloned().collect();
    let motors: Vec<(&'static str, Seen)> = MOTORS
        .iter()
        .map(|(name, _)| {
            let moved: Vec<(u8, Vec<&'static str>)> = trials
                .iter()
                .filter(|(n, _, t)| n == name && !t.moved.is_empty())
                .map(|(_, level, t)| (*level, t.moved.clone()))
                .collect();
            let seen = if !moved.is_empty() {
                Seen::Moved(moved)
            } else if sensors_feel_it == Some(true) {
                Seen::Still
            } else {
                Seen::Unknown
            };
            (*name, seen)
        })
        .collect();
    // Whatever is still on its way, such as the answers to the last stop.
    link.listen(link.timing.reply);
    let findings = Findings {
        sensors_feel_it,
        control,
        motors,
        calm,
        extra_reports,
        vibrations_sent: link.vibrations_sent,
        vibrations_answered: link.vibrations_answered,
        interrupted: stopping(),
    };

    println!("\nVerdict");
    for line in verdict_lines(&findings) {
        println!("  {line}");
        link.journal.note("verdict", &line);
    }
    Ok(findings)
}

/// The findings in sentences.
fn verdict_lines(f: &Findings) -> Vec<String> {
    let mut lines = Vec::new();
    lines.push(format!(
        "the controller answered {} of {} vibration commands",
        f.vibrations_answered, f.vibrations_sent
    ));
    lines.push(format!(
        "unexpected reports while motors ran: {}",
        if f.extra_reports.is_empty() { "none".to_string() } else { f.extra_reports.join(", ") }
    ));
    match f.sensors_feel_it {
        Some(true) => {
            let seen: Vec<String> = f
                .control
                .iter()
                .map(|t| format!("{} -> {}", t.label, if t.moved.is_empty() { "nothing".to_string() } else { t.moved.join(" ") }))
                .collect();
            lines.push(format!("the sensors feel vibration ({})", seen.join("; ")));
        }
        Some(false) => lines.push(
            "the sensors do NOT move under kernel rumble that is known to work, so they cannot show whether a motor turns"
                .to_string(),
        ),
        None => lines.push("no control measurement was possible".to_string()),
    }
    for (name, seen) in &f.motors {
        let text = match seen {
            Seen::Moved(levels) => {
                let parts: Vec<String> =
                    levels.iter().map(|(level, axes)| format!("{level} % -> {}", axes.join(" "))).collect();
                format!("sensors moved ({})", parts.join("; "))
            }
            Seen::Still => {
                "sensors stayed still although they feel kernel rumble: no sign that this motor turned"
                    .to_string()
            }
            Seen::Unknown => {
                "the command was sent; whether the motor turned cannot be observed from here".to_string()
            }
        };
        lines.push(format!("{name}: {text}"));
    }
    lines.push(format!("sensors calm again after stopping: {}", if f.calm { "yes" } else { "NO" }));
    if f.interrupted {
        lines.push("interrupted: the run is incomplete".to_string());
    }
    lines
}

/// `pad-haptics channel verify`
fn verify(mut args: Args) -> Result<(), String> {
    let node = args.path("--node")?;
    let quick = args.flag("--quick");
    args.finish()?;
    let mut link = Link::open("channel-verify", node.as_deref())?;
    link.print_head("Verification");
    let levels: &[u8] = if quick { &[100] } else { &[40, 70, 100] };
    verify_on(&mut link, levels).map(|_| ())
}

/// How the acceptance sequence is paced.
#[derive(Debug, Clone, Copy)]
pub struct Pulse {
    /// Motor on.
    pub on: Duration,
    /// Motor off between two pulses of the same motor.
    pub off: Duration,
    /// Silence before the next motor.
    pub pause: Duration,
}

impl Pulse {
    pub const REAL: Pulse = Pulse {
        on: Duration::from_millis(400),
        off: Duration::from_millis(350),
        pause: Duration::from_millis(1800),
    };
}

/// A sequence a person can check by feel, without looking at the screen: each motor in turn,
/// and the number of pulses says which one it is. One for the left grip, two for the right
/// grip, three for the left trigger, four for the right trigger.
pub fn demo_on(link: &mut Link, percent: u8, pulse: Pulse) -> Result<(), String> {
    if link.status()?.is_none() {
        return Err("the controller does not answer on its vendor channel; nothing was sent to the motors"
            .to_string());
    }
    for (index, (name, build)) in MOTORS.iter().enumerate() {
        let pulses = index + 1;
        println!("  {name}: {pulses} pulse{}", if pulses == 1 { "" } else { "s" });
        for _ in 0..pulses {
            if stopping() {
                return Ok(());
            }
            let started = link.vibrate(build(strength(percent)), &format!("demo {name}"));
            nap(pulse.on);
            let _ = link.stop_motors();
            started?;
            nap(pulse.off);
        }
        nap(pulse.pause);
    }
    Ok(())
}

/// `pad-haptics channel demo`
fn demo(mut args: Args) -> Result<(), String> {
    let node = args.path("--node")?;
    let percent: u8 = args.number("--strength")?.unwrap_or(80);
    args.finish()?;
    let mut link = Link::open("channel-demo", node.as_deref())?;
    link.print_head("Acceptance sequence");
    println!("  hold the controller; count the pulses and note where you feel them");
    demo_on(&mut link, percent, Pulse::REAL)
}

pub fn run(mut args: Args) -> Result<(), String> {
    match args.command().as_deref() {
        Some("info") => info(args),
        Some("profile") => profile(args),
        Some("watch") => watch(args),
        Some("vibrate") => vibrate(args),
        Some("verify") => verify(args),
        Some("demo") => demo(args),
        Some(other) => Err(format!("unknown channel command: {other}\n{USAGE}")),
        None => Err(USAGE.to_string()),
    }
}

pub const USAGE: &str = "pad-haptics channel <command> [--node /dev/hidrawN]
  info                       firmware, battery, modules, active profile, key state
  profile [--raw]            vibration, trigger and light settings of the active profile (read only)
  watch [--seconds N]        show sticks, triggers and buttons as the controller reads them
  vibrate [--left-grip P] [--right-grip P] [--left-trigger P] [--right-trigger P] [--ms N]
                             run motors at P percent, at most 5 s, and show what the sensors did
  verify [--quick]           the whole check: read everything, then each motor on its own
  demo [--strength P]        for checking by hand: left grip 1 pulse, right grip 2, left trigger 3,
                             right trigger 4";

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::VecDeque;
    use std::path::PathBuf;
    use std::rc::Rc;

    /// How the simulated controller behaves.
    #[derive(Debug, Clone)]
    pub(super) struct Model {
        /// Answers requests at all.
        pub(super) answers: bool,
        /// Reports its key state.
        pub(super) reports_keys: bool,
        /// A running grip motor shows in the stick readings.
        pub(super) sensors_feel_grips: bool,
        /// The firmware acts on the trigger bytes, and that shows in the trigger readings.
        pub(super) trigger_bytes_work: bool,
        /// Lose this many pieces of the first configuration read.
        pub(super) lose_pieces: usize,
        /// Writes fail once this many more have gone out after the first command that starts a motor.
        pub(super) writes_fail_after_motor_on: Option<usize>,
        /// Key-state requests go unanswered once a motor is running.
        pub(super) deaf_while_vibrating: bool,
        /// Key state is reported only for this long after a ping, as the controller that was met does. `None`
        /// reports it always.
        pub(super) listens_for: Option<Duration>,
    }

    impl Model {
        pub(super) const HEALTHY: Model = Model {
            answers: true,
            reports_keys: true,
            sensors_feel_grips: true,
            trigger_bytes_work: true,
            lose_pieces: 0,
            writes_fail_after_motor_on: None,
            deaf_while_vibrating: false,
            listens_for: Some(Duration::from_secs(2)),
        };
    }

    /// What the simulated controller remembers.
    #[derive(Debug, Default)]
    pub(super) struct PadState {
        /// Every frame written, whether or not the write succeeded.
        pub(super) written: Vec<Vec<u8>>,
        pub(super) motors: Motors,
        pub(super) kernel: (u16, u16),
        /// Whether a game is rumbling the controller through the kernel.
        pub(super) game_rumbles: bool,
        ticks: u8,
        lost: usize,
        /// Index in `written` of the first command that started a motor.
        first_motor_on: Option<usize>,
        last_ping: Option<Instant>,
    }

    struct FakePad {
        model: Model,
        state: Rc<RefCell<PadState>>,
        answers: VecDeque<Vec<u8>>,
        profile: Vec<u8>,
    }

    fn sample_profile() -> Vec<u8> {
        let mut p: Vec<u8> = (0..PROFILE_LEN).map(|i| (i * 7 % 251) as u8).collect();
        p[..4].copy_from_slice(&proto::profile::VALID_MARK.to_le_bytes());
        p[11] = 0x02; // right grip level 2, vibration mode 0
        p
    }

    fn reply(header: u8, payload: &[u8]) -> Vec<u8> {
        let mut f = vec![0u8; proto::FRAME_LEN];
        f[0] = proto::REPORT_ID;
        f[1] = header;
        f[2..2 + payload.len()].copy_from_slice(payload);
        f
    }

    impl FakePad {
        fn key_state(&self) -> Vec<u8> {
            let mut s = self.state.borrow_mut();
            s.ticks = s.ticks.wrapping_add(1);
            // A shaking sensor flips between two readings; a still one does not move.
            let shake = |on: bool, rest: u8| {
                if on && s.ticks.is_multiple_of(2) { rest + 3 } else { rest }
            };
            let left = self.model.sensors_feel_grips && (s.motors.left_grip > 0 || s.kernel.0 > 0);
            let right = self.model.sensors_feel_grips && (s.motors.right_grip > 0 || s.kernel.1 > 0);
            let lt = self.model.trigger_bytes_work && s.motors.left_trigger > 0;
            let rt = self.model.trigger_bytes_work && s.motors.right_trigger > 0;
            reply(
                0x25,
                &[shake(left, 0x80), shake(left, 0x7F), shake(right, 0x80), 0x80, shake(lt, 0), shake(rt, 0)],
            )
        }

        fn config(&mut self, header: u8, frame: &[u8]) {
            let slot_read = header == 0x12;
            let pos = if slot_read {
                u16::from_le_bytes([frame[3], frame[4]])
            } else {
                u16::from_le_bytes([frame[2], frame[3]])
            };
            let (start, len) = ((pos & 0x3FF) as usize * 16, (pos >> 10) as usize * 16);
            let source: Vec<u8> =
                if slot_read { vec![frame[2]; MODULE_CONFIG_LEN] } else { self.profile.clone() };
            let mut at = start;
            while at < start + len && at < source.len() {
                let piece = (start + len - at).min(proto::BLOCK_LEN).min(source.len() - at);
                let position = ((at / 16) as u16) | (((piece / 16) as u16) << 10);
                let mut payload = Vec::new();
                if slot_read {
                    payload.extend_from_slice(&[frame[2], 0]);
                }
                payload.extend_from_slice(&position.to_le_bytes());
                payload.extend_from_slice(&source[at..at + piece]);
                let mut s = self.state.borrow_mut();
                if s.lost < self.model.lose_pieces {
                    s.lost += 1;
                } else {
                    self.answers.push_back(reply(header, &payload));
                }
                at += piece;
            }
        }
    }

    impl Wire for FakePad {
        fn write(&mut self, frame: &proto::Cleared) -> io::Result<()> {
            let frame = frame.bytes().to_vec();
            let failing = {
                let mut s = self.state.borrow_mut();
                s.written.push(frame.clone());
                let index = s.written.len() - 1;
                if s.first_motor_on.is_none() && frame[1] == 0x16 && frame[2..6].iter().any(|b| *b > 0) {
                    s.first_motor_on = Some(index);
                }
                match (self.model.writes_fail_after_motor_on, s.first_motor_on) {
                    (Some(allowed), Some(first)) => index > first + allowed,
                    _ => false,
                }
            };
            if failing {
                return Err(io::Error::other("unplugged"));
            }
            if !self.model.answers {
                return Ok(());
            }
            match frame[1] {
                0x55 => self.answers.push_back(reply(0x55, &[1, 4, 2, 1])),
                0x15 => self.answers.push_back(reply(0x15, &[88, 0, 0, 0, 5, 1, 2, 6, 0])),
                0x21 => {
                    self.state.borrow_mut().last_ping = Some(Instant::now());
                    self.answers.push_back(reply(0x21, &[0x00, 0x11, 0x00]));
                }
                0x25 => {
                    let running = !self.state.borrow().motors.is_off();
                    let listening = match (self.model.listens_for, self.state.borrow().last_ping) {
                        (None, _) => true,
                        (Some(window), Some(at)) => at.elapsed() < window,
                        (Some(_), None) => false,
                    };
                    if self.model.reports_keys && listening && !(self.model.deaf_while_vibrating && running) {
                        let answer = self.key_state();
                        self.answers.push_back(answer);
                    }
                }
                0x16 => {
                    self.state.borrow_mut().motors = Motors {
                        left_grip: frame[2],
                        right_grip: frame[3],
                        left_trigger: frame[4],
                        right_trigger: frame[5],
                    };
                    self.answers.push_back(reply(0x16, &[0]));
                }
                header @ (0x52 | 0x12) => self.config(header, &frame),
                _ => {}
            }
            Ok(())
        }

        fn read(&mut self, timeout: Duration) -> Option<Vec<u8>> {
            let answer = self.answers.pop_front();
            if answer.is_none() {
                // Nothing to say: behave like a quiet device for a moment, not for the whole wait.
                std::thread::sleep(timeout.min(Duration::from_millis(1)));
            }
            answer
        }
    }

    struct FakeKernelRumble(Rc<RefCell<PadState>>);

    impl KnownRumble for FakeKernelRumble {
        fn play(&mut self, strong: u16, weak: u16, _ms: u16) -> Result<(), String> {
            self.0.borrow_mut().kernel = (strong, weak);
            Ok(())
        }

        fn stop(&mut self) {
            self.0.borrow_mut().kernel = (0, 0);
        }

        fn id(&self) -> Option<u16> {
            (self.0.borrow().kernel != (0, 0)).then_some(0)
        }
    }

    /// A game that rumbles the controller whenever the test says so.
    struct FakeGame(Rc<RefCell<PadState>>);

    impl Watching for FakeGame {
        fn driven(&mut self, _own: Option<u16>, _now: Instant) -> Result<bool, String> {
            Ok(self.0.borrow().game_rumbles)
        }
    }

    const QUICK: Timing = Timing {
        reply: Duration::from_millis(15),
        poll: Duration::from_millis(8),
        read: Duration::from_millis(20),
        listen: Duration::from_millis(3),
        quiet: Duration::from_millis(25),
        hold: Duration::from_millis(25),
        settle: Duration::from_millis(1),
        after: Duration::from_millis(15),
    };

    pub(super) fn fake_link(model: Model, with_kernel_rumble: bool) -> (Link, Rc<RefCell<PadState>>) {
        let state = Rc::new(RefCell::new(PadState::default()));
        let pad =
            FakePad { model, state: state.clone(), answers: VecDeque::new(), profile: sample_profile() };
        let known_rumble =
            with_kernel_rumble.then(|| Box::new(FakeKernelRumble(state.clone())) as Box<dyn KnownRumble>);
        let rumble_watch = with_kernel_rumble.then(|| Box::new(FakeGame(state.clone())) as Box<dyn Watching>);
        let link = Link {
            wire: Box::new(pad),
            known_rumble,
            rumble_watch,
            input: None,
            journal: Journal::off(),
            timing: QUICK,
            title: "simulated controller".to_string(),
            motors_may_run: false,
            ping_every: PING_EVERY,
            last_ping: None,
            vibrations_sent: 0,
            vibrations_answered: 0,
            last_vibration_flag: None,
            quiet_polls: false,
        };
        (link, state)
    }

    pub(super) fn vibrations(state: &Rc<RefCell<PadState>>) -> Vec<Motors> {
        state
            .borrow()
            .written
            .iter()
            .filter(|f| f[1] == 0x16)
            .map(|f| Motors { left_grip: f[2], right_grip: f[3], left_trigger: f[4], right_trigger: f[5] })
            .collect()
    }

    /// Everything written is a frame the guard lets through.
    pub(super) fn assert_only_cleared_frames(state: &Rc<RefCell<PadState>>) {
        for frame in &state.borrow().written {
            assert_eq!(proto::guard(frame), Ok(()), "frame {:02x?}", &frame[..6]);
        }
    }

    #[test]
    fn verify_sees_each_motor_on_a_controller_whose_sensors_feel_it() {
        let (mut link, state) = fake_link(Model::HEALTHY, true);
        let findings = verify_on(&mut link, &[40, 100]).unwrap();
        drop(link);

        assert_eq!(findings.sensors_feel_it, Some(true));
        assert!(findings.calm);
        assert!(!findings.interrupted);
        let seen: Vec<(&str, Vec<&str>)> = findings
            .motors
            .iter()
            .map(|(name, seen)| match seen {
                Seen::Moved(levels) => {
                    assert_eq!(levels.iter().map(|(l, _)| *l).collect::<Vec<_>>(), [40, 100]);
                    (*name, levels[0].1.clone())
                }
                other => panic!("{name}: {other:?}"),
            })
            .collect();
        assert_eq!(
            seen,
            [
                ("left grip", vec!["LX", "LY"]),
                ("right grip", vec!["RX"]),
                ("left trigger", vec!["LT"]),
                ("right trigger", vec!["RT"]),
            ]
        );

        // Each motor ran alone, at the strengths asked for, and the last word is "off".
        let sent = vibrations(&state);
        let on: Vec<Motors> = sent.iter().copied().filter(|m| !m.is_off()).collect();
        assert_eq!(on.len(), 4 * 2 * 2, "every change is sent twice");
        assert!(on.iter().all(|m| {
            [m.left_grip, m.right_grip, m.left_trigger, m.right_trigger].iter().filter(|s| **s > 0).count()
                == 1
        }));
        assert!(on.iter().all(|m| {
            [102, 255].contains(&m.left_grip.max(m.right_grip).max(m.left_trigger).max(m.right_trigger))
        }));
        assert_eq!(sent.last(), Some(&Motors::OFF));
        assert_eq!(state.borrow().motors, Motors::OFF);
        assert_eq!(state.borrow().kernel, (0, 0));
        assert_only_cleared_frames(&state);
    }

    #[test]
    fn verify_says_so_when_the_trigger_bytes_do_nothing() {
        let model = Model { trigger_bytes_work: false, ..Model::HEALTHY };
        let (mut link, state) = fake_link(model, true);
        let findings = verify_on(&mut link, &[100]).unwrap();
        assert_eq!(findings.sensors_feel_it, Some(true));
        assert!(matches!(findings.motors[0], ("left grip", Seen::Moved(_))));
        assert!(matches!(findings.motors[1], ("right grip", Seen::Moved(_))));
        assert_eq!(findings.motors[2], ("left trigger", Seen::Still));
        assert_eq!(findings.motors[3], ("right trigger", Seen::Still));
        let text = verdict_lines(&findings).join("\n");
        assert!(text.contains("left trigger: sensors stayed still although they feel kernel rumble"));
        drop(link);
        assert_eq!(vibrations(&state).last(), Some(&Motors::OFF));
    }

    #[test]
    fn verify_does_not_guess_when_the_sensors_feel_nothing() {
        let model = Model { sensors_feel_grips: false, trigger_bytes_work: false, ..Model::HEALTHY };
        let (mut link, _state) = fake_link(model, true);
        let findings = verify_on(&mut link, &[100]).unwrap();
        assert_eq!(findings.sensors_feel_it, Some(false));
        assert!(findings.motors.iter().all(|(_, seen)| *seen == Seen::Unknown));
        let text = verdict_lines(&findings).join("\n");
        assert!(text.contains("the sensors do NOT move under kernel rumble"));
        assert!(
            text.contains("right trigger: the command was sent; whether the motor turned cannot be observed")
        );
        // What can be said without sensors: the controller answered every command.
        assert!(findings.vibrations_sent > 0);
        assert_eq!(findings.vibrations_answered, findings.vibrations_sent);
        assert!(text.contains(&format!(
            "the controller answered {0} of {0} vibration commands",
            findings.vibrations_sent
        )));
    }

    #[test]
    fn key_state_is_only_reported_to_a_host_that_pings() {
        // The controller that was met stays silent on key-state requests until it has been pinged.
        let (mut link, state) = fake_link(Model::HEALTHY, false);
        link.send(Request::KeyState, "").unwrap();
        assert!(link.next(QUICK.reply).is_none());
        assert!(link.key_state().unwrap().is_some());
        let window = link.observe("watching", Duration::from_millis(20)).unwrap();
        assert!(window.asked > 0);
        assert_eq!(window.answered, window.asked);
        assert!(window.others.is_empty());
        drop(link);
        let pings = state.borrow().written.iter().filter(|f| f[1] == 0x21).count();
        assert_eq!(pings, 1, "one ping is enough for a short while");
    }

    #[test]
    fn the_ping_is_repeated_while_watching() {
        // The controller forgets the host after a while, here much sooner than a real one.
        let model = Model { listens_for: Some(Duration::from_millis(30)), ..Model::HEALTHY };
        let (mut link, _state) = fake_link(model.clone(), false);
        link.ping_every = Duration::from_millis(5);
        let kept = link.observe("pinging", Duration::from_millis(150)).unwrap();
        // An unanswered poll waits for its answer, so a silent stretch shows as a handful of
        // misses, not as a share of all polls.
        assert!(kept.asked - kept.answered <= 3, "{} of {}", kept.answered, kept.asked);

        let (mut link, _state) = fake_link(model, false);
        link.ping_every = Duration::from_secs(60);
        let lost = link.observe("one ping only", Duration::from_millis(150)).unwrap();
        assert!(lost.answered > 0);
        assert!(lost.asked - lost.answered >= 5, "{} of {}", lost.answered, lost.asked);
    }

    #[test]
    fn verify_without_kernel_rumble_has_no_yardstick() {
        let (mut link, _state) = fake_link(Model::HEALTHY, false);
        let findings = verify_on(&mut link, &[100]).unwrap();
        assert_eq!(findings.sensors_feel_it, None);
        assert!(findings.control.is_empty());
        // Movement is still reported as movement.
        assert!(matches!(findings.motors[2], ("left trigger", Seen::Moved(_))));
        assert!(verdict_lines(&findings).join("\n").contains("no control measurement was possible"));
    }

    #[test]
    fn a_silent_controller_gets_no_motor_command() {
        let model = Model { answers: false, ..Model::HEALTHY };
        let (mut link, state) = fake_link(model.clone(), true);
        let error = verify_on(&mut link, &[100]).unwrap_err();
        assert!(error.contains("nothing was sent to the motors"), "{error}");
        drop(link);
        assert!(vibrations(&state).is_empty());

        let (mut link, state) = fake_link(model, true);
        let error = vibrate_on(&mut link, Motors { left_grip: 255, ..Motors::OFF }).unwrap_err();
        assert!(error.contains("nothing was sent to the motors"), "{error}");
        drop(link);
        assert!(vibrations(&state).is_empty());
        assert_only_cleared_frames(&state);
    }

    #[test]
    fn a_controller_that_hides_its_sensors_gets_no_motor_command() {
        let model = Model { reports_keys: false, ..Model::HEALTHY };
        let (mut link, state) = fake_link(model, true);
        let error = verify_on(&mut link, &[100]).unwrap_err();
        assert!(error.contains("stopped before the motors"), "{error}");
        drop(link);
        assert!(vibrations(&state).is_empty());
    }

    #[test]
    fn the_acceptance_sequence_counts_one_to_four() {
        let (mut link, state) = fake_link(Model::HEALTHY, false);
        let quick = Pulse {
            on: Duration::from_millis(2),
            off: Duration::from_millis(1),
            pause: Duration::from_millis(1),
        };
        demo_on(&mut link, 80, quick).unwrap();
        drop(link);
        let sent = vibrations(&state);
        // Every pulse is one change, sent twice, followed by "off".
        let on: Vec<Motors> = sent.iter().copied().filter(|m| !m.is_off()).collect();
        let count = |pick: fn(&Motors) -> u8| on.iter().filter(|m| pick(m) == 204).count() / 2;
        assert_eq!(count(|m| m.left_grip), 1);
        assert_eq!(count(|m| m.right_grip), 2);
        assert_eq!(count(|m| m.left_trigger), 3);
        assert_eq!(count(|m| m.right_trigger), 4);
        assert_eq!(on.len(), 2 * (1 + 2 + 3 + 4));
        // Never two motors at once, and a stop after every pulse.
        assert!(on.iter().all(|m| {
            [m.left_grip, m.right_grip, m.left_trigger, m.right_trigger].iter().filter(|s| **s > 0).count()
                == 1
        }));
        let mut running = false;
        let mut stops = 0;
        for m in &sent {
            if m.is_off() && running {
                stops += 1;
            }
            running = !m.is_off();
        }
        assert_eq!(stops, 10);
        assert_eq!(sent.last(), Some(&Motors::OFF));
        assert_only_cleared_frames(&state);

        let (mut silent, state) = fake_link(Model { answers: false, ..Model::HEALTHY }, false);
        assert!(demo_on(&mut silent, 80, quick).is_err());
        drop(silent);
        assert!(vibrations(&state).is_empty());
    }

    #[test]
    fn motors_are_switched_off_when_the_link_is_dropped() {
        let (mut link, state) = fake_link(Model::HEALTHY, false);
        link.vibrate(Motors { left_grip: 200, right_trigger: 90, ..Motors::OFF }, "test").unwrap();
        assert!(!state.borrow().motors.is_off());
        drop(link);
        assert_eq!(state.borrow().motors, Motors::OFF);
        assert_eq!(vibrations(&state).last(), Some(&Motors::OFF));
    }

    #[test]
    fn a_link_that_never_touched_the_motors_sends_no_motor_command() {
        let (mut link, state) = fake_link(Model::HEALTHY, false);
        assert!(link.status().unwrap().is_some());
        assert!(link.read_area(Area::Store(Store::Profile), PROFILE_LEN).unwrap().is_some());
        drop(link);
        assert!(vibrations(&state).is_empty());
    }

    #[test]
    fn motors_are_switched_off_when_a_step_fails_while_they_run() {
        // The controller stops answering key-state polls as soon as a motor runs.
        let model = Model { deaf_while_vibrating: true, ..Model::HEALTHY };
        let (mut link, state) = fake_link(model, false);
        let trial = vibrate_on(&mut link, Motors { right_grip: 255, ..Motors::OFF }).unwrap();
        // No answers during the hold: nothing was measured, and the motor was stopped anyway.
        assert_eq!(trial.during.answered, 0);
        assert!(trial.moved.is_empty());
        assert_eq!(state.borrow().motors, Motors::OFF);
        drop(link);
        assert_eq!(vibrations(&state).last(), Some(&Motors::OFF));
    }

    #[test]
    fn reads_what_the_controller_says_about_itself() {
        let (mut link, state) = fake_link(Model::HEALTHY, false);
        assert!(link.listen(QUICK.listen).is_empty());
        let fw = link.firmware().unwrap().unwrap();
        assert_eq!((fw.major, fw.minor, fw.local, fw.link), (1, 4, 2, 1));
        let status = link.status().unwrap().unwrap();
        assert_eq!((status.battery, status.charge_state, status.modules), (88, 0, [5, 1, 2, 6, 0]));
        let session = link.session().unwrap().unwrap();
        assert_eq!((session.mode, session.profile, session.app_channel), (0, 1, 1));
        let keys = link.key_state().unwrap().unwrap();
        assert_eq!((keys.raw.lx, keys.raw.ly, keys.raw.lt), (0x80, 0x7F, 0));
        drop(link);
        assert!(vibrations(&state).is_empty());
        assert_only_cleared_frames(&state);
    }

    #[test]
    fn motors_count_as_running_until_a_stop_has_gone_out() {
        let on = Motors { left_grip: 200, ..Motors::OFF };
        let (mut link, _state) = fake_link(Model::HEALTHY, false);
        assert!(!link.motors_may_run());
        link.vibrate(on, "").unwrap();
        assert!(link.motors_may_run());
        let _ = link.stop_motors();
        assert!(!link.motors_may_run());

        // The cable is pulled right after the motor command: no stop frame gets out.
        let model = Model { writes_fail_after_motor_on: Some(1), ..Model::HEALTHY };
        let (mut link, _state) = fake_link(model, false);
        link.vibrate(on, "").unwrap();
        let _ = link.stop_motors();
        assert!(link.motors_may_run());
    }

    #[test]
    fn stopping_is_attempted_even_when_writes_start_to_fail() {
        // The motor command goes out twice, one poll succeeds, then the cable is pulled.
        let model = Model { writes_fail_after_motor_on: Some(2), ..Model::HEALTHY };
        let (mut link, state) = fake_link(model, false);
        let error = vibrate_on(&mut link, Motors { left_grip: 255, ..Motors::OFF }).unwrap_err();
        assert!(error.contains("write to the controller failed"), "{error}");
        drop(link);
        // The motor command went out, then writes failed; "off" was still attempted afterwards.
        let sent = vibrations(&state);
        assert_eq!(sent.first().map(|m| m.left_grip), Some(255));
        assert_eq!(sent.last(), Some(&Motors::OFF));
        assert!(sent.iter().filter(|m| m.is_off()).count() >= 3);
    }

    #[test]
    fn a_configuration_read_asks_again_for_lost_pieces() {
        let model = Model { lose_pieces: 3, ..Model::HEALTHY };
        let (mut link, state) = fake_link(model, false);
        let data = link.read_area(Area::Store(Store::Profile), PROFILE_LEN).unwrap();
        assert_eq!(data.as_deref(), Some(sample_profile().as_slice()));
        let reads = state.borrow().written.iter().filter(|f| f[1] == 0x52).count();
        assert_eq!(reads, 2, "one read for everything, one for the gap");
        // The second read asks exactly for the three lost pieces: 144 bytes from address 0.
        let second = state.borrow().written.iter().filter(|f| f[1] == 0x52).nth(1).unwrap().clone();
        assert_eq!(&second[2..4], [0x00, 9 << 2]);

        let slot = link.read_area(Area::Slot(2), MODULE_CONFIG_LEN).unwrap().unwrap();
        assert_eq!(slot, vec![2u8; MODULE_CONFIG_LEN]);
    }

    #[test]
    fn a_configuration_read_gives_up_on_a_controller_that_withholds_it() {
        let model = Model { lose_pieces: usize::MAX, ..Model::HEALTHY };
        let (mut link, state) = fake_link(model, false);
        assert_eq!(link.read_area(Area::Store(Store::Profile), PROFILE_LEN).unwrap(), None);
        assert_eq!(state.borrow().written.iter().filter(|f| f[1] == 0x52).count(), 4);
    }

    #[test]
    fn finds_missing_runs() {
        assert_eq!(missing_runs(&[false; 39], 63), [(0, 39)]);
        assert_eq!(missing_runs(&[true, false, false, true, false], 63), [(1, 2), (4, 1)]);
        assert_eq!(missing_runs(&[true; 5], 63), []);
        assert_eq!(missing_runs(&[false; 130], 63), [(0, 63), (63, 63), (126, 4)]);
        assert_eq!(missing_runs(&[], 63), []);
    }

    #[test]
    fn scales_percent_to_motor_strength() {
        assert_eq!(strength(0), 0);
        assert_eq!(strength(1), 3);
        assert_eq!(strength(40), 102);
        assert_eq!(strength(50), 128);
        assert_eq!(strength(100), 255);
        assert_eq!(strength(250), 255);
    }

    /// A maker's id that this protocol has never heard of: it does not look at the id.
    const SOME_ID: discover::HidId = discover::HidId { bus: 3, vendor: 0x1234, product: 1 };
    const DECLARED: [u8; 32] = DECLARATION;

    #[test]
    fn recognises_only_a_channel_that_declares_exactly_this() {
        use crate::discover::tests::declaring;
        let is = |tag: &str, own: Vec<TopLevel>, descriptor: &[u8]| {
            let (channel, root) = declaring(tag, SOME_ID, own, descriptor);
            let known = is_channel(&channel);
            std::fs::remove_dir_all(&root).unwrap();
            (known, channel)
        };
        let (known, channel) = is("quad-is", vec![CHANNEL_USAGE], &DECLARATION);
        assert!(known);
        // The device is gone: nothing is declared any more.
        assert!(!is_channel(&channel));
        // One byte apart, with the same page, usage, id and lengths.
        let mut near = DECLARATION;
        near[10] = 0x04;
        assert!(!is("quad-near", vec![CHANNEL_USAGE], &near).0);
        // The same and then more, and the same cut short.
        let mut more = DECLARATION.to_vec();
        more.extend([0x05, 0x01]);
        assert!(!is("quad-more", vec![CHANNEL_USAGE], &more).0);
        assert!(!is("quad-less", vec![CHANNEL_USAGE], &DECLARATION[..31]).0);
        // A keyboard interface, whatever it declares.
        assert!(!is("quad-keys", vec![TopLevel { page: 1, usage: 6 }], &DECLARATION).0);
    }

    #[test]
    fn a_channel_with_other_reports_is_not_written_to() {
        use hid_topology::report_lengths;
        assert!(takes_these_reports(&report_lengths(&DECLARED).unwrap()));
        // The same channel with frames one byte longer, and under another id.
        let mut longer = DECLARED;
        longer[23] = 0x40;
        assert!(!takes_these_reports(&report_lengths(&longer).unwrap()));
        let mut renumbered = DECLARED;
        renumbered[8] = 0x03;
        assert!(!takes_these_reports(&report_lengths(&renumbered).unwrap()));
        // Frames that only come in: there is nothing to write them to.
        let mut one_way = DECLARED.to_vec();
        one_way.drain(26..30);
        assert!(!takes_these_reports(&report_lengths(&one_way).unwrap()));
        assert!(!takes_these_reports(&Reports::default()));
    }

    #[test]
    fn nothing_is_opened_on_a_channel_that_declares_other_reports() {
        use crate::discover::tests::declaring;
        let id = SOME_ID;
        let pad = |channel: &Channel| discover::Pad {
            key: PathBuf::new(),
            name: "Pad".to_string(),
            ff: Vec::new(),
            channels: vec![channel.clone()],
        };
        let connect = |channel: &Channel| match Link::connect(&pad(channel), channel, Journal::off) {
            Ok(_) => "connected".to_string(),
            Err(why) => why,
        };
        // The right page and usage, but frames of another length: it is turned away
        // before the node is touched.
        let mut other = DECLARED;
        other[23] = 0x20;
        let (channel, root) = declaring("quad-other", id, vec![CHANNEL_USAGE], &other);
        assert!(connect(&channel).contains("does not declare"), "{}", connect(&channel));
        std::fs::remove_dir_all(&root).unwrap();
        // With the frames of this protocol it gets as far as the node, which is not there.
        let (channel, root) = declaring("quad-own", id, vec![CHANNEL_USAGE], &DECLARED);
        assert!(connect(&channel).contains("cannot open"), "{}", connect(&channel));
        std::fs::remove_dir_all(&root).unwrap();
        // A device that is gone declares nothing.
        assert!(connect(&channel).contains("does not declare"), "{}", connect(&channel));
    }

    #[test]
    fn areas_claim_their_own_blocks() {
        let block = |store, slot| ConfigBlock { store, slot, addr: 0, data: vec![] };
        assert!(Area::Store(Store::Profile).owns(&block(Some(Store::Profile), None)));
        assert!(!Area::Store(Store::Profile).owns(&block(Some(Store::Global), None)));
        assert!(Area::Slot(2).owns(&block(None, Some(2))));
        assert!(!Area::Slot(2).owns(&block(None, Some(1))));
        assert!(!Area::Slot(0).owns(&block(Some(Store::Profile), None)));
    }
}
